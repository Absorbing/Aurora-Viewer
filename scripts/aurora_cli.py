"""Local CLI and stdio MCP client for an Aurora viewer with --agent-stdio."""

import argparse
import base64
import json
import math
import os
from pathlib import Path
import queue
import struct
import subprocess
import sys
import threading
import time

import aurora_creator as creator
from aurora_creator import SessionError

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_VIEWER = ROOT / "target" / "debug" / ("aurora-viewer.exe" if os.name == "nt" else "aurora-viewer")
PREFIX = b"AURORA/1 "
MAX_REPLY = 96 * 1024 * 1024
VERSIONS = ("2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05")


def check_view(eye, target):
    for point in (eye, target):
        if not isinstance(point, list) or len(point) != 3:
            raise SessionError("Supply both eye and target as XYZ triples")
        if not all(type(n) in (float, int) and -65536 <= n <= 65536 for n in point):
            raise SessionError("Invalid camera coordinates")
    if math.dist(eye, target) < 0.01:
        raise SessionError("Eye and target must be at least 1 cm apart")


def aligned(state, eye, target):
    # FreeCamera clamps a vertical look to 1.55 radians. Allow that small deviation.
    distance = math.dist(target, eye)
    direction = [(t - e) / distance for e, t in zip(eye, target)]
    return math.dist(state["eye"], eye) < 0.05 and math.dist(state["forward"], direction) < 0.025


def launch(args):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("AURORA_CAPTURE", "AURORA_DEMO", "AURORA_AGENT"))}
    if args.assets is not None:
        env["AURORA_AGENT_ROOT"] = str(args.assets)
    if args.allow_edits:
        env["AURORA_AGENT_EDIT"] = "1"
        env["AURORA_AGENT_BUDGET"] = str(args.budget)
    env["AURORA_SPLASH"] = "0"
    env["AURORA_WINDOW_SIZE"] = f"{args.width},{args.height}"
    command = [str(args.viewer.resolve()), "--agent-stdio" if args.show else "--agent-stdio=hidden",
               "--title", f"Agent {os.getpid()}", "--fps-limit", str(args.fps)]
    if args.demo:
        env["AURORA_DEMO"] = "1"
        command[command.index("--title") + 1] = f"Test agent-cli {os.getpid()} [AUTOMATION - DO NOT TOUCH]"
    else:
        command.extend(["--grid", args.grid, "--login", *args.login])
    return command, env


def read_replies(stream, replies):
    try:
        while line := stream.readline(MAX_REPLY + 1):
            if len(line) > MAX_REPLY:
                break
            if line.startswith(PREFIX):
                replies.put(line[len(PREFIX):])
    except (OSError, ValueError):
        pass
    finally:
        replies.put(None)


