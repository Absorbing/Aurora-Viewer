"""Exercise the actual stdio process with a loopback viewer double. No SL login."""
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


def rpc(method, params=None, ident=1):
    return {"jsonrpc": "2.0", "id": ident, "method": method, "params": params or {}}


class Protocol(unittest.TestCase):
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
        replies = [{"ok": True, "pending": True}, {"ok": True, "remaining": 50},
                   {"ok": True, "cost": 15}, {"ok": False, "error": "budget_exceeded"},
                   {"ok": False, "compiled": False, "errors": ["(5, 9) : ERROR"]},
                   {"ok": True, "png": "aW1hZ2U="}]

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
            for method, args in [
                ("connect", {}), ("status", {}), ("quote", {"spec": spec}),
                ("upload", {"spec": spec, "max_cost": 10}),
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
        self.assertEqual(calls[2]["action"], dict(type="upload", spec=spec))
        self.assertEqual(calls[3]["action"]["max_cost"], 10)
        self.assertTrue(results[5]["result"]["isError"])
        self.assertTrue(results[6]["result"]["isError"])
        self.assertIn("(5, 9)", results[6]["result"]["content"][0]["text"])
        self.assertEqual(results[7]["result"]["content"][1], {"type": "image", "mimeType": "image/png", "data": "aW1hZ2U="})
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
