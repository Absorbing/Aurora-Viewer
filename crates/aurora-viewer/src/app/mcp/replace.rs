//! A linked mesh swap joins the viewer's guided transaction after a read-only
//! inventory/physics preflight. Only the independent staging mesh is painted.
use super::{
    Action, App, Step,
    materials::{Readback, material},
    objects, recovery,
};
use crate::build::{
    self, BuildTool, SelectType,
    materials::GltfUpdate,
    replace::{Draft, Job, Options, Stage},
    texture_copy,
};
use crate::scene::legacy_mat::LegacyMaterial;
use aurora_assets::material::PbrOverride;
use aurora_net::{NetCommand, build::BuildCmd};
use aurora_prim::te::TextureFace;
use serde_json::{Value, json};
use uuid::Uuid;

struct Face {
    dest: u8,
    te: TextureFace,
    legacy: Option<LegacyMaterial>,
    pbr: Uuid,
    over: PbrOverride,
    override_write: bool,
}
fn mapping(old: usize, new: usize, requested: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if old == 0 || old > 255 || new == 0 || new > 255 {
        return Err("invalid_mesh_faces".into());
    }
    let faces = match requested {
        Some(list) => list.to_vec(),
        None if old == new => (0..old as u8).collect(),
        _ => return Err("explicit_face_mapping_required".into()),
    };
    let mut seen = std::collections::HashSet::new();
    if faces.len() != old || faces.iter().any(|&face| usize::from(face) >= new || !seen.insert(face)) {
        return Err("expected_one_unique_destination_per_source_face".into());
    }
    Ok(faces)
}

fn faces(app: &App, old: usize, new: usize, map: &[u8]) -> Result<Vec<Face>, String> {
    let w = &app.world;
    let before = w.objects.get(old).and_then(|o| o.te.as_ref()).ok_or("texture_entry_unavailable")?;
    let after = w.objects.get(new).and_then(|o| o.te.as_ref()).ok_or("texture_entry_unavailable")?;
    let creator = texture_copy::creator_owned(&app.build, w, old);
    let free = |asset| {
        texture_copy::availability(
            &w.inventory,
            w.agent_id,
            asset,
            creator,
            texture_copy::held(&app.build, w, old, asset),
        )
        .full
    };
    let mut result = Vec::new();
    for (i, &dest) in map.iter().enumerate() {
        let te = *before.faces.get(i).ok_or("missing_face")?;
        if te.has_media() || after.faces.get(dest as usize).is_none_or(TextureFace::has_media) {
            return Err("media_face_requires_manual_review".into());
        }
        let pbr = material(&w.objects.get(old).ok_or("missing_face")?.extra.render_materials, i as u8);
        let over = BuildTool::gltf_override(w, old, i as u8);
        if pbr.is_nil() && over != PbrOverride::default() {
            return Err("override_without_material".into());
        }
        let override_write = over != PbrOverride::default() || BuildTool::gltf_override(w, new, dest) != PbrOverride::default();
        let legacy = if te.material_id.is_nil() {
            None
        } else {
            let m = app.scene.legacy_mats.peek(&te.material_id).ok_or("legacy_material_not_loaded")?;
            if !texture_copy::can_copy(&w.inventory, w.agent_id, m.normal_map)
                || !texture_copy::can_copy(&w.inventory, w.agent_id, m.specular_map)
            {
                return Err("legacy_map_copy_denied".into());
            }
            Some((*m).clone())
        };
        if !free(te.texture) || !free(pbr) || !over.textures.iter().copied().all(free) {
            return Err("appearance_requires_interactive_transfer".into());
        }
        result.push(Face {
            dest,
            te,
            legacy,
            pbr,
            over,
            override_write,
        });
    }
    Ok(result)
}

