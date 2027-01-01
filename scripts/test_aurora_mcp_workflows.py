"""Contract tests for the companion. No simulator, UI, fees or user files."""
import copy
import json
import os
import tempfile
import unittest
import uuid
from unittest.mock import patch

import aurora_mcp as m

OBJECT, ITEM, ACCOUNT = [str(uuid.uuid4()) for _ in range(3)]


class Workflows(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(patch.dict(os.environ, {"LOCALAPPDATA": temp.name}))
        self.enterContext(patch.object(m, "CLIENT_KEY", "9"*32))
        self.enterContext(patch.object(m, "SOURCES", {}))
        self.seen = []
        self.name = "Drive controller"
        self.source = "default { state_entry() {} }"
        self.link = {"object": OBJECT, "link": 1, "name": "Truck", "next_owner": {"copy": True}}
        self.status = {"ready": True, "account": ACCOUNT, "region_origin": [1, 2]}
        self.enterContext(patch.object(m, "exchange", self.viewer))

    def viewer(self, message):
        self.seen.append(message)
        op = message["type"]
        if op == "rename_object":
            self.name = message["name"]
        if op == "script":
            self.source = message["source"]
        results = {
            "status": self.status,
            "inspect": {"name": self.name, "root": OBJECT, "links": [self.link], "space": "region"},
            "contents": {"total": 1, "items": [{"type": 10, "item": ITEM, "name": "New Script",
                                                "next_owner": {"copy": False}}]},
            "script_source": {"source": self.source},
            "script_control": {"running": False, "runtime": "mono"},
            "object_details": {"faces_complete": True, "land_impact": 4, "faces": [],
                               "linkset_weights": {"physics": 35}},
            "wait": {"matched": False, "timed_out": True},
            "rez": {"object": OBJECT},
            "worn": {"items": [], "cof_complete": True, "total": 0, "hud_access": False},
        }
        return {"ok": True, **copy.deepcopy(results.get(op, {}))}

    def run_op(self, op, **args):
        return json.loads(m.call("aurora_"+op, dict(screenshot=False, **args))["content"][0]["text"])

    def checkpoint(self, **args):
        return self.run_op("snapshot", name="Gearbox", objects=[OBJECT], **args)["id"]

    def test_hud_records_are_hidden_after_revocation_but_payments_stay_deduplicated(self):
        self.status["hud_access"] = True
        snap = self.checkpoint()
        request_id = str(uuid.uuid4())
        self.run_op("rez", item=ITEM, request_id=request_id)
        self.status["hud_access"] = False
        self.assertFalse(self.run_op("checkpoints", id=snap)["ok"])
        self.assertTrue(self.run_op("rez", item=ITEM, request_id=request_id)["replayed"])

    def test_invalid_source_opt_in_is_refused_before_reading_scripts(self):
        with self.assertRaises(ValueError):
            self.run_op("snapshot", name="before", objects=[OBJECT], scripts="false")
        self.assertTrue(all(msg["type"] != "script_source" for msg in self.seen))

    def test_bulk_stops_on_unmatched_wait(self):
        result = self.run_op("batch", steps=[
            {"tool": "wait", "arguments": {"object": OBJECT, "event": "menu"}},
            {"tool": "rename_object", "arguments": {"object": OBJECT, "name": "Never"}}])
        self.assertFalse(result["ok"])
        self.assertEqual(result["index"], 0)
        self.assertEqual(len(self.seen), 1)

    def test_batch_checks_all_shapes_before_write(self):
        with self.assertRaises(ValueError):
            self.run_op("batch", steps=[
                {"tool": "rename_object", "arguments": {"object": OBJECT, "name": "Never"}},
                {"tool": "inspect", "arguments": {}}])
        self.assertEqual(self.seen, [])

    def test_ledger_reserves_before_rez_and_separates_payloads(self):
        key = str(uuid.uuid4())
        first = self.run_op("rez", request_id=key, item=ITEM)
        again = self.run_op("rez", request_id=key, item=ITEM)
        other = self.run_op("rez", request_id=key, item=OBJECT)
        self.assertEqual(first["object"], again["object"])
        self.assertTrue(again["replayed"])
        self.assertFalse(other["ok"])
        self.assertEqual(sum(s["type"] == "rez" for s in self.seen), 1)

    def test_reserved_request_survives_lost_response(self):
        key = str(uuid.uuid4())
        with patch.object(m, "exchange", lambda msg: self.viewer(msg) if msg["type"] == "status" else
                          (_ for _ in ()).throw(ConnectionResetError())):
            self.assertFalse(self.run_op("rez", request_id=key, item=ITEM)["ok"])
        self.assertEqual(self.run_op("rez", request_id=key, item=ITEM)["error"], "pending_check_world_and_inventory")
        self.assertTrue(all(s["type"] != "rez" for s in self.seen))

    def test_saved_references_are_scoped_and_rechecked(self):
        self.run_op("project", name="Crawler", refs={"Root": OBJECT})
        self.assertTrue(self.run_op("project", name="Crawler")["refs"]["Root"]["available"])
        self.assertEqual(sum(s["type"] == "inspect" for s in self.seen), 2)
        self.status["account"] = ITEM
        self.assertFalse(self.run_op("project", name="Crawler")["ok"])

    def test_conflict_prevents_undo_and_delta_omits_unchanged(self):
        before = self.checkpoint()
        self.name = "Drive"
        diff = self.run_op("snapshot", name="After", objects=[OBJECT], since=before)
        self.assertEqual(diff["changes"], {OBJECT: {"name": "Drive"}})
        args = dict(id=before, after_id=diff["id"])
        preview = self.run_op("restore", **args)
        self.assertTrue(preview["dry_run"])
        self.assertEqual(self.name, "Drive")
        self.name = "Manual edit"
        result = self.run_op("restore", **args, dry_run=False, token=preview["token"])
        self.assertEqual(result["error"], "intervening_edit")
        self.assertEqual(self.name, "Manual edit")

    def test_script_restore_keeps_code_out_of_database_and_requires_token(self):
        saved = self.source
        before = self.checkpoint(scripts=True)
        self.source = "// version 2"
        after = self.checkpoint(scripts=True)
        args = dict(id=before, after_id=after)
        preview = self.run_op("restore", **args)
        self.assertNotIn(saved, json.dumps(self.run_op("checkpoints", id=before)))
        self.assertNotIn(saved, json.dumps(preview))
        self.assertFalse(self.run_op("restore", **args, dry_run=False)["ok"])
        self.assertTrue(self.run_op("restore", **args, dry_run=False, token=preview["token"])["ok"])
        self.assertEqual(self.source, saved)
        self.assertFalse(next(s for s in self.seen if s["type"] == "script")["running"])

    def test_release_audit_reports_actionable_failures(self):
        result = self.run_op("validate_product", object=OBJECT, max_physics=32, max_land_impact=5,
                             next_owner={"copy": True}, required=["New Script", "Horn"])
        self.assertFalse(result["passed"])
        self.assertEqual({f["check"] for f in result["failures"]},
                         {"permissions", "unnamed_script", "stopped_script", "physics", "missing_content"})
        self.assertTrue(all(not s["screenshot"] for s in self.seen))

    def test_outfit_restore_respects_points_layer_order_and_hud_access(self):
        before = {"hud_access": True, "items": {ITEM: {"kind": "hud", "point": 32},
                  OBJECT: {"kind": "clothing", "layer_index": 0}}}
        after = {"hud_access": True, "items": {ITEM: {"kind": "hud", "point": 33}}}
        plan = m.outfit_plan(before, after, [])
        self.assertEqual([s["type"] for s in plan], ["unwear", "wear", "wear", "move_layer"])
        self.assertEqual(plan[1]["point"], 32)
        after["hud_access"] = False
        with self.assertRaises(m.WorkflowError):
            m.outfit_plan(before, after, [])

    def test_batched_script_options_and_inventory_import(self):
        self.run_op("script", object=OBJECT, scripts=[{"name": "Test", "source": self.source,
                                                        "compile": "lsl2", "running": False}])
        self.assertEqual(self.seen[0]["compile"], "lsl2")
        self.assertFalse(self.seen[0]["running"])
        self.run_op("import_script", path="Test.lsl", compile="lsl_luau")
        self.assertEqual(self.seen[-1]["compile"], "lsl_luau")

    def test_vehicle_metrics_use_speed_samples_and_measure_the_requested_stop(self):
        samples = [{"elapsed_ms": i*1000, "position": [0, 0, 0], "vehicle_position": [0, y, 0],
                    "step": i, "speed_mps": v} for i, (y, v) in enumerate([(0, 0), (2, 4), (6, 4), (8, 0)])]
        stats = m.drive_metrics(samples, brake_step=2)
        self.assertEqual(stats["estimated_path_m"], 8)
        self.assertEqual(stats["displacement_m"], 8)
        self.assertEqual(stats["estimated_braking_m"], 2)
        self.assertEqual(stats["time_to_stop_ms"], 1000)
        self.assertFalse(m.drive_metrics(samples[:3], brake_step=2)["stopped"])
        self.assertFalse(m.drive_metrics([])["available"])

    def test_contact_sheet_keeps_attribution_and_individual_timestamps(self):
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("Pillow optional")
        stream = m.io.BytesIO()
        Image.new("RGB", (50, 50), "green").save(stream, "PNG")
        png = m.base64.b64encode(stream.getvalue()).decode()
        frames = [{"ok": True, "timestamp_ms": t, "png": png} for t in (11, 12)]
        with patch.object(m.PICTURES, "save", return_value="temporary"):
            reply = m.picture_response("views", {"contact_sheet": True}, {"ok": True, "frames": frames})
        self.assertEqual(len(reply["content"]), 2)
        self.assertEqual([r["tile"] for r in frames], [1, 2])
        self.assertEqual([r["timestamp_ms"] for r in frames], [11, 12])

    def test_no_implicit_image_during_orbit_or_trial(self):
        m.call("aurora_views", {"object": OBJECT, "angles": [0, 90], "contact_sheet": True})
        m.call("aurora_drive", {"steps": [{"keys": ["forward"], "duration_ms": 250}]})
        self.assertNotIn("contact_sheet", self.seen[0])
        self.assertTrue(all("screenshot" not in s for s in self.seen))

    def test_preview_never_hides_failed_write(self):
        self.assertIn("request_id", m.TOOLS["aurora_upload"]["inputSchema"]["properties"])
        with self.assertRaises(ValueError):
            m.call("aurora_snapshot", {"name": "X", "outfit": True, "screenshot": {"width": 0}})
        self.assertEqual(self.seen, [])


if __name__ == "__main__":
    unittest.main()
