"""Exercise the actual stdio process with a loopback viewer double. No SL login."""
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

import aurora_mcp as mcp

PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2DwAAAAASUVORK5CYII="


def rpc(method, params=None, ident=1):
    return {"jsonrpc": "2.0", "id": ident, "method": method, "params": params or {}}


class Protocol(unittest.TestCase):
    def test_avatar_tools_are_discoverable_and_use_explicit_inventory_ids(self):
        item, backup = str(mcp.uuid.uuid4()), str(mcp.uuid.uuid4())
        for kind in ("clothing", "attachment", "shape"):
            self.assertIn(kind, mcp.TOOLS["aurora_inventory"]["inputSchema"]["properties"]["kind"]["enum"])
        examples = {
            "worn": dict(offset=50), "attachment_points": {}, "shape": {},
            "wear": dict(item=item, point=35, wait_until_free_ms=300, dry_run=True),
            "unwear": dict(item=item), "move_layer": dict(item=item, index=0),
            "adjust_shape": dict(item=item, name="Trial", changes=[dict(id=33, value=49.5)], dry_run=True),
            "restore_shape": dict(item=item, backup_item=backup, wait_until_free_ms=2100),
        }
        for op, args in examples.items():
            with self.subTest(op=op), patch.object(mcp, "exchange", return_value=dict(ok=True)) as ex:
                mcp.call("aurora_" + op, {**args, "screenshot": False})
                ex.assert_called_once_with(dict(type=op, screenshot=False, **args))

    def test_reject_invalid_appearance_writes_before_dispatch(self):
        item = str(mcp.uuid.uuid4())
        height = dict(id=33, value=55)
        with patch.object(mcp, "exchange") as ex:
            for changes in ([], [height, height], [dict(id=33, value=101)],
                            [dict(id=33, value=-1)], [dict(id=True, value=50)], [dict(id=33, value=False)],
                            [dict(id=33, value=float("nan"))], [dict(height, unknown=True)]):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_adjust_shape", dict(item=item, name="Copy", changes=changes))
            for op, args in (("wear", dict(point=-1)), ("wear", dict(point=256)), ("wear", dict(point=False)),
                             ("move_layer", dict(index=True)), ("unwear", dict(dry_run=1)),
                             ("restore_shape", dict(backup_item=item)), ("restore_shape", dict(backup_item="bad")),
                             ("adjust_shape", dict(name=" ", changes=[height])),
                             ("adjust_shape", dict(name="Test", changes=[height], overwrite=True))):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + op, dict(item=item, **args))
            ex.assert_not_called()

    def test_rez_refusal_reaches_client_and_stops_replacement(self):
        failure = dict(ok=False, error="rez_refused", check_world=True, request_id_confirmed=False,
                       simulator_message="Can't rez object: failed to calculate rez position.")
        with patch.object(mcp, "exchange", return_value=failure.copy()) as ex:
            out = mcp.call("aurora_rez", dict(item="truck"))
            self.assertTrue(out["isError"])
            self.assertEqual(json.loads(out["content"][0]["text"]), failure)
            ex.assert_called_once()
        child = dict(ok=True, mesh=True, space="region", root="parent")
        with patch.object(mcp, "exchange", side_effect=[child, failure.copy()]) as ex:
            out = mcp.call("aurora_replace_mesh", dict(item="truck", object="child", dry_run=False))
            self.assertTrue(out["isError"])
            self.assertEqual(json.loads(out["content"][0]["text"]), failure)
            self.assertEqual([c.args[0]["type"] for c in ex.call_args_list], ["inspect", "rez"])

    def test_deployment_plans_every_target_before_saving_and_stops_on_failure(self):
        a, b, item = (str(mcp.uuid.uuid4()) for _ in range(3))
        args = dict(name="Drive", path="src/Drive.lsl", screenshot=False, watch=True,
                    targets=[dict(object=a), dict(object=b, item=item)])
        listing = [dict(ok=True, total=0, items=[]),
                   dict(ok=True, total=2, items=[dict(name="Wheel")]),
                   dict(ok=True, total=2, items=[dict(name="Drive", type=10, item=item)])]
        with patch.object(mcp, "exchange", side_effect=listing) as ex:
            reply = mcp.call("aurora_deploy_script", args)
            self.assertEqual([c.args[0]["type"] for c in ex.call_args_list], ["contents"] * 3)
            self.assertEqual(ex.call_args_list[-1].args[0]["offset"], 1)
            self.assertEqual([t["operation"] for t in json.loads(reply["content"][0]["text"])["targets"]], ["create", "update"])
        with patch.object(mcp, "exchange", side_effect=listing + [dict(ok=False, error="compile_failed")]) as ex:
            reply = mcp.call("aurora_deploy_script", dict(args, dry_run=False))
            self.assertTrue(reply["isError"])
            self.assertEqual(json.loads(reply["content"][0]["text"])["skipped"], 1)
            self.assertEqual(ex.call_count, 4)
            self.assertTrue(ex.call_args.args[0]["watch"])
        with patch.object(mcp, "exchange", side_effect=[listing[0], listing[0]]) as ex:
            reply = mcp.call("aurora_deploy_script", dict(args, dry_run=False))
            self.assertEqual(json.loads(reply["content"][0]["text"])["attempted"], 0)
            self.assertEqual(ex.call_count, 2)
        with patch.object(mcp, "exchange") as ex:
            for bad in (dict(targets=[dict(object=a), dict(object=a)]), dict(targets=[dict(object="wrong")]),
                        dict(dry_run=1), dict(path="../file.lsl")):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_deploy_script", dict(args, **bad))
            ex.assert_not_called()

    def test_manifests_replay_requires_explicit_execution_and_clamps_spending(self):
        saved = dict(ok=True, id="abc", plan=dict(name="Truck", max_cost=17, packages=[]))
        with patch.object(mcp, "exchange", return_value=saved) as ex:
            reply = mcp.call("aurora_run_manifest", dict(id="abc"))
            self.assertEqual(json.loads(reply["content"][0]["text"])["effective_max_cost"], 0)
            self.assertEqual(ex.call_count, 1)
        for allowed, expected in [(0, 0), (4, 4), (60, 17)]:
            with patch.object(mcp, "exchange", side_effect=[saved, dict(ok=True, job="job")]) as ex:
                mcp.call("aurora_run_manifest", dict(id="abc", dry_run=False, max_cost=allowed))
                self.assertEqual(ex.call_args.args[0]["plan"]["max_cost"], expected)
                self.assertEqual([c.args[0]["type"] for c in ex.call_args_list], ["manifests", "install"])

    def test_dependency_discovery_uses_viewer_pages_and_flags_ambiguous_names(self):
        files = ["kit/RC_Cab_HIGH.dae", "kit/RC_Cab_medium.dae", "kit/RC_Cab_collision.dae",
                 "kit/RC_Paint.gltf", "kit/RC_Body.png", "kit/RC_Frame_low.dae", "kit/RC_Rig.lsl", "kit/Ignore.lsl"]
        with patch.object(mcp, "exchange", side_effect=[
                dict(ok=True, import_folder="base", files=files[:3], next_offset=100),
                dict(ok=True, import_folder="base", files=files[3:], next_offset=None)]) as ex:
            result = mcp.call("aurora_dependencies", dict(directory="kit", prefix="rc_", screenshot=False))
            data = json.loads(result["content"][0]["text"])
            self.assertEqual(ex.call_args.args[0]["offset"], 100)
            self.assertEqual(data["meshes"][0]["medium"], files[1])
            self.assertEqual(data["meshes"][0]["physics"], files[2])
            self.assertEqual(data["textures"][0]["spec"]["path"], files[4])
            self.assertEqual(data["scripts"], [dict(name="RC_Rig", path=files[6])])
            self.assertEqual(len(data["review"]), 2)

    def test_watch_and_movement_contracts(self):
        with patch.object(mcp, "exchange", return_value=dict(ok=True)) as ex:
            mcp.call("aurora_import_script", dict(path="Drive.lsl", watch=True))
            self.assertEqual(ex.call_args.args[0], dict(type="import_script", path="Drive.lsl", watch=True))
            mcp.call("aurora_controls", dict(keys=[]))
            self.assertEqual(ex.call_args.args[0]["keys"], [])
            mcp.call("aurora_hud_elements", dict(offset=20, screenshot=False))
            self.assertEqual(ex.call_args.args[0]["offset"], 20)
        with patch.object(mcp, "exchange") as ex:
            for op, args in [("script", dict(name="Rig", source="a", watch=True, object="o")),
                             ("controls", dict(keys=["alt"])), ("controls", dict(keys=["up"], duration_ms=5001)),
                             ("controls", dict(keys=["left", "left"])), ("dependencies", dict(directory="../outside"))]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + op, args)
            ex.assert_not_called()

    def test_file_batch_checks_inputs_and_stops_on_compile_failure(self):
        scripts = [{"name": "Sky_Fire", "path": "effects/Sky_Fire.lsl", "item": "old"},
                   {"name": "Next", "path": "Next.lsl", "object": "other"}, {"name": "Last", "source": "code"}]
        with patch.object(mcp, "exchange", side_effect=[{"ok": True, "item": "old", "running": True},
                                                       {"ok": False, "item": "new", "error": "compile_failed",
                                                        "errors": ["(1,4) error"]}]) as ex:
            result = mcp.call("aurora_script", {"object": "o", "scripts": scripts, "wait_until_free_ms": 5000})
            receipt = json.loads(result["content"][0]["text"])
            self.assertEqual(receipt["skipped"], 1)
            self.assertTrue(result["isError"])
            self.assertEqual(receipt["results"][1]["errors"], ["(1,4) error"])
            self.assertEqual(ex.call_count, 2)
            self.assertEqual(ex.call_args_list[0].args[0], dict(type="script", **scripts[0], object="o",
                                                               screenshot=False, wait_until_free_ms=5000))
            self.assertEqual(ex.call_args_list[1].args[0]["object"], "other")
        with patch.object(mcp, "exchange") as ex:
            for wrong in ({"source": "code", "path": "bad.lsl"}, {"path": "C:\\bad.lsl"}, {"path": "../bad.lsl"},
                          {"path": "a.txt:extra.lsl"}, {"path": "x.zip"}, {"path": "script.lsl", "type": "rez"}):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_script", {"object": "o", "scripts": [scripts[0], dict(name="X", **wrong)]})
            ex.assert_not_called()

    def test_burst_keeps_real_timing_and_health_for_every_image(self):
        frames = [{"timestamp_ms": 5000 + i * 301, "health": {"fps": 39, "particles_drawn": 8192, "particle_limit": 8192},
                   "png": PNG, "ok": True} for i in range(8)]
        pictures = mcp.Pictures()
        try:
            with patch.object(mcp, "PICTURES", pictures), patch.object(mcp.time, "time", return_value=4), \
                    patch.object(mcp, "exchange", return_value={"ok": True, "frames": frames}) as ex:
                response = mcp.call("aurora_burst", dict(start_at="1970-01-01T00:00:05Z", view={"midday": True}))
                ex.assert_called_once_with(dict(type="burst", start_ms=5000, interval_ms=300, count=8, view={"midday": True}))
            self.assertEqual(len(response["content"]), 9)
            saved = json.loads(response["content"][0]["text"])["frames"]
            self.assertEqual(saved[7]["timestamp_ms"], 7107)
            self.assertEqual(saved[7]["health"]["particles_drawn"], 8192)
            for i, image in enumerate(saved):
                self.assertEqual(image["image_index"], i)
                self.assertEqual(Path(image["screenshot_path"]).read_bytes(), base64.b64decode(PNG))
        finally:
            if pictures.folder:
                pictures.folder.cleanup()

    def test_burst_bounds_and_local_clock(self):
        with patch.object(mcp.time, "time", return_value=1000000000):
            clock = mcp.dt.datetime.fromtimestamp(1000000005).strftime("%H:%M:%S")
            self.assertEqual(mcp.burst_request(dict(start_at=clock))["start_ms"], 1000000005000)
            for args in [dict(count=0), dict(count=True), dict(interval_ms=1), dict(start_ms=3),
                         dict(view={"width": 2560, "height": 1440}), dict(start_ms=1000000090000),
                         dict(start_ms=1000000005000, start_at=clock)]:
                with self.assertRaises(ValueError):
                    mcp.burst_request(args)

    def test_creator_commands_and_write_wait(self):
        for op, args in [("put_content", dict(object="o", item="i")), ("read_notecard", dict(object="o", item="n")),
                         ("write_notecard", dict(object="o", item="n", text="Next", name="Config")),
                         ("get_next_owner", dict(item="i")), ("take_copy", dict(object="o", folder="f")),
                         ("set_next_owner", dict(object="o", item="i", copy=True, modify=False, transfer=False)),
                         ("rename_object", dict(object="o", name="Cab", wait_until_free_ms=40000)),
                         ("dialogs", dict(object="o", history=True))]:
            with patch.object(mcp, "exchange", return_value={"ok": True}) as ex:
                mcp.call("aurora_" + op, args)
                ex.assert_called_once_with(dict(type=op, **args))
        with patch.object(mcp, "exchange") as ex:
            for op, args in [("get_next_owner", {}), ("take_copy", {"object": "o", "wait_until_free_ms": True}),
                             ("set_next_owner", dict(object="o", copy=False, modify=True, transfer=False)),
                             ("rename_object", dict(object="o", name="Cab", wait_until_free_ms=60001))]:
                with self.assertRaises(ValueError):
                    mcp.call("aurora_" + op, args)
            ex.assert_not_called()

    def test_client_key_survives_restart_without_sharing_across_clients(self):
        with tempfile.TemporaryDirectory() as folder, patch.dict(os.environ, LOCALAPPDATA=folder, AURORA_MCP_CLIENT=""):
            one = mcp.client_key({"name": "Claude"})
            self.assertEqual(len(one), 32)
            self.assertEqual(mcp.client_key({"name": "Claude"}), one)
            self.assertNotEqual(mcp.client_key({"name": "Codex"}), one)
            self.assertIsNone(mcp.client_key({}))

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

    def test_forward_hud_and_material_calls(self):
        with patch.object(mcp, "exchange", return_value={"ok": True}) as ex:
            mcp.call("aurora_rez", {"item": "id"})
            ex.assert_called_with({"type": "rez", "item": "id", "position": {"forward_m": 3}})
            mcp.call("aurora_hud_click", {"x": 0.25, "y": 0.75, "dry_run": True, "screenshot": False})
            ex.assert_called_with({"type": "hud_click", "x": 0.25, "y": 0.75, "dry_run": True, "screenshot": False})
            face = dict(object="prim", item="texture", kind="texture", face=3)
            mcp.call("aurora_verify_material", face)
            ex.assert_called_with(dict(type="verify_material", **face))
            ex.reset_mock()
            for x in (True, -1, 1, float("nan"), 200):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_hud_click", {"x": x, "y": 0.75})
            ex.assert_not_called()

    def test_hud_picture_failure_never_retries_touch(self):
        with patch.object(mcp, "exchange", side_effect=[dict(ok=True, submitted=True), dict(ok=False, error="busy")]) as ex:
            out = mcp.call("aurora_hud_click", dict(x=0.5, y=0.2, expected="hud"))
            self.assertFalse(out["isError"])
            self.assertEqual(json.loads(out["content"][0]["text"])["screenshot_error"], "busy")
            self.assertEqual([c.args[0]["type"] for c in ex.call_args_list], ["hud_click", "hud_screenshot"])

    def test_replace_rejects_ambiguous_faces_and_sources_before_rez(self):
        with patch.object(mcp, "exchange") as ex:
            for bad in ({"face_mapping": [0, 0]}, {"face_mapping": [-1]}, {"face_mapping": [True]},
                        {"replacement": "other"}, {"dry_run": 0}, {"tolerance_mm": 0}):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_replace_mesh", dict(object="old", item="id", **bad))
            ex.assert_not_called()

    def test_dry_run_stages_nothing_and_unconfirmed_rez_never_swaps(self):
        target = dict(ok=True, mesh=True, root="root", space="region")
        args = dict(object="child", item="asset")
        with patch.object(mcp, "exchange", return_value=target) as ex:
            result = mcp.call("aurora_replace_mesh", args)
            self.assertFalse(json.loads(result["content"][0]["text"])["preflight_complete"])
            ex.assert_called_once()
        with patch.object(mcp, "exchange", side_effect=[target, dict(ok=True, object="candidate"),
                                                       dict(ok=False, error="unconfirmed")]) as ex:
            result = mcp.call("aurora_replace_mesh", dict(args, dry_run=False))
            self.assertTrue(result["isError"])
            self.assertEqual(json.loads(result["content"][0]["text"])["staged_object"], "candidate")
            self.assertEqual([c.args[0]["type"] for c in ex.call_args_list], ["inspect", "rez", "confirm_rez"])

    def test_approved_inventory_replacement_verifies_then_swaps_once(self):
        replies = [dict(ok=True, mesh=True, root="root", space="region"), dict(ok=True, object="candidate"),
                   dict(ok=True), dict(ok=True, job="j")]
        with patch.object(mcp, "exchange", side_effect=replies) as ex:
            mcp.call("aurora_replace_mesh", dict(object="child", item="item", dry_run=False, face_mapping=[1, 0]))
            ex.assert_called_with(dict(type="replace_mesh", object="child", replacement="candidate",
                                       dry_run=False, face_mapping=[1, 0]))
            self.assertEqual(ex.call_count, 4)

    def test_precise_placement_paths_and_limits(self):
        plan = dict(name="Display", packages=[dict(name="Board", item="id", position=[10, 20, 30])],
                    rez_path="vertical", tolerance_mm=5)
        with patch.object(mcp, "exchange", return_value={"ok": True}) as ex:
            for op, args in [("install", dict(plan=plan)), ("verify", dict(targets=[{"object": "id"}], tolerance_mm=5)),
                             ("rez", dict(item="id", position=[10, 20, 30], rez_path="vertical"))]:
                mcp.call("aurora_" + op, args)
                ex.assert_called_with(dict(type=op, **args))
            ex.reset_mock()
            for mm in (0, 51, 2.5, True, "5"):
                with self.assertRaises(ValueError):
                    mcp.call("aurora_install", dict(plan=dict(plan, tolerance_mm=mm)))
                with self.assertRaises(ValueError):
                    mcp.call("aurora_verify", dict(targets=[], tolerance_mm=mm))
            with self.assertRaises(ValueError):
                mcp.call("aurora_rez", dict(item="id", position=[1, 2, 3], rez_path="other"))
            ex.assert_not_called()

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
