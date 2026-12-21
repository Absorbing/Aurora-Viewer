//! Invoke the same selection, permission, and network paths as the build tools.
//! Keep UUIDs across frames. Object table slots can be recycled while we wait.
use super::{Action, App, Step, Surface};
use crate::build::{self, EditMode, SelectType, materials::GltfUpdate};
use crate::ui::context::flags::OBJECT_YOU_OWNER;
use crate::world::inventory::actions;
use aurora_net::{NetCommand, build::BuildCmd};
use glam::{Quat, Vec3};
use serde_json::json;
use std::collections::HashSet;
use uuid::Uuid;

pub(super) struct Edit {
    action: Action,
    selected: bool,
    linked: bool,
    before: Option<HashSet<Uuid>>,
}

fn point(app: &App, xyz: [f32; 3]) -> Result<Vec3, String> {
    let p = Vec3::from_array(xyz);
    let region = app.world.main().ok_or("no_region")?;
    if !p.is_finite() || p.x < 0.0 || p.y < 0.0
        || p.x >= region.heightmap.size_x as f32 || p.y >= region.heightmap.size_y as f32
    {
        return Err("invalid_region_position".into());
    }
    Ok(p)
}

fn owned(app: &App, id: Uuid) -> Result<usize, String> {
    let w = &app.world;
    let idx = w.objects.index_of_uuid(&id).ok_or("unknown_object")?;
    let o = w.objects.get(idx).ok_or("unknown_object")?;
    let root = w.objects.get(build::root_of(w, idx)).ok_or("unknown_root")?;
    if id.is_nil() || o.is_avatar() || root.parent_id != 0 || Some(o.key.region) != w.main_region
        || build::select_type(w, idx) != SelectType::World
        || root.update_flags & OBJECT_YOU_OWNER == 0
        || !build::selectable(w, idx)
    {
        return Err("owned_editable_world_object_required".into());
    }
    Ok(idx)
}

fn select(app: &mut App, selected: &mut bool, indices: &[usize], child: bool) -> Result<(), String> {
    if !*selected {
        let mut settings = app.settings.build.clone();
        settings.edit_linked = child;
        app.build.select_many(&mut app.world, &settings, indices);
        app.flush_build();
        *selected = true;
    }
    if app.build.selection_linked != child || app.build.selection.len() != indices.len()
        || !app.build.selection.iter().zip(indices).all(|(key, &idx)| app.world.objects.index_of(key) == Some(idx))
    {
        return Err("selection_changed_or_denied".into());
    }
    Ok(())
}

fn inspect(app: &App, id: Uuid) -> Result<Step, String> {
    let idx = owned(app, id)?;
    let w = &app.world;
    let o = w.objects.get(idx).ok_or("unknown_object")?;
    let root = build::root_of(w, idx);
    let members: Vec<_> = build::family(w, root)
        .into_iter()
        .filter_map(|i| w.objects.get(i))
        .filter(|p| !p.is_avatar())
        .map(|p| p.full_id)
        .collect();
    let (pos, rot, _) = crate::scene::Scene::object_transform(w, idx, std::time::Instant::now(), 0)
        .ok_or("object_not_ready")?;
    let mesh = o.visual_volume().sculpt.filter(|s| s.is_mesh());
    let faces = match mesh {
        Some(m) => app.scene.meshes.face_count(&m.texture),
        None => Some(app.build.num_faces(w, idx)),
    };
    Ok(Step::Finish(json!({
        "ok":true,"object":id,"root":w.objects.get(root).map(|p| p.full_id),
        "members":members,"position":pos.to_array(),"rotation":rot.to_array(),
        "scale":o.scale.to_array(),"faces":faces,"modify":app.build.can_modify(w, idx)
    })))
}

fn apply(app: &mut App, selected: &mut bool, id: Uuid, item: Uuid, face: u8, kind: Surface) -> Result<Step, String> {
    let idx = owned(app, id)?;
    select(app, selected, &[idx], true)?;
    if !app.build.can_modify(&app.world, idx) {
        return Err("modify_denied".into());
    }
    app.build.refresh_selection_face_counts(&app.world, |id| app.scene.meshes.face_count(id));
    if !app.build.face_count_known(&app.world, idx) {
        return Ok(Step::Wait);
    }
    let o = app.world.objects.get(idx).ok_or("unknown_object")?;
    if usize::from(face) >= app.build.num_faces(&app.world, idx) {
        return Err("invalid_face".into());
    }
    let Some(tf) = o.te.as_deref().and_then(|te| te.faces.get(usize::from(face))) else {
        return Ok(Step::Wait);
    };
    let inv = &app.world.inventory;
    let item = actions::original(inv, item).and_then(|key| inv.items.get(&key)).ok_or("unknown_item")?;
    let compatible = match kind {
        Surface::Texture => actions::texture_asset(inv, item.id).is_some(),
        Surface::Material => item.asset_type == 57,
    };
    if !compatible || item.asset_id.is_nil() {
        return Err("wrong_or_unavailable_inventory_asset".into());
    }
    if build::texture_copy::requires_contents(inv, item, app.world.agent_id) {
        return Err("item_requires_interactive_transfer".into());
    }
    let (item, asset) = (item.id, item.asset_id);
    let unchanged = matches!(kind, Surface::Texture) && tf.texture == asset;
    app.build.faces.insert(o.key, vec![face]);
    if app.build.sel_te(&app.world) != [(idx, face)] {
        return Err("face_selection_changed".into());
    }
    app.build.admit_item(&mut app.world, item, &[idx])?;
    match kind {
        Surface::Texture => app.build.edit_faces(&mut app.world, |tf, _, _| tf.texture = asset),
        Surface::Material => app.build.gltf_update(&mut app.world, vec![GltfUpdate {
            object: idx,
            face,
            asset: Some(asset),
            over: None,
        }]),
    }
    app.flush_build();
    Ok(Step::Finish(json!({"ok":true,"object":id,"face":face,"item":item,"submitted":!unchanged})))
}

