//! Use the native clothing editor's swatches and Save As on a detached
//! draft. The resident's preview, picker and original asset remain untouched.
use super::{Action, App, Step, Work, wardrobe, worn};
use crate::{
    shape_editor::Draft,
    wearable_editor as editor,
    world::{
        World, appearance,
        inventory::{actions, wearable},
        marketplace,
    },
};
use aurora_assets::wearable::Wearable;
use aurora_net::{NetCommand, inventory::InvItem};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Texture {
    pub(super) slot: u32,
    pub(super) item: Uuid,
}

enum Stage {
    Start,
    Loading(Instant),
    Loaded(Result<Vec<u8>, String>),
    Saving(Uuid, Instant),
    Saved(Result<Box<InvItem>, String>),
    Wearing(Uuid, Instant),
}

pub(super) struct Change {
    action: Action,
    stage: Stage,
    original: Option<InvItem>,
    layers: Vec<Uuid>,
    report: Value,
}

fn clothing(w: &World, entry: Uuid, demo: bool) -> Result<&InvItem, &'static str> {
    if w.rlva.has("showinv") {
        return Err("restricted");
    }
    let inv = &w.inventory;
    let id = actions::original(inv, entry).ok_or("unknown_inventory_item")?;
    let it = inv.items.get(&id).ok_or("unknown_inventory_item")?;
    if it.asset_type != 5 || !editor::supported(it) {
        return Err("expected_clothing_layer");
    }
    if id.is_nil()
        || w.agent_id.is_nil()
        || it.owner != w.agent_id
        || it.group_owned
        || (!demo && it.asset_id.is_nil())
        || !actions::under(inv, id, inv.root)
        || [entry, id].into_iter().any(|key| {
            actions::library(inv, key)
                || actions::in_type(inv, key, 14)
                || marketplace::root(inv).is_some_and(|root| actions::under(inv, key, root))
        })
    {
        return Err("unavailable_outfit_item");
    }
    if !actions::appearance_xml_export_allowed(it, w.agent_id) {
        return Err("wearable_not_modifiable");
    }
    Ok(it)
}

fn current<'a>(app: &'a App, before: &InvItem) -> Result<&'a InvItem, &'static str> {
    let w = &app.world;
    let it = clothing(w, before.id, app.demo)?;
    if it.asset_id != before.asset_id || it.parent != before.parent || it.flags as u8 != before.flags as u8 || !editor::worn(w, it.id) {
        return Err("worn_layer_changed");
    }
    Ok(it)
}

fn write_access(app: &App, before: &InvItem) -> Result<(), &'static str> {
    if !app.mcp.outfit_access {
        return Err("enable_outfit_access_in_mcp_session");
    }
    let it = current(app, before)?;
    wardrobe::check_write(app, it.id)?;
    let w = &app.world;
    let inv = &w.inventory;
    if actions::agent_mask(it, w.agent_id) & actions::COPY == 0 {
        return Err("wearable_requires_copy_and_modify");
    }
    if !app.demo && (!w.inventory_writable() || !w.outfit.is_idle() || !actions::destination(inv, it.parent)) {
        return Err("outfit_not_ready");
    }
    let cof = appearance::cof(inv)
        .filter(|&id| appearance::complete(inv, id))
        .ok_or("outfit_not_ready")?;
    let locks = w.rlva_wear_locks();
    if !locks.can_remove(it.id)
        || !locks.wear(inv, it.id, 0).replace
        || !w.rlva_can_remove(it.id, Uuid::nil())
        || !w.rlva_can_add(it.id, 0, Uuid::nil())
    {
        return Err("wearable_restricted");
    }
    // ReplaceWearable rewrites the COF without adding recently arrived
    // attachments. Refuse while that could cause an unrelated detach or rez.
    if !app.demo {
        let linked: HashSet<_> = crate::world::outfit::cof_objects(inv, cof).into_iter().collect();
        let mut attached = w.outfit_attachment_items();
        let bridge = app.bridge_runtime.item();
        if !linked.contains(&bridge) {
            attached.remove(&bridge);
        }
        if linked != attached {
            return Err("outfit_attachments_not_ready");
        }
    }
    Ok(())
}