fn paint(app: &mut App, new: usize, expected: &[Face], read: &mut Readback) -> Result<(), String> {
    let mut tool = objects::individual(app, new, true)?;
    tool.refresh_selection_face_counts(&app.world, |id| app.scene.meshes.face_count(id));
    let o = app.world.objects.get(new).ok_or("unknown_object")?;
    let id = o.full_id;
    tool.faces.insert(o.key, expected.iter().map(|f| f.dest).collect());
    let selected = tool.sel_te(&app.world);
    if selected.len() != expected.len() || expected.iter().any(|f| !selected.contains(&(new, f.dest))) {
        return Err("face_selection_changed".into());
    }
    let mut gltf = Vec::new();
    let mut legacy = Vec::new();
    for f in expected {
        if !f.pbr.is_nil() || !material(&o.extra.render_materials, f.dest).is_nil() || f.override_write {
            gltf.push(GltfUpdate {
                object: new,
                face: f.dest,
                asset: Some(f.pbr),
                over: (!f.pbr.is_nil()).then(|| f.over.clone()),
            });
        }
        if f.legacy.is_some() || o.te.as_ref().is_some_and(|te| !te.faces[f.dest as usize].material_id.is_nil()) {
            legacy.push((new, f.dest, f.legacy.clone()));
        }
    }
    tool.edit_faces(&mut app.world, |te, _, face| {
        if let Some(f) = expected.iter().find(|f| f.dest == face) {
            let material_id = te.material_id;
            *te = f.te;
            te.material_id = material_id;
        }
    });
    objects::flush(app, &mut tool);
    let start = app.build.out.len();
    app.build.legacy_put(&app.world, legacy);
    app.build.gltf_update(&mut app.world, gltf);
    read.begin(id, &app.build.out[start..]);
    app.flush_build();
    Ok(())
}

impl Face {
    fn matches(&self, mut actual: TextureFace, pbr: Uuid, legacy: Option<&LegacyMaterial>, over: &PbrOverride) -> bool {
        // A region can assign a new ID to identical legacy material data.
        if self.legacy.is_none() != actual.material_id.is_nil() || self.legacy.as_ref() != legacy {
            return false;
        }
        actual.material_id = self.te.material_id;
        pbr == self.pbr && actual == self.te && over == &self.over
    }
}

