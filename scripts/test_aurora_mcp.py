"""Exercise the actual stdio process with a loopback viewer double. No SL login."""
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading
import unittest
from unittest.mock import patch

import aurora_mcp as mcp

PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2DwAAAAASUVORK5CYII="


def rpc(method, params=None, ident=1):
    return {"jsonrpc": "2.0", "id": ident, "method": method, "params": params or {}}


class Protocol(unittest.TestCase):
    def test_interactive_build_is_discoverable_and_uses_the_returned_job(self):
        instructions = mcp.handle(rpc("initialize", {}))["result"]["instructions"]
        for name, required in [("begin_build", ["name"]), ("update_build", ["job", "message"]),
                               ("finish_build", ["job", "summary"])]:
            tool = "aurora_" + name
            self.assertIn(tool, instructions)
            self.assertEqual(mcp.TOOLS[tool]["inputSchema"]["required"], required)
        with patch.object(mcp, "exchange", return_value={"ok": True, "job": "j"}) as ex:
            response = mcp.call("aurora_begin_build", {"name": "LN64"})
            job = json.loads(response["content"][0]["text"])["job"]
            mcp.call("aurora_update_build", dict(job=job, message="Checking cab", progress=0, screenshot=False))
            mcp.call("aurora_finish_build", dict(job=job, status="failed", summary="Missing paint"))
            self.assertEqual([c.args[0] for c in ex.call_args_list], [
                dict(type="begin_build", name="LN64"),
                dict(type="update_build", job="j", message="Checking cab", progress=0, screenshot=False),
                dict(type="finish_build", job="j", status="failed", summary="Missing paint"),
            ])

    def test_invalid_build_notes_and_progress_rejected_before_dispatch(self):
        with patch.object(mcp, "exchange") as ex:
            for op, args in [("begin_build", {"name": " "}), ("begin_build", {"name": "é" * 65}),
                             ("update_build", {"message": "No job"}), ("update_build", {"job": "j", "message": "a\nb"}),
                             ("finish_build", {"job": "j", "summary": " "}),
                             ("finish_build", {"job": "j", "summary": "Done", "status": "running"})]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + op, args)
            for progress in (-1, 101, True, 0.5, None):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_update_build", dict(job="j", message="Checking", progress=progress))
            ex.assert_not_called()

    def test_screenshot_options_rejected_before_dispatching_a_write(self):
        with patch.object(mcp, "exchange") as ex:
            for bad in [None, 0, {"path": "elsewhere"}, {"eye": [0, 0]}, {"height": True},
                        {"target": [0, 1, float("nan")]}, {"eye": [1, 1, 1], "target": [1, 1, 1]},
                        {"width": 2560, "height": 2560}, {"midday": "yes"}, {"lod_factor": 8}]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_upload", {"spec": {}, "max_cost": 0, "screenshot": bad})
            ex.assert_not_called()

    def test_temp_previews_expire_without_touching_other_files(self):
        cache = mcp.Pictures()
        try:
            with patch.object(mcp.time, "monotonic", return_value=1):
                first = Path(cache.save(PNG))
                self.assertEqual(first.read_bytes(), base64.b64decode(PNG))
                other = first.parent / "unrelated.png"
                other.write_bytes(b"test")
                for _ in range(50):
                    cache.save(PNG)
                self.assertEqual(len(cache.paths), 50)
                self.assertFalse(first.exists())
            with patch.object(mcp.time, "monotonic", return_value=3602):
                cache.expire()
                self.assertEqual(list(first.parent.iterdir()), [other])
        finally:
            if cache.folder:
                cache.folder.cleanup()

    def test_capture_or_disk_error_never_retries_or_replaces_a_write_result(self):
        args = {"spec": {}, "max_cost": 0}
        with patch.object(mcp, "exchange", return_value={"ok": True, "item": "asset", "png": PNG}) as ex:
            with patch.object(mcp.PICTURES, "save", side_effect=PermissionError):
                out = mcp.call("aurora_upload", args)
            ex.assert_called_once()
            self.assertFalse(out["isError"])
            self.assertEqual(json.loads(out["content"][0]["text"])["item"], "asset")
            self.assertEqual(out["content"][1]["data"], PNG)
        with patch.object(mcp, "exchange", return_value={"ok": True, "item": "asset", "screenshot_error": "busy"}) as ex:
            out = mcp.call("aurora_upload", args)
            ex.assert_called_once()
            self.assertFalse(out["isError"])
            self.assertEqual(len(out["content"]), 1)

    def test_import_directory_and_page_are_relative_to_the_paired_viewer(self):
        reply = dict(ok=True, uploads=True, import_folder=r"C:\SL Assets", files=["LN64/long nose.dae"],
                     folders=["LN64/textures"], next_offset=None, remaining=0)
        with patch.object(mcp, "exchange", return_value=reply) as ex:
            args = {"directory": "LN64", "offset": 100}
            result = mcp.call("aurora_status", args)
            self.assertEqual(json.loads(result["content"][0]["text"]), reply)
            ex.assert_called_once_with(dict(type="status", **args))

    def test_status_never_accepts_a_new_root_or_parent(self):
        with patch.object(mcp, "exchange") as ex:
            for args in [{"directory": d} for d in ["/", "..", "files/../secret", "C:/", r"\\host\share",
                                                    "a//b", "a/.", False, "x"*4097]] + [
                    {"import_folder": "x"}, {"offset": -1}, {"offset": True}, {"offset": 2**32}]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_status", args)
            ex.assert_not_called()

    def test_duplicate_script_names_need_explicit_ids_and_expected_name(self):
        args = dict(object="prim", item="task", name="New Script", new_name="Drive")
        with patch.object(mcp, "exchange", return_value={"ok": True}) as ex:
            for key in args:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_rename_content", {k: v for k, v in args.items() if k != key})
            ex.assert_not_called()
            mcp.call("aurora_rename_content", args)
            ex.assert_called_once_with(dict(type="rename_content", **args))

    def test_no_guessing_dialogs_or_public_channel(self):
        with patch.object(mcp, "exchange") as ex:
            for name, args in [("dialog_reply", dict(object="o", dialog=4, index=0)),
                               ("chat", dict(channel=0, message="hi")), ("chat", dict(channel=True, message="oops")),
                               ("script_source", dict(object="o")), ("stand", {}), ("script_output", {})]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + name, args)
            ex.assert_not_called()

    def test_photo_and_interaction_options_reach_the_viewer(self):
        for name, args in [("screenshot", dict(eye=[0, 1, 2], target=[1, 2, 3], midday=True, lod_factor=3.5)),
                           ("chat", dict(channel=-42, message="test")), ("touch", dict(object="door")),
                           ("script_output", dict(object="o", after_ms=10)), ("sit", dict(object="seat")),
                           ("find_scripts", dict(object="o", offset=64)),
                           ("dialogs", dict(object="o")), ("script_source", dict(object="o", item="script"))]:
            with patch.object(mcp, "exchange", return_value={"ok": True}) as ex:
                mcp.call("aurora_" + name, args)
                ex.assert_called_once_with(dict(type=name, **args))

    def test_install_and_poll_no_duplicate_dispatch(self):
        plan = {"name": "Showroom", "packages": [{"name": "Floor", "item": "id", "position": [1, 2, 3]}]}
        with patch.object(mcp, "exchange", side_effect=[{"ok": True, "job": "j"},
                                                       {"ok": True, "report": {"status": "failed", "error": "placement_mismatch"}}]) as ex:
            response = mcp.call("aurora_install", {"plan": plan})
            job = json.loads(response["content"][0]["text"])["job"]
            result = mcp.call("aurora_report", {"job": job})
            self.assertEqual(json.loads(result["content"][0]["text"])["report"]["status"], "failed")
            self.assertEqual([c.args[0] for c in ex.call_args_list], [{"type": "install", "plan": plan}, {"type": "report", "job": job}])

    def test_no_implicit_cleanup_or_cancellation(self):
        with patch.object(mcp, "exchange") as ex:
            for op, args in [("remove_script", {"object": "id", "name": "Setup"}), ("cancel", {}),
                             ("install", {"packages": []}), ("organize", {"items": []}), ("verify", {})]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + op, args)
            ex.assert_not_called()

    def test_stdio(self):
        client = Path(__file__).with_name("aurora_mcp.py")
        calls = []
        replies = [{"ok": True, "pending": True}, {"ok": True, "remaining": 50, "png": PNG},
                   {"ok": True, "cost": 15}, {"ok": False, "error": "budget_exceeded"},
                   {"ok": False, "compiled": False, "errors": ["(5, 9) : ERROR"]},
                   {"ok": True, "png": PNG}]

        def serve():
            for reply in replies:
                conn, _ = listener.accept()
                with conn, conn.makefile("rb") as stream:
                    calls.append(json.loads(stream.readline()))
                    conn.sendall(json.dumps(reply).encode() + b"\n")

        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            listener.settimeout(10)
            thread = threading.Thread(target=serve, daemon=True)
            thread.start()
            messages = [rpc("initialize", {"protocolVersion": "2025-06-18"}),
                        {"jsonrpc": "2.0", "method": "notifications/initialized"},
                        rpc("tools/list", ident="two")]
            spec = {"path": "Test_HIGH.dae", "kind": "mesh", "physics": "Test_PHYSICS.dae"}
            view = {"eye": [1, 2, 4], "target": [2, 1, 3], "midday": True, "lod_factor": 3}
            for method, args in [
                ("connect", {}), ("status", {}), ("quote", {"spec": spec, "screenshot": False}),
                ("upload", {"spec": spec, "max_cost": 10, "screenshot": view}),
                ("script", {"name": "Test", "source": "bad", "object": "01234567-0000-0000-0000-000000000000"}),
                ("screenshot", {"eye": [2, 1, 4], "target": [1, 2, 3]})
            ]:
                messages.append(rpc("tools/call", {"name": "aurora_" + method, "arguments": args}, len(messages)))
            data = b"\n".join(json.dumps(m).encode() for m in messages) + b"\n{bad\n"
            env = dict(os.environ, AURORA_MCP_PORT=str(listener.getsockname()[1]))
            p = subprocess.run([sys.executable, str(client)], input=data, timeout=20, env=env, capture_output=True, check=True)
            thread.join(3)
        self.assertFalse(thread.is_alive())
        self.assertEqual(p.stderr, b"")
        results = [json.loads(line) for line in p.stdout.splitlines()]
        self.assertEqual(len(results), len(messages))
        self.assertEqual(results[0]["result"]["protocolVersion"], "2025-06-18")
        self.assertEqual(results[1]["id"], "two")
        self.assertEqual({t["name"] for t in results[1]["result"]["tools"]}, set(mcp.TOOLS))
        self.assertEqual(len({c["session"] for c in calls}), 1)
        self.assertNotIn(calls[0]["session"].encode(), p.stdout)
        self.assertEqual(json.loads(results[2]["result"]["content"][0]["text"])["pairing_code"], calls[0]["session"][:8])
        self.assertEqual(len(results[2]["result"]["content"]), 1)
        self.assertEqual(calls[1]["screenshot"], {})
        self.assertEqual(results[3]["result"]["content"][1]["data"], PNG)
        self.assertTrue(json.loads(results[3]["result"]["content"][0]["text"])["screenshot_path"].endswith(".png"))
        self.assertNotIn("screenshot", calls[2])
        self.assertEqual(calls[3]["screenshot"], view)
        self.assertNotIn("screenshot", calls[3]["action"])
        self.assertNotIn("screenshot", calls[5])
        self.assertEqual(len(calls), 6)
        self.assertEqual(calls[2]["action"], dict(type="upload", spec=spec))
        self.assertEqual(calls[3]["action"]["max_cost"], 10)
        self.assertTrue(results[5]["result"]["isError"])
        self.assertTrue(results[6]["result"]["isError"])
        self.assertIn("(5, 9)", results[6]["result"]["content"][0]["text"])
        self.assertEqual(results[7]["result"]["content"][1], {"type": "image", "mimeType": "image/png", "data": PNG})
        self.assertEqual(results[-1]["error"]["code"], -32700)

    def test_cannot_bypass_quote_or_invent_tools(self):
        with patch.object(mcp, "exchange") as exchange:
            for name, args in [("quote", {"spec": {}, "max_cost": 15}), ("upload", {"spec": {}}),
                               ("upload", {"spec": {}, "max_cost": -1}), ("upload", {"spec": {}, "max_cost": True}),
                               ("status", {"type": "rez"}), ("delete", {}), ("script", {"name": "missing"})]:
                response = mcp.handle(rpc("tools/call", {"name": "aurora_" + name, "arguments": args}))
                self.assertEqual(response["error"]["code"], -32602)
            exchange.assert_not_called()

    def test_notification_never_issues_a_command(self):
        with patch.object(mcp, "exchange") as exchange:
            self.assertIsNone(mcp.handle({"jsonrpc": "2.0", "method": "tools/call", "params": {"name": "aurora_connect"}}))
            exchange.assert_not_called()

    def test_disconnect_never_retries_a_write(self):
        with patch.object(socket, "create_connection", side_effect=TimeoutError) as dial:
            self.assertFalse(mcp.exchange({"type": "rez"})["ok"])
            self.assertEqual(dial.call_count, 1)

    def test_unknown_method(self):
        self.assertEqual(mcp.handle(rpc("read/chat"))["error"]["code"], -32601)


if __name__ == "__main__":
    unittest.main()