class Viewer:
    """Serialize requests over one private child pipe. A timeout retires the pipe."""

    def __init__(self, args):
        self.args = args
        self.child = None
        self.replies = queue.Queue()
        self.retired = False

    def start(self):
        if self.retired:
            raise SessionError("Session ended. Restart the controller")
        if self.child is not None:
            return
        command, env = launch(self.args)
        try:
            self.child = subprocess.Popen(command, cwd=ROOT, env=env, stdin=subprocess.PIPE,
                                          stdout=subprocess.PIPE, stderr=None if self.args.verbose else subprocess.DEVNULL)
        except OSError as exc:
            raise SessionError("Cannot start the viewer. Check --viewer and the build") from exc
        self.reader = threading.Thread(target=read_replies, args=(self.child.stdout, self.replies), daemon=True)
        self.reader.start()

    def close(self):
        child, self.child = self.child, None
        self.retired = True
        if child is None:
            return
        try:
            child.stdin.close()  # EOF tells Aurora to log out and shut down.
        except OSError:
            pass
        try:
            child.wait(timeout=20)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
        self.reader.join(timeout=2)
        child.stdout.close()

    def request(self, deadline, op, **params):
        self.start()
        try:
            data = json.dumps(dict(op=op, **params), allow_nan=False).encode() + b"\n"
            self.child.stdin.write(data)
            self.child.stdin.flush()
            line = self.replies.get(timeout=max(0.0, deadline - time.monotonic()))
            if line is None:
                raise EOFError
            response = json.loads(line)
            if not isinstance(response, dict) or type(response.get("ok")) is not bool:
                raise ValueError
        except queue.Empty as exc:
            self.close()
            raise SessionError("Viewer response timed out") from exc
        except (OSError, ValueError, EOFError) as exc:
            self.close()
            raise SessionError("Viewer pipe closed or invalid. Check the build and graphics device") from exc
        if not response["ok"]:
            raise SessionError(response.get("error", "viewer_error"),
                               **{k: v for k, v in response.items() if k not in ("ok", "error", "png")})
        if "demo" in response and response["demo"] is not self.args.demo:
            self.close()
            raise SessionError("Viewer session mode mismatch")
        return response

    def ready(self, deadline, view=None, after=None):
        state = None
        while time.monotonic() < deadline:
            state = self.request(deadline, "status")
            if state["ready"]:
                if state["restricted"]:
                    raise SessionError("view_restricted")
                if (after is None or state["frame"] > after) and (view is None or aligned(state, *view)):
                    return state
            time.sleep(0.15)
        if state and state["screen"] == "login":
            raise SessionError("Login did not finish. Check the saved account or use --show for interactive login")
        raise SessionError("World or requested camera did not become ready")

    def execute(self, operation, params):
        if operation in creator.SCHEMAS:
            return creator.execute(self, operation, params)
        if operation not in ("status", "camera", "capture", "reset"):
            raise SessionError("Unknown operation")
        if not isinstance(params, dict) or params.keys() - {"eye", "target"}:
            raise SessionError("Unknown parameter")
        if params and operation not in ("camera", "capture"):
            raise SessionError("Unexpected camera parameters")
        view = None
        if operation == "camera" or params:
            view = params.get("eye"), params.get("target")
            check_view(*view)
        deadline = time.monotonic() + self.args.timeout
        if operation == "status":
            return self.request(deadline, "status")
        self.ready(deadline)
        if operation == "reset":
            ack = self.request(deadline, "reset")
            return self.ready(deadline, after=ack["frame"])
        if view:
            ack = self.request(deadline, "camera", **params)
            state = self.ready(deadline, view, ack["frame"])
            if operation == "camera":
                return state
        image = self.request(deadline, "capture")
        if not image.get("ready") or image.get("restricted"):
            raise SessionError("World view is unavailable")
        if view and not aligned(image, *view):
            raise SessionError("Camera moved during capture")
        check_png(image)
        return image


def check_png(result):
    try:
        data = base64.b64decode(result["png"], validate=True)
        if (data[:16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                or data[-12:] != b"\0\0\0\0IEND\xaeB\x60\x82"
                or struct.unpack(">II", data[16:24]) != (result["width"], result["height"])):
            raise ValueError
        return data
    except (KeyError, TypeError, ValueError, struct.error) as exc:
        raise SessionError("Missing or invalid PNG readback") from exc


VECTOR = {"type": "array", "minItems": 3, "maxItems": 3,
          "items": {"type": "number", "minimum": -65536, "maximum": 65536}}


def tool(name, description, camera=False):
    schema = {"type": "object", "properties": {}, "additionalProperties": False}
    if camera:
        schema["properties"] = {"eye": VECTOR, "target": VECTOR}
        if name == "camera":
            schema["required"] = ["eye", "target"]
    return {"name": "aurora_" + name, "description": description, "inputSchema": schema}


TOOLS = [
    tool("status", "Start or inspect this viewer. Report login, loading or world state and pending assets."),
    tool("camera", "Hold a camera eye and target in region-local XYZ metres, Z up.", True),
    tool("capture", "Return a PNG of the world without UI. Optionally supply both eye and target in region metres.", True),
    tool("reset", "Release the held camera and return to the avatar camera."),
    *creator.TOOLS,
]


def rpc(viewer, message):
    """Handle a single stdio JSON-RPC message. Never put viewer output on MCP stdout."""
    request_id = message.get("id") if isinstance(message, dict) else None

    def failure(code, text):
        return {"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": text}}

    if not isinstance(message, dict) or message.get("jsonrpc") != "2.0" or not isinstance(message.get("method"), str):
        return failure(-32600, "Invalid Request")
    if "id" not in message:
        return None
    method, params = message["method"], message.get("params", {})
    if not isinstance(params, dict):
        return failure(-32602, "Invalid params")
    if method == "initialize":
        version = params.get("protocolVersion")
        result = {"protocolVersion": version if version in VERSIONS else VERSIONS[0],
                  "capabilities": {"tools": {}}, "serverInfo": {"name": "aurora-cli", "version": "0.2.0"}}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        name = params.get("name")
        if name not in [entry["name"] for entry in TOOLS]:
            return failure(-32602, "Unknown tool")
        try:
            response = viewer.execute(name.removeprefix("aurora_"), params.get("arguments", {}))
            png = response.pop("png", None)
            content = [{"type": "text", "text": json.dumps(response)}]
            if png:
                content.append({"type": "image", "mimeType": "image/png", "data": png})
            result = {"content": content}
        except SessionError as exc:
            result = {"isError": True, "content": [{"type": "text", "text": json.dumps(exc.result())}]}
    else:
        return failure(-32601, "Method not found")
    return {"jsonrpc": "2.0", "id": request_id, "result": result}