fn mismatched_faces(app: &App, idx: usize, expected: &[Face], read: &Readback) -> Vec<u8> {
    expected
        .iter()
        .filter_map(|f| {
            let Some((actual, pbr)) = read.observed.as_ref().and_then(|faces| faces.get(f.dest as usize)) else {
                return Some(f.dest);
            };
            let legacy = (!actual.material_id.is_nil())
                .then(|| app.scene.legacy_mats.peek(&actual.material_id))
                .flatten();
            let current = BuildTool::gltf_override(&app.world, idx, f.dest);
            if let Some(sides) = &read.overrides {
                let received = sides
                    .iter()
                    .find(|(face, _)| *face == f.dest)
                    .map(|(_, over)| over)
                    .cloned()
                    .unwrap_or_default();
                if received != current {
                    return Some(f.dest);
                }
            }
            (!f.matches(*actual, *pbr, legacy.as_deref(), &current)).then_some(f.dest)
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Swap {
    job: Option<Uuid>,
    checkpoint: Option<recovery::Save>,
    record: Value,
    expected: Vec<Face>,
    staged: bool,
    sent: bool,
    relink_saved: bool,
    postflight: bool,
    rollback_saved: bool,
    final_answer: Option<Value>,
}

impl Swap {
    fn postflight(&mut self, app: &mut App, new: Uuid, read: &mut Readback) -> Result<bool, &'static str> {
        if self.expected.is_empty() {
            return Ok(true);
        }
        if !self.postflight {
            // No material writes after staging. Start a fresh request for the
            // now-linked prim, independently of the native transaction's reads.
            read.begin(new, &[]);
            self.postflight = true;
        }
        if !read.ready(app).map_err(|_| "post_relink_readback_unavailable")? {
            return Ok(false);
        }
        let idx = app.world.objects.index_of_uuid(&new).ok_or("replacement_lost")?;
        let mismatches = mismatched_faces(app, idx, &self.expected, read);
        self.record["override_evidence"] = json!(if app.demo {
            "demo"
        } else if read.overrides.is_some() {
            "post_relink_event"
        } else if self.expected.iter().any(|face| face.override_write) {
            // An unchanged override need not be broadcast again on link.
            "staging_event_and_live_state"
        } else {
            "default_live_state"
        });
        self.record["mismatched_faces"] = json!(mismatches);
        if !mismatches.is_empty() {
            return Err("post_relink_appearance_mismatch");
        }
        self.record["post_relink_faces"] = json!(self.expected.len());
        Ok(true)
    }

    pub fn release(&mut self, app: &mut App) {
        let Some(id) = self.job else { return };
        if let Some(j) = app
            .build
            .replacement
            .job
            .as_mut()
            .filter(|j| j.mcp_tolerance.is_some() && !j.stage.terminal())
        {
            if j.approved {
                j.stop_agent();
                // The native job can outlive a cancelled or timed-out MCP
                // request. Leave a pending record with the backup location,
                // never a claim that restoration finished.
                if self.checkpoint.is_none() {
                    self.record["phase"] = json!("rollback");
                    self.record["backup_folder"] = json!(j.backup_folder());
                    self.record["verification_error"] = json!(j.audit_failure());
                    let _ = recovery::Save::start(app, id, self.record.clone());
                }
            } else {
                let ids = j.inventory_ids();
                app.build.replacement.job = None;
                let local_ids = ids
                    .iter()
                    .filter_map(|id| app.world.objects.index_of_uuid(id))
                    .filter(|&i| !objects::locked(app, i))
                    .filter_map(|i| app.world.objects.get(i).map(|o| o.key.local_id))
                    .collect();
                if let Some(handle) = app.world.main_region {
                    app.send(NetCommand::Build(BuildCmd::Deselect { handle, local_ids }));
                }
            }
        }
    }
    pub fn poll(&mut self, app: &mut App, action: &Action, read: &mut Readback) -> Result<Step, String> {
        let Action::ReplaceMesh {
            object,
            replacement,
            dry_run,
            tolerance_mm,
            preserve_contents,
            preserve_appearance,
            face_mapping,
        } = action
        else {
            unreachable!()
        };
        let (old, new) = (*object, *replacement);
        let dry = dry_run.unwrap_or(true);
        if app.world.rlva.has("showinv") || app.world.rlva.has("viewscript") {
            return Err("restricted".into());
        }
        if let Some(save) = &self.checkpoint {
            if !save.ready()? {
                return Ok(Step::Wait);
            }
            self.checkpoint = None;
            if let Some(answer) = self.final_answer.take() {
                return Ok(Step::Finish(answer));
            }
        }
        if self.job.is_none() {
            if app.build.replacement_active() {
                return Err("replacement_busy".into());
            }
            let target = objects::editable(app, old)?;
            let source = objects::editable(app, new)?;
            let w = &app.world;
            let root = build::root_of(w, target);
            if root == target || build::select_type(w, target) != SelectType::World || build::select_type(w, source) != SelectType::World {
                return Err("world_child_and_independent_mesh_required".into());
            }
            let members = build::family(w, root);
            let number = members.iter().position(|&i| i == target).ok_or("missing_link")? + 1;
            let draft = Draft {
                target: old,
                number,
                source: Some(new),
                picking: false,
            };
            let options = Options {
                contents: preserve_contents.unwrap_or(true),
                size: true,
                ..Options::default()
            };
            let mut job = Job::new(&app.build, w, &draft, options)?;
            let tolerance = tolerance_mm.map_or(5, |t| t.0);
            job.mcp_tolerance = Some(f32::from(tolerance) / 1000.);
            let mut snapshot = Vec::new();
            for i in members.iter().copied().chain(std::iter::once(source)) {
                let part = w.objects.get(i).ok_or("missing_link")?;
                objects::editable(app, part.full_id)?;
                let (pos, rot) = build::replace::region_transform(w, i).ok_or("unknown_transform")?;
                snapshot
                    .push(json!({"object":part.full_id,"position":pos.to_array(),"rotation":rot.to_array(),"scale":part.scale.to_array()}));
            }
            let count = |idx| -> Result<Option<usize>, String> {
                let mesh = w
                    .objects
                    .get(idx)
                    .and_then(|o| o.visual_volume().sculpt)
                    .filter(|s| s.is_mesh())
                    .ok_or("mesh_required")?;
                Ok(app.scene.meshes.face_count(&mesh.texture))
            };
            let (Some(a), Some(b)) = (count(target)?, count(source)?) else {
                return Ok(Step::Wait);
            };
            let map = if preserve_appearance.unwrap_or(true) {
                mapping(a, b, face_mapping.as_deref())?
            } else {
                Vec::new()
            };
            let id = Uuid::new_v4();
            self.record = json!({"kind":"replace_mesh","job":id,"status":"pending_check_world","phase":"staging",
                "object":old,"replacement":new,"link":number,"tolerance_mm":tolerance,"before":snapshot,
                "preserve_contents":options.contents,"face_mapping":map,"dry_run":dry});
            self.job = Some(id);
            app.build.replacement.job = Some(job);
            return Ok(Step::Wait);
        }
        let id = self.job.ok_or("replacement_lost")?;
        let j = app
            .build
            .replacement
            .job
            .as_ref()
            .filter(|j| j.source == new && j.target == old && j.mcp_tolerance.is_some())
            .ok_or("replacement_lost")?;
        if j.stage.terminal() {
            let ok = j.stage == Stage::Done;
            let mut answer = json!({"ok":ok,"job":id,"object":new,"original":old,"link":j.number,"message":j.message,
                "appearance_verified":ok && self.record["post_relink_faces"].as_u64().is_some_and(|n| n > 0),
                "override_evidence":self.record["override_evidence"],"mismatched_faces":self.record["mismatched_faces"],
                "permissions_verified":ok,"contents_verified":ok,"placement_verified":ok,
                "rollback":j.rollback_status(),
                "original_retained":app.world.objects.index_of_uuid(&old).is_some()});
            if !ok {
                answer["error"] = json!("replacement_failed");
                answer["verification_error"] = json!(j.audit_failure());
                answer["backup_folder"] = json!(j.backup_folder());
            }
            if dry {
                return Ok(Step::Finish(answer));
            }
            self.record["status"] = json!(if ok { "complete" } else { "failed" });
            self.record["phase"] = json!(format!("{:?}", j.stage));
            self.record["result"] = answer.clone();
            self.checkpoint = Some(recovery::Save::start(app, id, self.record.clone())?);
            self.final_answer = Some(answer);
            return Ok(Step::Wait);
        }
        for part in j.inventory_ids() {
            if let Some(idx) = app.world.objects.index_of_uuid(&part)
                && objects::locked(app, idx)
            {
                return Err("user_editing_linkset".into());
            }
        }
        if j.rollback_status() == "in_progress" && !self.rollback_saved && !dry {
            self.record["phase"] = json!("rollback");
            self.record["verification_error"] = json!(j.audit_failure());
            self.record["backup_folder"] = json!(j.backup_folder());
            self.checkpoint = Some(recovery::Save::start(app, id, self.record.clone())?);
            self.rollback_saved = true;
            return Ok(Step::Wait);
        }
        if j.audit_pending() {
            if !self.postflight && self.record["phase"] != "verify_relink" {
                self.record["phase"] = json!("verify_relink");
                self.record["backup_folder"] = json!(j.backup_folder());
                self.checkpoint = Some(recovery::Save::start(app, id, self.record.clone())?);
                return Ok(Step::Wait);
            }
            let result = match self.postflight(app, new, read) {
                Ok(false) => return Ok(Step::Wait),
                Ok(true) => Ok(()),
                Err(reason) => Err(reason),
            };
            app.build
                .replacement
                .job
                .as_mut()
                .ok_or("replacement_lost")?
                .confirm_appearance(result);
            return Ok(Step::Wait);
        }
        if j.stage != Stage::ReadScripts || j.approved {
            return Ok(Step::Wait);
        }
        let target = objects::editable(app, old)?;
        let source = objects::editable(app, new)?;
        if !self.staged {
            let map: Vec<u8> = serde_json::from_value(self.record["face_mapping"].clone()).map_err(|_| "invalid_map")?;
            if !map.is_empty() {
                self.expected = faces(app, target, source, &map)?;
            }
            let (contents, scripts) = j.inventory_counts();
            self.record["contents_to_copy"] = json!(contents);
            self.record["scripts_involved"] = json!(scripts);
            if dry {
                self.record["status"] = json!("preview");
                self.record["phase"] = json!("preflight");
                return Ok(Step::Finish(json!({"ok":true,"dry_run":true,"plan":self.record})));
            }
            self.checkpoint = Some(recovery::Save::start(app, id, self.record.clone())?);
            self.staged = true;
            return Ok(Step::Wait);
        }
        if !self.sent {
            if !self.expected.is_empty() {
                paint(app, source, &self.expected, read)?;
            }
            self.sent = true;
            return Ok(Step::Wait);
        }
        if !self.expected.is_empty() {
            if !read.ready(app)? {
                return Ok(Step::Wait);
            }
            if !app.demo && self.expected.iter().any(|f| f.override_write) && !read.await_override()? {
                return Ok(Step::Wait);
            }
            if !mismatched_faces(app, source, &self.expected, read).is_empty() {
                return Err("staging_appearance_mismatch_original_unchanged".into());
            }
        }
        if !self.relink_saved {
            self.record["phase"] = json!("relink");
            self.record["staging_appearance_verified"] = json!(!self.expected.is_empty());
            self.checkpoint = Some(recovery::Save::start(app, id, self.record.clone())?);
            self.relink_saved = true;
            return Ok(Step::Wait);
        }
        app.build.replacement.job.as_mut().ok_or("replacement_lost")?.approved = true;
        Ok(Step::Wait)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_checks_texture_settings_material_and_override_per_destination() {
        let expected = Face {
            dest: 2,
            te: TextureFace::default(),
            legacy: None,
            pbr: Uuid::new_v4(),
            over: PbrOverride {
                roughness_factor: Some(0.7),
                ..Default::default()
            },
            override_write: true,
        };
        assert!(expected.matches(expected.te, expected.pbr, None, &expected.over));
        let mut wrong = expected.te;
        wrong.texture = Uuid::new_v4();
        assert!(!expected.matches(wrong, expected.pbr, None, &expected.over));
        let mut wrong = expected.te;
        wrong.material_id = Uuid::new_v4();
        assert!(!expected.matches(wrong, expected.pbr, None, &expected.over));
        assert!(!expected.matches(expected.te, Uuid::nil(), None, &expected.over));
        assert!(!expected.matches(expected.te, expected.pbr, None, &PbrOverride::default()));
    }

    #[test]
    fn replacement_map_requires_explicit_unique_destinations() {
        assert_eq!(mapping(2, 2, None).unwrap(), vec![0, 1]);
        assert_eq!(mapping(2, 3, Some(&[2, 0])).unwrap(), vec![2, 0]);
        assert!(mapping(2, 3, None).is_err());
        assert!(mapping(2, 2, Some(&[0, 0])).is_err());
        assert!(mapping(2, 2, Some(&[1, 2])).is_err());
    }
}
