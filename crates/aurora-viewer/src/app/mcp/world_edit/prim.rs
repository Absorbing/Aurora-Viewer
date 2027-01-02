//! World-only construction. The simulator gives ObjectAdd and Duplicate no
//! request ID. Return only a candidate and never use it for a second write.
use super::{App, BuildCmd, Duration, Instant, NetCommand, State, Step, Uuid, build, json, objects, operations};
use crate::ui::context::{ObjectFacts, flags::OBJECT_YOU_OWNER};
use crate::world::inventory::actions;
use aurora_net::build::{NewPrim, derez};
use glam::Vec3;
use std::collections::HashSet;

const SHAPES: [&str; 13] = [
    "box",
    "right_prism",
    "pyramid",
    "tetrahedron",
    "cylinder",
    "half_cylinder",
    "cone",
    "half_cone",
    "sphere",
    "half_sphere",
    "torus",
    "tube",
    "ring",
];

pub(super) struct Placement {
    before: HashSet<Uuid>,
    center: Vec3,
    expected: Vec3,
    scale: Vec3,
    started: Instant,
    surface: Option<objects::RezSurface>,
    feedback: Option<objects::RezFeedback>,
}

impl super::Edit {
    pub(in crate::app::mcp) fn rez_feedback(&mut self) -> Option<&mut objects::RezFeedback> {
        self.state.placement.as_mut()?.feedback.as_mut()
    }
}

// As in BuildSettings::creation_pose, project the rotated volume onto
// the vertical axis. The demo's build_rez always uses the local Z scale.
fn half_height(rotation: glam::Quat, scale: Vec3, demo: bool) -> f32 {
    if demo {
        scale.z * 0.5
    } else {
        (rotation.conjugate() * Vec3::Z).abs().dot(scale) * 0.5
    }
}

// ObjectAdd, unlike RezInventory, sends the ray endpoint unchanged.
// Trace through a supporting object. Terrain and the offline preview
// take the exact hit position.
fn prim_endpoint(start: Vec3, surface: objects::RezSurface, demo: bool) -> Vec3 {
    if surface.object.is_some() && !demo {
        surface.point * 2.0 - start
    } else {
        surface.point
    }
}

impl Placement {
    fn poll(&self, app: &App) -> Result<Step, String> {
        if self.started.elapsed() < Duration::from_millis(600) {
            return Ok(Step::Wait);
        }
        let w = &app.world;
        let mut candidates = w.objects.iter().filter(|(_, o)| {
            Some(o.key.region) == w.main_region
                && !o.is_avatar()
                && !o.is_client_preview()
                && o.parent_id == 0
                && o.update_flags & OBJECT_YOU_OWNER != 0
                && !self.before.contains(&o.full_id)
                && o.scale.abs_diff_eq(self.scale, 0.002)
                && o.position.distance(self.expected) < 1.0
        });
        let first = candidates.next();
        if candidates.next().is_some() {
            return Err("ambiguous_rez_check_world".into());
        }
        if let Some(message) = self.feedback.as_ref().and_then(|f| f.message.as_ref()) {
            return Ok(Step::Finish(
                json!({"ok":false,"submitted":true,"error":if first.is_some() {"ambiguous_rez_check_world"} else {"rez_refused"},
                "candidate_object":first.map(|(_,o)|o.full_id),"simulator_message":message,"untrusted":true,"check_world":true,
                "request_id_confirmed":false,"target":self.center.to_array(),"surface":self.surface.map(objects::RezSurface::detail)}),
            ));
        }
        if let Some((_, o)) = first {
            objects::readable(app, o.full_id)?;
            return Ok(Step::Finish(json!({"ok":true,"submitted":true,"candidate":true,"object":o.full_id,
                "request_id_confirmed":false,"target":self.center.to_array(),"position":o.position.to_array(),
                "surface":self.surface.map(objects::RezSurface::detail),"position_error_mm":self.center.distance(o.position)*1000.0})));
        }
        if self.started.elapsed() > Duration::from_secs(12) {
            return Err("rez_unconfirmed_check_world".into());
        }
        Ok(Step::Wait)
    }
}

pub(super) struct Taking {
    before: HashSet<Uuid>,
    item_name: String,
    folder: Uuid,
    started: Instant,
}

impl Taking {
    fn poll(&self, app: &App, object: Uuid) -> Result<Step, String> {
        let w = &app.world;
        let mut candidates = w
            .inventory
            .items
            .values()
            .filter(|it| it.asset_type == 6 && it.parent == self.folder && it.name == self.item_name && !self.before.contains(&it.id));
        let first = candidates.next();
        if candidates.next().is_some() {
            return Err("take_ambiguous_check_inventory_and_world".into());
        }
        if let Some(item) = first
            && w.objects.index_of_uuid(&object).is_none()
        {
            return Ok(Step::Finish(
                json!({"ok":true,"submitted":true,"object":object,"folder":self.folder,
                "candidate_item":item.id,"removed_from_world":true}),
            ));
        }
        if self.started.elapsed() > Duration::from_secs(14) {
            return Err("take_unconfirmed_check_inventory_and_world".into());
        }
        Ok(Step::Wait)
    }
}