fn draft(item: InvItem, bytes: &[u8]) -> Result<Draft, &'static str> {
    let original = Wearable::parse(bytes).map_err(|_| "invalid_wearable_asset")?;
    if original.kind != item.flags as u8 || !editor::supported(&item) || item.asset_type != 5 {
        return Err("invalid_wearable_asset");
    }
    Ok(Draft {
        item,
        edited: original.clone(),
        original,
        pending: None,
    })
}

fn color(data: &Wearable) -> Option<[f32; 3]> {
    editor::color_params(data.kind).map(|channels| channels.map(|id| data.params.get(&id).copied().unwrap_or(1.).clamp(0., 1.)))
}

fn describe(app: &App, draft: &Draft) -> Step {
    let item = &draft.item;
    let kind = draft.edited.kind;
    let blocked = write_access(app, item).err();
    let slots: Vec<_> = editor::slots(kind)
        .iter()
        .map(|slot| {
            let id = draft.edited.textures.get(slot).copied().filter(|id| !id.is_nil());
            let asset = id.filter(|&id| actions::asset_uuid_shown(&app.world.inventory, id));
            json!({"slot":slot,"label":editor::slot_label(*slot),"asset":asset,"hidden":id.is_some() && asset.is_none()})
        })
        .collect();
    Step::Finish(json!({
        "ok":true, "item":item.id, "name":item.name, "wearable_type":kind, "wearable_name":wearable::type_name(kind),
        "editable":blocked.is_none(), "blocked_reason":blocked, "user_editing":wardrobe::editing(app, item.id),
        "unsaved_changes":draft.dirty(), "tint":color(&draft.edited), "slots":slots,
        "layer_index":worn::layer_ids(app,kind).iter().position(|id| *id == item.id)
    }))
}

fn save_as(w: &World, mut draft: Draft, name: &str, tint: Option<[f32; 3]>, textures: &[Texture]) -> Result<NetCommand, &'static str> {
    if name.len() > 255
        || !actions::clean_name(name).is_ok_and(|n| n == name)
        || !crate::text_validation::Policy::PrintableNoPipe.accepts(name)
    {
        return Err("invalid_wearable_name");
    }
    if !draft.can_copy(w) || !draft.can_modify(w) {
        return Err("wearable_requires_copy_and_modify");
    }
    if let Some(rgb) = tint {
        let channels = editor::color_params(draft.edited.kind).ok_or("wearable_has_no_tint")?;
        if !rgb.iter().all(|v| (0.0..=1.0).contains(v)) {
            return Err("invalid_wearable_tint");
        }
        if color(&draft.edited) != Some(rgb) {
            for (id, value) in channels.into_iter().zip(rgb) {
                draft.edited.params.insert(id, value);
            }
        }
    }
    let mut state = editor::State::default();
    state.draft = Some(draft);
    let mut slots = HashSet::new();
    for change in textures {
        if !slots.insert(change.slot) {
            return Err("duplicate_wearable_slot");
        }
        let inv = &w.inventory;
        let id = actions::original(inv, change.item).ok_or("invalid_inventory_texture")?;
        let texture = editor::dragged_texture(w, change.item).ok_or("invalid_inventory_texture")?;
        if texture.is_nil()
            || w.local_assets.contains_key(&texture)
            || [change.item, id]
                .into_iter()
                .any(|it| actions::in_type(inv, it, 14) || marketplace::root(inv).is_some_and(|root| actions::under(inv, it, root)))
            || !state.set_texture(w, change.slot, texture)
        {
            return Err("invalid_wearable_texture_or_slot");
        }
    }
    if !state.draft.as_ref().is_some_and(Draft::dirty) {
        return Err("wearable_unchanged");
    }
    state.save(w, Some(name.to_owned())).ok_or("wearable_copy_denied")
}

