"""Offline controller tests. Run with python scripts/test_aurora_cli.py."""

import argparse
import base64
import contextlib
import io
import json
import math
import os
from pathlib import Path
import sys
import struct
import zlib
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
    forward = [1, 0, 0]
    linked = []
    remaining = 31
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
            if mode == "creator":
                target = request["target"]
                forward = [(b - a) / math.dist(eye, target) for a, b in zip(eye, target)]
        if request["op"] == "reset":
            eye = [4, 4, 4]
        state = {"ok": True, "ready": frame > 1, "frame": frame, "eye": eye,
                 "forward": forward, "screen": "world" if frame > 1 else "loading",
                 "demo": mode != "wrong_mode", "restricted": mode == "blocked",
                 "region_size": [256, 256], "prim_size": [0.01, 64.0]}
        if request["op"] == "creator":
            action = request["action"]
            ident = f"00000000-0000-4000-8000-{frame:012d}"
            if action["type"] == "upload":
                price = {"texture": 10, "material": 20, "mesh": 11}[action["spec"]["kind"]]
                if mode == "creator" and action["spec"]["kind"] == "material":
                    price = 10
                if action["max_cost"] is None:
                    state.update(quote=True, cost=price)
                elif action["max_cost"] < price or mode == "creator" and remaining < price:
                    state.update(ok=False, error="budget_exceeded", cost=price)
                elif mode == "partial" and price == 20:
                    state.update(ok=False, error="upload_failed", spent=10, items=[ident])
                else:
                    remaining -= price
                    state.update(item=ident, spent=price, cost=price)
            elif action["type"] == "rez":
                state.update(object=ident)
            elif action["type"] == "link":
                linked = action["objects"]
                state.update(root=linked[0], linked=linked)
            elif action["type"] == "inspect":
                state.update(members=linked, remaining=remaining)
            else:
                state.update(action=action)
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
        tools = cli.rpc(viewer, dict(message, method="tools/list"))["result"]["tools"]
        self.assertEqual({t["name"] for t in tools}, {"aurora_" + n for n in (
            "status", "camera", "capture", "reset", "upload", "apply", "inspect", "rez", "transform", "link")})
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

    def build(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = Path(tmp.name)
        for name in ("shape.dae", "medium.dae", "collision.dae", "paint.png", "cab.gltf"):
            (path / name).write_bytes(b"fixture")
        data = {"assets": [
            {"id": "mesh", "kind": "mesh", "path": "shape.dae", "medium": "medium.dae", "physics": "collision.dae"},
            {"id": "paint", "kind": "texture", "path": "paint.png"},
            {"id": "cab", "kind": "material", "path": "cab.gltf", "material_index": 0}],
            "objects": [{"id": "base", "item": "@mesh", "position": [1, 2, 3],
                         "faces": [{"kind": "texture", "face": 0, "item": "@paint"},
                                   {"kind": "material", "face": 1, "item": "@cab"}]},
                        {"id": "wheel", "item": "@mesh", "position": [3, 2, 3], "rotation": [0, 0, 0, 1]}],
            "links": [["base", "wheel"]], "camera": VIEW}
        manifest = path / "scene.json"
        manifest.write_text(json.dumps(data))
        return manifest, data

    def test_import_scope_and_edit_opt_in(self):
        manifest, _ = self.build()
        viewer = self.fixture()
        spec = {"kind": "texture", "path": "paint.png"}
        with self.assertRaises(cli.SessionError):
            viewer.execute("upload", spec)
        viewer.args.assets = manifest.parent
        for bad in ({"path": "../paint.png"}, {"path": str(manifest)}, {"path": "missing.png"},
                    {"max_cost": 10}, {"max_cost": False}, {"max_cost": -1}, {"medium": "medium.dae"}):
            with self.subTest(bad=bad), self.assertRaises(cli.SessionError):
                viewer.execute("upload", dict(spec, **bad))
        self.assertIsNone(viewer.child)
        msg = {"jsonrpc": "2.0", "method": "tools/call", "id": 1,
               "params": {"name": "aurora_upload", "arguments": spec}}
        reply = cli.rpc(viewer, msg)["result"]
        self.assertTrue(json.loads(reply["content"][0]["text"])["quote"])
        spec["max_cost"] = 10
        self.assertTrue(cli.rpc(viewer, msg)["result"]["isError"])

    def test_creator_environment(self):
        manifest, _ = self.build()
        with patch.dict(os.environ, {"AURORA_AGENT_ROOT": "old", "AURORA_AGENT_EDIT": "1", "AURORA_AGENT_BUDGET": "500"}):
            _, env = cli.launch(cli.arguments(["--demo", "mcp"]))
            self.assertFalse(any(k.startswith("AURORA_AGENT") for k in env))
            _, env = cli.launch(cli.arguments(["--demo", "--assets", str(manifest.parent),
                                               "mcp", "--allow-edits", "--budget", "20"]))
            self.assertEqual(env["AURORA_AGENT_BUDGET"], "20")
            self.assertEqual(env["AURORA_AGENT_EDIT"], "1")
            self.assertEqual(env["AURORA_AGENT_ROOT"], str(manifest.parent.resolve()))

    def test_validation_before_first_command(self):
        manifest, data = self.build()
        viewer = self.fixture()
        viewer.args = cli.arguments(["--demo", "deploy", str(manifest), "--max-cost", "41"])
        for bad in ({"links": [["base", "base"]]}, {"assets": data["assets"] * 2},
                    {"objects": [dict(data["objects"][0], item="@paint")]},
                    {"objects": [dict(data["objects"][0], scale=[1, 0, 1])]},
                    {"objects": [dict(data["objects"][0], faces=[{"kind": "texture", "face": 1, "item": "@cab"}])]},
                    {"camera": {"eye": [0, 0, 0], "target": [0, 0, 0]}}):
            manifest.write_text(json.dumps(dict(data, **bad)))
            with self.subTest(bad=bad), self.assertRaises(cli.SessionError):
                cli.creator.deploy(viewer)
        self.assertIsNone(viewer.child)

    def test_bad_placement_stops_before_payment(self):
        manifest, data = self.build()
        viewer = self.fixture()
        viewer.args = cli.arguments(["--demo", "deploy", str(manifest), "--max-cost", "41"])
        for edit in ({"position": [256, 0, 1]}, {"scale": [1, 1, 65]}):
            data["objects"][0].update(edit)
            manifest.write_text(json.dumps(data))
            with self.assertRaises(cli.SessionError) as failure:
                cli.creator.deploy(viewer)
            self.assertFalse(failure.exception.details["progress"]["quotes"])
            data["objects"][0]["position"] = [1, 2, 3]

    def test_quote_and_total_cap(self):
        manifest, _ = self.build()
        viewer = self.fixture()
        viewer.args = cli.arguments(["--demo", "deploy", str(manifest)])
        quote = cli.creator.deploy(viewer)
        self.assertEqual((quote["cost"], quote["assets"], quote["objects"]), (41, {}, {}))
        viewer.args.max_cost = 40
        with self.assertRaisesRegex(cli.SessionError, "budget_exceeded") as failure:
            cli.creator.deploy(viewer)
        self.assertEqual(failure.exception.details["progress"]["spent"], 0)

    def test_cli_deploy_and_screenshot(self):
        manifest, _ = self.build()
        self.fixture()
        output = manifest.with_suffix(".png")
        with contextlib.redirect_stdout(io.StringIO()) as stream:
            self.assertEqual(cli.main(["--demo", "deploy", str(manifest), "--max-cost", "41", "--output", str(output)]), 0)
        report = json.loads(stream.getvalue())
        self.assertEqual(report["spent"], 41)
        self.assertEqual(output.read_bytes(), base64.b64decode(PNG))
        base = report["objects"]["base"]
        self.assertEqual(report["links"][0]["root"], base["object"])
        self.assertEqual([a["action"]["item"] for a in base["applied"]],
                         [report["assets"][k]["item"] for k in ("paint", "cab")])
        self.assertEqual(base["transform"]["action"]["position"], [1, 2, 3])

    def test_partial_receipts_retained(self):
        manifest, _ = self.build()
        viewer = self.fixture("partial")
        viewer.args = cli.arguments(["--demo", "deploy", str(manifest), "--max-cost", "45"])
        with self.assertRaisesRegex(cli.SessionError, "upload_failed") as failure:
            cli.creator.deploy(viewer)
        receipt = failure.exception.details
        self.assertEqual(receipt["progress"]["spent"], 31)
        self.assertEqual(len(receipt["failed"]["items"]), 1)
        self.assertEqual(receipt["progress"]["objects"], {})

    def test_creator_smoke_harness_saves_once(self):
        self.fixture("creator")
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "build.png"
            with contextlib.redirect_stdout(io.StringIO()) as output:
                creator_smoke(["--save-png", str(dest), "--timeout", "5"])
            report = json.loads(output.getvalue())
            self.assertEqual(report["spent"], 31)
            self.assertEqual(dest.read_bytes(), base64.b64decode(PNG))
            self.assertEqual(report["output"], str(dest.resolve()))
            with self.assertRaises(cli.SessionError):
                creator_smoke(["--save-png", str(dest)])

    def test_single_commands(self):
        ident = "00000000-0000-4000-8000-000000000001"
        item = "00000000-0000-4000-8000-000000000002"
        manifest, _ = self.build()
        for command in (["upload", "texture", "paint.png", "--max-cost", "10"],
                        ["inspect", ident], ["apply", "material", ident, "2", item],
                        ["rez", item, "--position", "1", "2", "3"], ["link", ident, item],
                        ["transform", ident, "--rotation", "0", "0", "0", "1"]):
            args = cli.arguments(["--demo", "--assets", str(manifest.parent), *command])
            action = cli.creator.prepare(args, args.operation, cli.creator.parameters(args))
            self.assertEqual(action["type"], command[0])


def creator_smoke(argv):
    """Use the actual offline viewer, its native imports, build simulator and renderer."""
    parser = argparse.ArgumentParser(add_help=False, allow_abbrev=False)
    parser.add_argument("--save-png", type=Path)
    options, argv = parser.parse_known_args(argv)
    dest = options.save_png
    if dest and (dest.suffix.lower() != ".png" or dest.exists() or not dest.parent.is_dir()):
        raise cli.SessionError("Choose a new .png file in an existing directory")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        # Use the same COLLADA sources as the native import tests.
        sources = (cli.ROOT / "crates/aurora-viewer/src/imports/demo.rs").read_text(encoding="utf-8")
        for key, path in (("DAE", "shape.dae"), ("COLLISION_DAE", "physics.dae")):
            xml = sources.split(f'const {key}: &str = r##"', 1)[1].split('"##;', 1)[0]
            (root / path).write_text(xml, encoding="utf-8")

        def chunk(tag, body):
            return struct.pack(">I", len(body)) + tag + body + struct.pack(">I", zlib.crc32(tag + body))

        pixels = (b"\x00" + b"\x13\x7e\xb1" * 64) * 64
        (root / "paint.png").write_bytes(
            b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))
        material = {"asset": {"version": "2.0"}, "images": [{"uri": "paint.png"}],
                    "textures": [{"source": 0}], "materials": [{"name": "Paint",
                    "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}]}
        (root / "paint.gltf").write_text(json.dumps(material), encoding="utf-8")
        scene = {"assets": [{"id": "cube", "kind": "mesh", "path": "shape.dae", "medium": "shape.dae",
                             "physics": "physics.dae"},
                            {"id": "paint", "kind": "texture", "path": "paint.png"},
                            {"id": "metal", "kind": "material", "path": "paint.gltf"}],
                 "objects": [{"id": "a", "item": "@cube", "position": [140, 130, 33],
                              "faces": [{"kind": "texture", "face": 0, "item": "@paint"}]},
                             {"id": "b", "item": "@cube", "position": [141, 130, 33],
                              "faces": [{"kind": "material", "face": 1, "item": "@metal"}]}],
                 "links": [["a", "b"]], "camera": {"eye": [137, 126, 35], "target": [140, 130, 33]}}
        manifest = root / "build.json"
        manifest.write_text(json.dumps(scene), encoding="utf-8")
        args = cli.arguments(["--demo", *argv, "deploy", str(manifest),
                              "--max-cost", "31", "--output", str(root / "build.png")])
        viewer = cli.Viewer(args)
        try:
            report = cli.creator.deploy(viewer)
            png = cli.check_png(report)
            del report["png"]
            state = viewer.execute("inspect", {"object": report["objects"]["a"]["object"]})
            if (not state["demo"] or state["remaining"] != 0 or report["spent"] != 31
                    or report["objects"]["b"]["object"] not in state["members"]):
                raise cli.SessionError("Unexpected offline build result")
            try:
                viewer.execute("upload", {"kind": "texture", "path": "paint.png", "max_cost": 10})
            except cli.SessionError as exc:
                if str(exc) != "budget_exceeded":
                    raise
            else:
                raise cli.SessionError("Session limit not enforced")
            child = viewer.child
        finally:
            viewer.close()
        if child.returncode != 0:
            raise cli.SessionError("Creator demo did not exit cleanly")
        if dest:
            with dest.open("xb") as stream:
                stream.write(png)
            report["output"] = str(dest.resolve())
        print(json.dumps(report))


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
    elif sys.argv[1:2] == ["--smoke-creator"]:
        creator_smoke(sys.argv[2:])
    elif sys.argv[1:2] == ["--smoke"]:
        smoke(sys.argv[2:])
    else:
        unittest.main()