fn occupied(app: &App, root: usize) -> bool {
    let w = &app.world;
    w.objects
        .avatars()
        .any(|(_, avatar)| w.objects.parent_of(avatar).is_some_and(|i| build::root_of(w, i) == root))
}

impl State {
    fn place(
        &mut self,
        app: &App,
        center: Vec3,
        scale: Vec3,
        landing: Option<(objects::RezSurface, f32)>,
        cmd: BuildCmd,
        dry: bool,
    ) -> Result<Step, String> {
        if !app.world.rlva_can_rez(None) {
            return Err("rez_restricted".into());
        }
        let surface = landing.map(|(hit, _)| hit);
        let expected = landing.map_or(center, |(hit, height)| hit.point + Vec3::Z * height);
        if dry {
            return Ok(Step::Finish(
                json!({"ok":true,"dry_run":true,"submitted":false,"target":center.to_array(),"scale":scale.to_array(),
                    "surface":surface.map(objects::RezSurface::detail)}),
            ));
        }
        self.placement = Some(Placement {
            before: app.world.objects.iter().map(|(_, o)| o.full_id).collect(),
            surface,
            feedback: surface.map(|_| objects::RezFeedback::new(&app.world, String::new())),
            center,
            expected,
            scale,
            started: Instant::now(),
        });
        Ok(Step::send(NetCommand::Build(cmd)))
    }

    pub(super) fn create(&mut self, app: &App, kind: &str, position: [f32; 3], scale: [f32; 3], dry: bool) -> Result<Step, String> {
        if let Some(job) = &self.placement {
            return job.poll(app);
        }
        let i = SHAPES.iter().position(|name| *name == kind).ok_or("unknown_prim_kind")?;
        let w = &app.world;
        let center = objects::point(app, position)?;
        let scale = Vec3::from_array(scale);
        if !scale.is_finite() || w.prim_limits().clamp3(scale) != scale {
            return Err("invalid_prim_scale".into());
        }
        let shapes = build::shapes::shapes();
        let shape = &shapes[i];
        let s = &app.settings.build;
        if !w.rlva_can_rez(None) {
            return Err("rez_restricted".into());
        }
        let height = half_height(shape.rotation(), scale, app.demo);
        let Some(surface) = objects::RezSurface::find(w, &app.scene, center, height) else {
            return Ok(objects::RezSurface::missing(center));
        };
        let start = center + Vec3::Z * 2.0;
        // Don't request CREATE_SELECTED or change the user's selection.
        let prim = NewPrim {
            handle: w.main_region.ok_or("no_region")?,
            group_id: w.group_for_rez(s.rez_under_land_group),
            pcode: aurora_prim::params::LL_PCODE_VOLUME,
            material: s.new_prim_material,
            add_flags: 0,
            shape: shape.raw(),
            ray_start: start,
            ray_end: prim_endpoint(start, surface, app.demo),
            ray_target: surface.object.unwrap_or_default(),
            ray_end_is_intersection: false,
            bypass_raycast: surface.object.is_none(),
            scale,
            rotation: shape.rotation(),
            state: 0,
        };
        self.place(app, center, scale, Some((surface, height)), BuildCmd::Add(Box::new(prim)), dry)
    }

    pub(super) fn duplicate(&mut self, app: &App, object: Uuid, offset: [f32; 3], dry: bool) -> Result<Step, String> {
        if let Some(job) = &self.placement {
            return job.poll(app);
        }
        let idx = objects::editable(app, object)?;
        let w = &app.world;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        if o.parent_id != 0 || build::root_of(w, idx) != idx || !build::copyable_object(w, idx) || !w.rlva_can_take_copy(idx) {
            return Err("copyable_world_root_required".into());
        }
        let offset = Vec3::from_array(offset);
        if !offset.is_finite() || offset.length() < 0.001 {
            return Err("nonzero_offset_required".into());
        }
        let center = objects::point(app, (o.position + offset).to_array())?;
        let cmd = BuildCmd::Duplicate {
            handle: o.key.region,
            local_ids: vec![o.key.local_id],
            offset,
            flags: 0,
            group_id: w.group_for_rez(app.settings.build.rez_under_land_group),
        };
        self.place(app, center, o.scale, None, cmd, dry)
    }