fn transform(
    app: &mut App, selected: &mut bool, id: Uuid, position: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>, scale: Option<[f32; 3]>,
) -> Result<Step, String> {
    let idx = owned(app, id)?;
    let child = idx != build::root_of(&app.world, idx);
    let position = position.map(|p| point(app, p)).transpose()?;
    let scale = scale.map(Vec3::from_array);
    let rotation = rotation.map(Quat::from_array);
    if position.is_none() && scale.is_none() && rotation.is_none() {
        return Err("empty_transform".into());
    }
    if scale.is_some_and(|s| !s.is_finite() || app.world.prim_limits().clamp3(s) != s)
        || rotation.is_some_and(|q| !q.is_finite() || !q.length_squared().is_finite() || q.length_squared() < 1e-10)
    {
        return Err("invalid_scale_or_rotation".into());
    }
    let mode = if scale.is_some() { EditMode::Stretch } else { EditMode::Move };
    if !build::can_transform(&app.world, idx, child, mode) {
        return Err("transform_denied".into());
    }
    select(app, selected, &[idx], child)?;
    let mut settings = app.settings.build.clone();
    settings.edit_linked = child;
    app.build.set_transform(&mut app.world, &settings, position, scale, rotation.map(|q| q.normalize()), true);
    let sent = app.build.out.iter().any(|c| matches!(c, NetCommand::Build(BuildCmd::Transform { .. })));
    app.flush_build();
    if !sent {
        return Err("transform_refused".into());
    }
    Ok(Step::Finish(json!({"ok":true,"object":id,"submitted":true})))
}

impl Edit {
    pub(super) fn new(action: Action) -> Self {
        Self { action, selected: false, linked: false, before: None }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        match &self.action {
            Action::Upload { .. } => Err("invalid_operation".into()),
            Action::Inspect { object } => inspect(app, *object),
            Action::Apply { object, item, face, kind } => apply(app, &mut self.selected, *object, *item, *face, *kind),
            Action::Transform { object, position, rotation, scale } => {
                transform(app, &mut self.selected, *object, *position, *rotation, *scale)
            }
            Action::Rez { item, position } => {
                if let Some(before) = &self.before {
                    let mut created = app.world.objects.iter()
                        .filter(|(_, o)| Some(o.key.region) == app.world.main_region && o.parent_id == 0
                            && o.update_flags & build::FLAGS_CREATE_SELECTED != 0 && !before.contains(&o.full_id))
                        .map(|(_, o)| o.full_id);
                    let Some(id) = created.next() else { return Ok(Step::Wait) };
                    if created.next().is_some() {
                        return Err("multiple_new_roots_check_world".into());
                    }
                    return inspect(app, id);
                }
                let target = point(app, *position)?;
                let inv = &app.world.inventory;
                let key = actions::original(inv, *item).ok_or("unknown_item")?;
                let item = inv.items.get(&key).ok_or("unknown_item")?;
                if !build::contents_drop::copyable(item, app.world.agent_id) || !app.world.rlva_can_rez(None) {
                    return Err("copyable_object_and_rez_permission_required".into());
                }
                let drop = crate::app::inventory_drag::prepare(
                    &app.world, key, app.camera.position, (target, None), false, true, app.settings.build.rez_under_land_group,
                )?;
                self.before = Some(app.world.objects.iter().map(|(_, o)| o.full_id).collect());
                app.apply_inventory_drop(drop);
                Ok(Step::Wait)
            }
            Action::Link { objects } => {
                if objects.len() < 2 || objects.iter().collect::<HashSet<_>>().len() != objects.len() {
                    return Err("distinct_roots_required".into());
                }
                let ids = objects.iter().map(|&id| owned(app, id)).collect::<Result<Vec<_>, _>>()?;
                if self.linked {
                    return if ids.iter().all(|&idx| build::root_of(&app.world, idx) == ids[0]) {
                        Ok(Step::Finish(json!({"ok":true,"root":objects[0],"linked":objects})))
                    } else {
                        Ok(Step::Wait)
                    };
                }
                if ids.iter().any(|&i| i != build::root_of(&app.world, i) || !app.build.can_modify(&app.world, i)) {
                    return Err("modifiable_roots_required".into());
                }
                select(app, &mut self.selected, &ids, false)?;
                app.build.refresh_link_geometry(&app.world, &app.scene);
                if !app.build.can_link(&app.world) {
                    return Ok(Step::Wait);
                }
                app.build.link(&mut app.world);
                self.linked = app.build.out.iter().any(|c| matches!(c, NetCommand::Build(BuildCmd::Link { .. })));
                app.flush_build();
                if !self.linked {
                    return Err("link_refused".into());
                }
                Ok(Step::Wait)
            }
        }
    }
}