def serve(viewer):
    for line in sys.stdin.buffer:
        try:
            answer = rpc(viewer, json.loads(line))
        except (ValueError, RecursionError):
            answer = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}}
        if answer is not None:
            print(json.dumps(answer, separators=(",", ":")), flush=True)


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--viewer", type=Path, default=DEFAULT_VIEWER)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--demo", action="store_true", help="Run the offline plaza")
    mode.add_argument("--login", nargs=2, metavar=("FIRST", "LAST"), help="Use an existing saved Aurora account")
    parser.add_argument("--grid", choices=("agni", "aditi"), default="agni")
    parser.add_argument("--show", action="store_true", help="Show the viewer for debugging or user interaction")
    parser.add_argument("--verbose", action="store_true", help="Forward viewer diagnostics to stderr")
    parser.add_argument("--timeout", type=int, default=120, help="Seconds per operation")
    parser.add_argument("--width", type=int, default=1280, help="Requested logical width")
    parser.add_argument("--height", type=int, default=720, help="Requested logical height")
    parser.add_argument("--fps", type=int, default=30)
    sub = parser.add_subparsers(dest="operation", required=True)
    sub.add_parser("status", help="Return the first viewer status")
    server = sub.add_parser("mcp", help="Serve tools on stdio and reuse the viewer until EOF")
    server.add_argument("--allow-edits", action="store_true", help="Permit mutations in this session")
    server.add_argument("--budget", type=int, default=0, help="Cumulative L$ limit for this session")
    creator.add_commands(parser, sub)
    shot = sub.add_parser("capture", help="Wait for the world and write one PNG")
    shot.add_argument("--eye", nargs=3, type=float, metavar=("X", "Y", "Z"))
    shot.add_argument("--target", nargs=3, type=float, metavar=("X", "Y", "Z"))
    shot.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    creator.configure(args, parser)
    if not (1 <= args.timeout <= 1800 and 1 <= args.fps <= 120):
        parser.error("Use a timeout of 1 to 1800 seconds and 1 to 120 fps")
    if not (800 <= args.width <= 4096 and 560 <= args.height <= 4096):
        parser.error("Use a size between 800x560 and 4096x4096")
    if args.login and any(not token.strip() or token.startswith("-") for token in args.login):
        parser.error("Invalid account name")
    return args


def main(argv=None):
    args = arguments(argv)
    viewer = Viewer(args)
    try:
        if args.operation == "mcp":
            serve(viewer)
            return 0
        output_path = getattr(args, "output", None)
        if output_path and (output_path.suffix.lower() != ".png" or output_path.exists()
                            or not output_path.parent.is_dir()):
            raise SessionError("Choose a new .png output file")
        params = creator.parameters(args) if args.operation in creator.SCHEMAS else {}
        if args.operation == "capture" and (args.eye is not None or args.target is not None):
            params = {"eye": args.eye, "target": args.target}
        response = creator.deploy(viewer) if args.operation == "deploy" else viewer.execute(args.operation, params)
        if output_path:
            png = check_png(response)
            del response["png"]
            try:
                with output_path.open("xb") as output:
                    output.write(png)
            except OSError as exc:
                raise SessionError(str(exc), progress=response) from exc
            response["output"] = str(output_path.resolve())
        print(json.dumps(response))
        return 0
    except (SessionError, OSError) as exc:
        error = exc.result() if isinstance(exc, SessionError) else {"ok": False, "error": str(exc)}
        print(json.dumps(error), file=sys.stderr)
        return 1
    finally:
        viewer.close()


if __name__ == "__main__":
    sys.exit(main())