    pub(super) fn unlink(&mut self, app: &App, object: Uuid, root: Uuid, dry: bool) -> Result<Step, String> {
        let w = &app.world;
        if let Some(when) = self.sent {
            if let Some(i) = w.objects.index_of_uuid(&object)
                && w.objects.get(i).is_some_and(|o| o.parent_id == 0)
                && w.objects
                    .index_of_uuid(&root)
                    .and_then(|r| w.objects.get(r))
                    .is_some_and(|o| o.parent_id == 0)
            {
                return Ok(Step::Finish(
                    json!({"ok":true,"submitted":true,"object":object,"previous_root":root,"verified":true}),
                ));
            }
            if when.elapsed() > Duration::from_secs(10) {
                return Err("unlink_unconfirmed_check_world".into());
            }
            return Ok(Step::Wait);
        }
        let idx = objects::editable(app, object)?;
        let r = objects::editable(app, root)?;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        if idx == r
            || build::root_of(w, idx) != r
            || w.objects.get(r).is_none_or(|x| x.parent_id != 0)
            || !objects::individual(app, idx, true)?.can_unlink(w)
            || occupied(app, r)
        {
            return Err("expected_unoccupied_linked_world_child".into());
        }
        if dry {
            return Ok(Step::Finish(
                json!({"ok":true,"dry_run":true,"object":object,"root":root,"submitted":false}),
            ));
        }
        self.sent = Some(Instant::now());
        Ok(Step::send(NetCommand::Build(BuildCmd::Delink {
            handle: o.key.region,
            local_ids: vec![o.key.local_id],
        })))
    }

    pub(super) fn take(&mut self, app: &mut App, object: Uuid, confirm: Uuid, folder: Option<Uuid>, dry: bool) -> Result<Step, String> {
        let w = &app.world;
        if object != confirm || object.is_nil() {
            return Err("confirm_exact_root_uuid".into());
        }
        if w.rlva.has("showinv") {
            return Err("inventory_query_refused".into());
        }
        if let Some(job) = &self.taking {
            return job.poll(app, object);
        }
        let idx = objects::editable(app, object)?;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        let f = o.update_flags;
        // LLSelectMgr::derezObjects plus a stricter MCP rule: only our own
        // unoccupied, modifiable world root. No trash or return destination.
        if o.parent_id != 0
            || build::root_of(w, idx) != idx
            || build::select_type(w, idx) != build::SelectType::World
            || f & OBJECT_YOU_OWNER == 0
            || !w.rlva_can_delete_or_return(idx)
            || occupied(app, idx)
            || !ObjectFacts::from_flags(f, 0, f, &[], false, false).take
        {
            return Err("take_requires_own_unoccupied_world_root".into());
        }
        let folder = folder
            .or_else(|| actions::system(&w.inventory, 6))
            .filter(|f| operations::destination(app, *f))
            .ok_or("invalid_destination")?;
        if self.query.began.is_none() {
            self.query.start(app, idx, true, false, false)?;
            return Ok(Step::Wait);
        }
        let Some(p) = self.query.properties.as_ref() else {
            if self.query.elapsed() > Duration::from_secs(8) {
                return Err("properties_unconfirmed".into());
            }
            return Ok(Step::Wait);
        };
        if p.owner_id != w.agent_id || p.name.is_empty() {
            return Err("take_owner_unconfirmed".into());
        }
        if dry {
            return Ok(Step::Finish(
                json!({"ok":true,"dry_run":true,"object":object,"folder":folder,"submitted":false}),
            ));
        }
        self.taking = Some(Taking {
            before: w
                .inventory
                .items
                .values()
                .filter(|it| it.asset_type == 6 && it.parent == folder)
                .map(|it| it.id)
                .collect(),
            item_name: p.name.clone(),
            folder,
            started: Instant::now(),
        });
        Ok(Step::send(NetCommand::Build(BuildCmd::DeRez {
            handle: o.key.region,
            local_ids: vec![o.key.local_id],
            destination: derez::TAKE_INTO_AGENT_INVENTORY,
            destination_id: folder,
            group_id: w.groups.active,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_rez_tracks_the_height_of_a_rotated_prim() {
        let scale = Vec3::new(6.0, 1.0, 0.5);
        let turned = glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        assert!((half_height(turned, scale, false) - 3.0).abs() < 0.001);
        assert_eq!(half_height(turned, scale, true), 0.25);
        assert_eq!(half_height(glam::Quat::IDENTITY, scale, false), 0.25);
    }

    #[test]
    fn mcp_rez_prim_crosses_the_platform_but_stops_at_terrain() {
        let start = Vec3::new(40.0, 50.0, 1004.0);
        let mut surface = objects::RezSurface {
            point: Vec3::new(40.0, 50.0, 1000.0),
            object: Some(Uuid::from_u128(777)),
        };
        assert_eq!(prim_endpoint(start, surface, false), Vec3::new(40.0, 50.0, 996.0));
        assert_eq!(prim_endpoint(start, surface, true), surface.point);
        surface.object = None;
        assert_eq!(prim_endpoint(start, surface, false), surface.point);
    }

    #[test]
    fn shape_names_are_unique_and_match_the_native_count() {
        assert_eq!(SHAPES.iter().collect::<HashSet<_>>().len(), 13);
        assert_eq!(SHAPES[4], "cylinder");
        assert_eq!(SHAPES[8], "sphere");
        assert_eq!(SHAPES[12], "ring");
    }
}