fn valid_copy(old: &InvItem, copy: &InvItem) -> bool {
    !copy.id.is_nil()
        && copy.id != old.id
        && !copy.asset_id.is_nil()
        && copy.asset_id != old.asset_id
        && copy.owner == old.owner
        && !copy.group_owned
        && copy.parent == old.parent
        && copy.asset_type == 5
        && copy.flags as u8 == old.flags as u8
}

impl Change {
    pub(super) fn new(action: Action) -> Self {
        Self {
            action,
            stage: Stage::Start,
            original: None,
            layers: Vec::new(),
            report: json!({}),
        }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        let starting = matches!(self.stage, Stage::Start);
        match self.advance(app) {
            Ok(step) => Ok(step),
            Err(reason @ ("user_editing" | "outfit_busy")) if starting => Err(reason.into()),
            Err(reason) => {
                self.report["ok"] = json!(false);
                self.report["error"] = json!(reason);
                Ok(Step::Finish(self.report.take()))
            }
        }
    }

    fn advance(&mut self, app: &mut App) -> Result<Step, &'static str> {
        let w = &app.world;
        match std::mem::replace(&mut self.stage, Stage::Start) {
            Stage::Start => {
                let (entry, edit) = match self.action {
                    Action::Wearable { item } => (item, false),
                    Action::EditWearable { item, .. } => (item, true),
                    _ => return Err("invalid_wearable_action"),
                };
                let item = clothing(w, entry, app.demo)?.clone();
                if !editor::worn(w, item.id) {
                    return Err("clothing_not_worn");
                }
                if edit {
                    write_access(app, &item)?;
                    self.layers = worn::layer_ids(app, item.flags as u8);
                } else if let Some(d) = app
                    .wearable_ui
                    .draft
                    .as_ref()
                    .filter(|d| d.item.id == item.id && d.item.asset_id == item.asset_id)
                {
                    return Ok(describe(app, d));
                }
                self.original = Some(item.clone());
                if app.demo {
                    self.stage = Stage::Loaded(
                        app.demo_documents
                            .get(&item.id)
                            .cloned()
                            .map(Ok)
                            .unwrap_or_else(|| wearable::create(item.flags as u8, &item.name, w.agent_id)),
                    );
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Loading(Instant::now());
                Ok(Step::send(NetCommand::PreviewInventoryItem(item)))
            }
            Stage::Loading(at) => {
                if at.elapsed() > Duration::from_secs(20) {
                    return Err("wearable_load_timeout");
                }
                self.stage = Stage::Loading(at);
                Ok(Step::Wait)
            }
            Stage::Loaded(result) => {
                let item = current(app, self.original.as_ref().ok_or("missing_wearable")?)?;
                let draft = draft(item.clone(), &result.map_err(|_| "wearable_load_failed")?)?;
                let Action::EditWearable {
                    name,
                    tint,
                    textures,
                    dry_run,
                    ..
                } = &self.action
                else {
                    return Ok(describe(app, &draft));
                };
                write_access(app, item)?;
                if self.layers != worn::layer_ids(app, item.flags as u8) {
                    return Err("layer_order_changed");
                }
                let command = save_as(w, draft, name, *tint, textures)?;
                let NetCommand::SaveWearable {
                    request,
                    data,
                    copy_name: Some(_),
                    ..
                } = &command
                else {
                    return Err("wearable_copy_denied");
                };
                let index = self.layers.iter().position(|id| *id == item.id).ok_or("worn_layer_changed")?;
                let slots: Vec<_> = textures.iter().map(|t| json!({"slot":t.slot,"item":t.item})).collect();
                self.report = json!({"backup_item":item.id,"backup_name":item.name,"name":name,"tint":tint,
                    "textures":slots,"wearable_type":item.flags as u8,"layer_index":index,
                    "saved_copy":false,"worn":false,"dry_run":dry_run});
                if *dry_run {
                    self.report["ok"] = json!(true);
                    return Ok(Step::Finish(self.report.take()));
                }
                if app.demo {
                    let mut copy = item.clone();
                    copy.id = Uuid::new_v4();
                    copy.asset_id = Uuid::new_v4();
                    copy.name.clone_from(name);
                    app.demo_documents.insert(copy.id, data.clone());
                    self.stage = Stage::Saved(Ok(Box::new(copy)));
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Saving(*request, Instant::now());
                Ok(Step::send(command))
            }
            Stage::Saving(request, at) => {
                if at.elapsed() > Duration::from_secs(50) {
                    return Err("wearable_save_unconfirmed_check_inventory");
                }
                self.stage = Stage::Saving(request, at);
                Ok(Step::Wait)
            }
            Stage::Saved(result) => {
                let copy = *result.map_err(|_| "wearable_save_failed_check_inventory")?;
                let old = self.original.as_ref().ok_or("missing_wearable")?;
                if !valid_copy(old, &copy) || copy.owner != w.agent_id {
                    return Err("wearable_copy_unconfirmed");
                }
                let id = copy.id;
                self.report["saved_copy"] = json!(true);
                self.report["item"] = json!(id);
                app.world.inventory.add_items(vec![copy]);
                // The user may have changed outfits, revoked access, opened
                // an editor or rearranged layers during the save. Keep the
                // copy in inventory without issuing another request then.
                write_access(app, old)?;
                wardrobe::check_write(app, id)?;
                let w = &app.world;
                let inv = &w.inventory;
                let kind = old.flags as u8;
                if self.layers != worn::layer_ids(app, kind) || self.layers.contains(&id) {
                    return Err("layer_order_changed");
                }
                if !w.rlva_can_add(id, 0, Uuid::nil()) || !w.rlva_wear_locks().wear(inv, id, 0).replace {
                    return Err("wearable_restricted");
                }
                let action = appearance::Action::ReplaceWearable { old: old.id, new: id };
                let (plan, _) = appearance::plan_limited(inv, action.clone(), &w.outfit_attachment_points(), w.attachment_limit())
                    .map_err(|_| "wearable_replacement_denied")?;
                let cof = appearance::cof(inv).ok_or("outfit_not_ready")?;
                let before = appearance::folder_links(inv, cof);
                if !w.rlva_outfit_allowed(&before, &plan.links, Uuid::nil()) {
                    return Err("wearable_restricted");
                }
                let mut expected: Vec<_> = before.iter().map(|l| if l.target == old.id { id } else { l.target }).collect();
                let mut planned: Vec<_> = plan.links.iter().map(|l| l.target).collect();
                expected.sort_unstable();
                planned.sort_unstable();
                if expected != planned {
                    return Err("outfit_would_change_other_items");
                }
                let index = self
                    .layers
                    .iter()
                    .position(|target| *target == old.id)
                    .ok_or("worn_layer_changed")?;
                self.layers[index] = id;
                let mut layers: Vec<_> = plan
                    .links
                    .iter()
                    .filter(|l| {
                        !l.folder
                            && inv
                                .items
                                .get(&l.target)
                                .is_some_and(|it| it.asset_type == 5 && it.flags as u8 == kind)
                    })
                    .collect();
                layers.sort_by_cached_key(|l| appearance::layer_rank(l, u32::from(kind)));
                if layers.iter().map(|l| l.target).ne(self.layers.iter().copied()) {
                    return Err("layer_order_changed");
                }
                app.apply_appearance_action(action);
                self.stage = Stage::Wearing(id, Instant::now());
                Ok(Step::Wait)
            }
            Stage::Wearing(id, at) => {
                let old = self.original.as_ref().ok_or("missing_wearable")?;
                if app.appearance_ui.pending.is_some() {
                    if at.elapsed() > Duration::from_secs(25) {
                        return Err("wearable_wear_timeout_check_outfit");
                    }
                    self.stage = Stage::Wearing(id, at);
                    return Ok(Step::Wait);
                }
                if self.layers != worn::layer_ids(app, old.flags as u8) || !editor::worn(w, id) || editor::worn(w, old.id) {
                    return Err("wearable_wear_unconfirmed");
                }
                self.report["worn"] = json!(true);
                if !w.inventory.items.get(&old.id).is_some_and(|item| item.asset_id == old.asset_id) {
                    return Err("previous_wearable_changed");
                }
                self.report["ok"] = json!(true);
                self.report["look_complete"] = json!(app.scene.own_look_complete(w));
                Ok(Step::Finish(self.report.take()))
            }
        }
    }
}

impl App {
    pub(in crate::app) fn mcp_wearable_loaded(&mut self, item: Uuid, asset: Uuid, result: &Result<Vec<u8>, String>) -> bool {
        if let Some(Work::Wearable(change)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(change.stage, Stage::Loading(_))
            && change.original.as_ref().is_some_and(|old| old.id == item && old.asset_id == asset)
        {
            change.stage = Stage::Loaded(result.clone());
            return true;
        }
        false
    }

    pub(in crate::app) fn mcp_wearable_saved(&mut self, request: Uuid, result: &Result<InvItem, String>) -> bool {
        if let Some(Work::Wearable(change)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(change.stage, Stage::Saving(id,_) if id == request)
        {
            change.stage = Stage::Saved(result.clone().map(Box::new));
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jacket(world: &World) -> Draft {
        let jacket = world.inventory.items[&Uuid::from_u128(715)].clone();
        let data = wearable::create(8, "Original", world.agent_id).unwrap();
        draft(jacket, &data).unwrap()
    }

    #[test]
    fn clothing_save_as_preserves_the_original_and_unchanged_slot() {
        let (mut world, _) = crate::shape_editor::tests::fixture();
        let old = jacket(&world);
        let texture = Uuid::new_v4();
        let asset = Uuid::new_v4();
        world.inventory.add_items(vec![InvItem {
            id: texture,
            asset_type: 0,
            asset_id: asset,
            owner: world.agent_id,
            parent: world.inventory.root,
            ..Default::default()
        }]);
        let before = old.original.textures.get(&14).copied();
        let rgb = [0.25, 0.5, 1.0];
        let change = Texture { slot: 13, item: texture };
        let NetCommand::SaveWearable { item, data, copy_name, .. } = save_as(&world, old, "Jacket copy", Some(rgb), &[change]).unwrap()
        else {
            panic!("expected a Save As command");
        };
        let edited = Wearable::parse(&data).unwrap();
        assert_eq!(copy_name.as_deref(), Some("Jacket copy"));
        assert_eq!(color(&edited), Some(rgb));
        assert_eq!(edited.textures.get(&13), Some(&asset));
        assert_eq!(edited.textures.get(&14).copied(), before);
        assert!(editor::worn(&world, item.id));
        assert!(!valid_copy(&item, &item));
        let mut copy = (*item).clone();
        copy.id = Uuid::new_v4();
        assert!(!valid_copy(&item, &copy));
        copy.asset_id = Uuid::new_v4();
        assert!(valid_copy(&item, &copy));
        copy.flags = 0;
        assert!(!valid_copy(&item, &copy));
    }

    #[test]
    fn invalid_slots_tint_permissions_and_nonclothing_cannot_start_a_save() {
        let (mut world, _) = crate::shape_editor::tests::fixture();
        let id = Uuid::from_u128(715);
        let rgb = Some([0., 0., 0.]);
        assert!(clothing(&world, Uuid::from_u128(710), true).is_err());
        assert!(clothing(&world, Uuid::from_u128(723), true).is_err());
        let invalid = Texture { slot: 99, item: id };
        assert!(save_as(&world, jacket(&world), "Copy", rgb, &[invalid]).is_err());
        assert!(save_as(&world, jacket(&world), "Copy", None, &[]).is_err());
        assert!(save_as(&world, jacket(&world), "Copy", Some([1.1, 0., 0.]), &[]).is_err());
        assert!(save_as(&world, jacket(&world), "Bad|name", rgb, &[]).is_err());
        for mask in [actions::COPY, actions::MODIFY] {
            world.inventory.items.get_mut(&id).unwrap().owner_mask = mask;
            assert!(save_as(&world, jacket(&world), "Copy", rgb, &[]).is_err());
        }
    }
}
