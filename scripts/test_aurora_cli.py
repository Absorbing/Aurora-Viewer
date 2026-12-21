"""Offline controller tests. Run with python scripts/test_aurora_cli.py."""

import base64
import contextlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import aurora_cli as cli

PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
VIEW = {"eye": [1, 2, 3], "target": [2, 2, 3]}


def simulate():
    frame = 0
    eye = [4, 4, 4]
    print("viewer diagnostic", flush=True)
    for line in sys.stdin:
        request = json.loads(line)
        frame += 1
        mode = os.environ.get("FIXTURE")
        if mode == "exit":
            return
        if mode == "late":
            time.sleep(1.2)
        if request["op"] == "camera" and mode != "stuck":
            eye = request["eye"]
        if request["op"] == "reset":
            eye = [4, 4, 4]
        state = {"ok": True, "ready": frame > 1, "frame": frame, "eye": eye,
                 "forward": [1, 0, 0], "screen": "world" if frame > 1 else "loading",
                 "demo": mode != "wrong_mode", "restricted": mode == "blocked"}
        if request["op"] == "capture":
            state.update(png=PNG, width=1, height=1)
            if mode == "timeout":
                state = {"ok": False, "error": "scene_timeout"}
            if mode == "bad_png":
                state["png"] = "not-a-png"
            if mode == "moved":
                state["eye"] = [9, 9, 9]
        print("AURORA/1 " + json.dumps(state), flush=True)


class Offline(unittest.TestCase):
    def fixture(self, mode="normal"):
        args = cli.arguments(["--demo", "--timeout", "3", "mcp"])
        controller = cli.Viewer(args)
        launcher = patch.object(cli, "launch", return_value=(
            [sys.executable, str(Path(__file__).resolve()), "--fixture"], dict(os.environ, FIXTURE=mode)))
        launcher.start()
        self.addCleanup(launcher.stop)
        self.addCleanup(controller.close)
        return controller

    def test_one_child_many_shots_and_clean_eof(self):
        viewer = self.fixture()
        self.assertFalse(viewer.execute("status", {})["ready"])
        child = viewer.child
        self.assertEqual(viewer.execute("camera", VIEW)["eye"], VIEW["eye"])
        self.assertEqual(viewer.execute("capture", {})["eye"], VIEW["eye"])
        self.assertEqual(viewer.execute("reset", {})["eye"], [4, 4, 4])
        self.assertEqual(viewer.execute("capture", VIEW)["png"], PNG)
        self.assertIs(child, viewer.child)
        viewer.close()
        self.assertEqual(child.returncode, 0)

    def test_cli_writes_once(self):
        self.fixture()
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "shot.png"
            args = ["--demo", "capture", "--eye", "1", "2", "3", "--target", "2", "2", "3", "--output", str(dest)]
            with contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(cli.main(args), 0)
            self.assertNotIn("png", json.loads(output.getvalue()))
            self.assertEqual(dest.read_bytes(), base64.b64decode(PNG))
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(cli.main(args), 1)
            self.assertEqual(dest.read_bytes(), base64.b64decode(PNG))

    def test_demo_is_explicit_and_capture_environment_is_isolated(self):
        with patch.dict(os.environ, {"AURORA_DEMO_CAM": "stale", "AURORA_CAPTURE": "old.png"}):
            cmd, env = cli.launch(cli.arguments(["--demo", "mcp"]))
        self.assertEqual(env["AURORA_DEMO"], "1")
        self.assertNotIn("AURORA_CAPTURE", env)
        self.assertNotIn("AURORA_DEMO_CAM", env)
        self.assertIn("--agent-stdio=hidden", cmd)
        self.assertNotIn("--login", cmd)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            cli.arguments(["mcp"])

    def test_invalid_input_never_starts_a_viewer(self):
        viewer = self.fixture()
        for params in ({"eye": [1, 2, 3]}, {"output": "ignored"}, dict(VIEW, eye=[True, 2, 3]),
                       dict(VIEW, eye=[float("inf"), 0, 0]), dict(VIEW, target=VIEW["eye"])):
            with self.assertRaises(cli.SessionError):
                viewer.execute("capture", params)
        with self.assertRaises(cli.SessionError):
            viewer.execute("delete", {})
        self.assertIsNone(viewer.child)

    def test_rpc_is_lazy_and_returns_image_content(self):
        viewer = self.fixture()
        message = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}
        self.assertEqual(cli.rpc(viewer, message)["result"]["protocolVersion"], "2025-06-18")
        self.assertIsNone(cli.rpc(viewer, {"jsonrpc": "2.0", "method": "notifications/initialized"}))
        self.assertEqual(len(cli.rpc(viewer, dict(message, method="tools/list"))["result"]["tools"]), 4)
        self.assertIsNone(viewer.child)
        call = dict(message, method="tools/call", params={"name": "aurora_capture", "arguments": VIEW})
        result = cli.rpc(viewer, call)["result"]
        self.assertEqual(result["content"][1], {"type": "image", "mimeType": "image/png", "data": PNG})
        self.assertNotIn(PNG, result["content"][0]["text"])
        call["params"]["name"] = "aurora_delete"
        self.assertEqual(cli.rpc(viewer, call)["error"]["code"], -32602)

    def test_bad_results_do_not_become_screenshots(self):
        for mode, reason in (("blocked", "restricted"), ("bad_png", "PNG"), ("timeout", "scene_timeout"),
                             ("moved", "moved"), ("exit", "pipe closed"), ("wrong_mode", "mode mismatch")):
            with self.subTest(mode=mode):
                viewer = self.fixture(mode)
                with self.assertRaisesRegex(cli.SessionError, reason):
                    viewer.execute("capture", VIEW)
                viewer.close()

    def test_timeout_cannot_reuse_a_late_reply(self):
        viewer = self.fixture("late")
        viewer.args.timeout = 1
        with self.assertRaisesRegex(cli.SessionError, "timed out"):
            viewer.execute("status", {})
        with self.assertRaisesRegex(cli.SessionError, "Session ended"):
            viewer.execute("status", {})


def smoke(argv):
    """An actual renderer run, deliberately hardwired to offline demo mode."""
    args = cli.arguments(["--demo", *argv, "mcp"])
    viewer = cli.Viewer(args)
    try:
        previous = None
        for eye in ([132, 119, 39], [151, 133, 37]):
            response = viewer.execute("capture", {"eye": eye, "target": [140, 130, 33]})
            png = cli.check_png(response)
            if not response["demo"] or response["hidden"] == args.show or previous == png:
                raise cli.SessionError("Unexpected session mode or identical frames after moving")
            previous = png
            del response["png"]
            print(json.dumps(response))
        viewer.execute("reset", {})
        child = viewer.child
    finally:
        viewer.close()
    if child.returncode != 0:
        raise cli.SessionError("Demo did not exit cleanly")


if __name__ == "__main__":
    if sys.argv[1:] == ["--fixture"]:
        simulate()
    elif sys.argv[1:2] == ["--smoke"]:
        smoke(sys.argv[2:])
    else:
        unittest.main()
