//! A shape change is always Save As. The item already in inventory is
//! the backup. Only a confirmed new item may replace its Current Outfit link.
use super::{Action, App, Step, Work, wardrobe};
use crate::{
    shape_editor::{Draft, State, catalog, worn_shape},
    world::{World, appearance, inventory::actions},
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
pub(super) struct Slider {
    pub(super) id: u32,
    pub(super) value: f32,
}

enum Stage {
    Start,
    Loading(Instant),
    Loaded(Result<Vec<u8>, String>),
    Saving(Uuid, Instant),
    Saved(Result<Box<InvItem>, String>),
    Wearing(Option<Uuid>, Instant),
}

pub(super) struct Change {
    action: Action,
    stage: Stage,
    original: Option<InvItem>,
    target: Option<InvItem>,
    report: Value,
}

fn shape(world: &World, id: Uuid, demo: bool) -> Result<&InvItem, &'static str> {
    let inv = &world.inventory;
    inv.items
        .get(&id)
        .filter(|it| {
            !id.is_nil()
                && !world.agent_id.is_nil()
                && it.owner == world.agent_id
                && !it.group_owned
                && it.asset_type == 13
                && it.flags & 0xff == 0
                // Demo's generated wearables have no backing grid asset.
                && (demo || !it.asset_id.is_nil())
                && !actions::library(inv, id)
                && !actions::in_type(inv, id, 14)
                && !crate::world::marketplace::root(inv).is_some_and(|root| actions::under(inv, id, root))
                && actions::under(inv, id, inv.root)
        })
        .ok_or("owned_shape_unavailable")
}

fn current(app: &App) -> Result<&InvItem, &'static str> {
    let w = &app.world;
    if w.rlva.has("showinv") {
        return Err("shape_inventory_restricted");
    }
    let item = worn_shape(w).ok_or("no_worn_shape")?;
    shape(w, item, app.demo)
}

fn unchanged(world: &World, before: &InvItem, demo: bool) -> bool {
    shape(world, before.id, demo).is_ok_and(|it| it.asset_id == before.asset_id && it.parent == before.parent)
}

fn write_access(app: &App, item: &InvItem) -> Result<(), &'static str> {
    if !app.mcp.shape_access {
        return Err("shape_access_disabled");
    }
    wardrobe::check_write(app, item.id)?;
    let w = &app.world;
    if !app.demo && !w.inventory_writable() {
        return Err("inventory_not_ready");
    }
    if !appearance::cof(&w.inventory).is_some_and(|cof| appearance::complete(&w.inventory, cof)) {
        return Err("current_outfit_not_ready");
    }
    if w.rlva.has("showinv") || !w.rlva_can_remove(item.id, Uuid::nil()) {
        return Err("shape_change_restricted");
    }
    if worn_shape(w) != Some(item.id) || !unchanged(w, item, app.demo) {
        return Err("worn_shape_changed");
    }
    Ok(())
}

fn can_wear(world: &World, item: Uuid) -> bool {
    world.rlva_can_add(item, 0, Uuid::nil()) && world.rlva_wear_locks().wear(&world.inventory, item, 0).replace
}

fn copy_access(app: &App, item: &InvItem) -> Result<(), &'static str> {
    write_access(app, item)?;
    let w = &app.world;
    let current = shape(w, item.id, app.demo)?;
    if !actions::appearance_xml_export_allowed(current, w.agent_id) || actions::agent_mask(current, w.agent_id) & actions::COPY == 0 {
        return Err("shape_requires_copy_and_modify");
    }
    if !can_wear(w, item.id) || (!app.demo && !actions::destination(&w.inventory, item.parent)) {
        return Err("shape_backup_not_restorable");
    }
    Ok(())
}

fn draft(item: InvItem, bytes: &[u8]) -> Result<Draft, &'static str> {
    let original = Wearable::parse(bytes).map_err(|_| "invalid_shape_asset")?;
    if original.kind != 0 {
        return Err("invalid_shape_asset");
    }
    // Draft::value supplies defaults for missing sliders. Keep the actual
    // asset intact, including unexposed parameters and texture metadata.
    Ok(Draft {
        item,
        edited: original.clone(),
        original,
        pending: None,
    })
}

fn sex(draft: &Draft) -> u8 {
    if draft.edited.params.get(&80).copied().unwrap_or_default() > 0.5 {
        2
    } else {
        1
    }
}

fn percent(draft: &Draft, p: &catalog::Param) -> f32 {
    (draft.value(p) - p.min) / (p.max - p.min) * 100.0
}

fn sliders(draft: &Draft, editable: bool) -> Vec<Value> {
    let groups = ["body", "head", "eyes", "ears", "nose", "mouth", "chin", "torso", "legs"];
    let mut params: Vec<_> = catalog::PARAMS.iter().collect();
    params.sort_by(|a, b| a.group.cmp(&b.group).then(a.order.total_cmp(&b.order)).then(a.id.cmp(&b.id)));
    params
        .into_iter()
        .map(|p| {
            let (name, low, high) = p.labels();
            let active = p.sex & sex(draft) != 0;
            json!({"id":p.id,"name":name,"group":groups[p.group],"value":percent(draft,p),
               "low":low,"high":high,"active":active,"editable":editable && active})
        })
        .collect()
}

fn inspect_shape(app: &App, item: &InvItem, draft: &Draft) -> Step {
    let editable = copy_access(app, item).is_ok();
    let asset = actions::asset_uuid_shown(&app.world.inventory, item.asset_id)
        .then_some(item.asset_id)
        .filter(|id| !id.is_nil());
    Step::Finish(json!({"ok":true, "item":item.id,"name":item.name,"asset":asset,
        "sex":if sex(draft)==2 {"male"} else {"female"}, "editable":editable,
        "user_editing":wardrobe::editing(app,item.id),"unsaved_changes":draft.dirty(),
        "copy":draft.can_copy(&app.world),"sliders":sliders(draft,editable)}))
}

fn adjust(draft: &mut Draft, changes: &[Slider]) -> Result<Vec<Value>, &'static str> {
    if changes.is_empty() || changes.len() > catalog::PARAMS.len() {
        return Err("invalid_shape_change_count");
    }
    let mut seen = HashSet::new();
    let mut plan = Vec::new();
    for change in changes {
        if !(0.0..=100.0).contains(&change.value) || !seen.insert(change.id) {
            return Err("invalid_or_duplicate_shape_slider");
        }
        let p = catalog::PARAMS
            .iter()
            .find(|p| p.id as u32 == change.id)
            .ok_or("unknown_shape_slider")?;
        if p.sex & sex(draft) == 0 {
            return Err("inactive_shape_slider");
        }
        let before = percent(draft, p);
        if (before - change.value).abs() > 0.00001 {
            plan.push((p, before, change.value));
        }
    }
    if plan.is_empty() {
        return Err("shape_unchanged");
    }
    Ok(plan
        .into_iter()
        .map(|(p, before, after)| {
            draft.set(p, p.min + (p.max - p.min) * after / 100.0);
            json!({"id":p.id,"name":p.labels().0,"before":before,"value":percent(draft,p)})
        })
        .collect())
}

fn save_as(world: &World, draft: Draft, name: &str) -> Result<NetCommand, &'static str> {
    if name.len() > 255
        || !actions::clean_name(name).is_ok_and(|clean| clean == name)
        || !crate::text_validation::Policy::PrintableNoPipe.accepts(name)
    {
        return Err("invalid_shape_name");
    }
    if !draft.can_modify(world) || !draft.can_copy(world) || !draft.dirty() {
        return Err("shape_copy_denied");
    }
    // Never open the user's editor or call State::loaded, which would
    // replace their live preview. Reuse its guarded save and encoder only.
    let mut state = State::default();
    state.draft = Some(draft);
    state.save(world, Some(name.to_owned())).ok_or("shape_copy_denied")
}

fn verified_copy(old: &InvItem, new: &InvItem) -> bool {
    !new.id.is_nil()
        && new.id != old.id
        && new.owner == old.owner
        && !new.group_owned
        && new.parent == old.parent
        && new.asset_type == 13
        && new.flags & 0xff == 0
        && !new.asset_id.is_nil()
        && new.asset_id != old.asset_id
}

impl Change {
    pub(super) fn new(action: Action) -> Self {
        Self {
            action,
            stage: Stage::Start,
            original: None,
            target: None,
            report: json!({}),
        }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        // Only a request that has never dispatched can be retried. After a
        // Save As, a competing editor leaves the new item in inventory.
        let starting = matches!(self.stage, Stage::Start);
        match self.advance(app) {
            Ok(step) => Ok(step),
            Err(reason @ ("user_editing" | "outfit_busy")) if starting => Err(reason.into()),
            Err(reason) => {
                // Preserve both IDs on partial failures, including a save
                // that succeeded while a manual outfit edit took priority.
                self.report["ok"] = json!(false);
                self.report["error"] = json!(reason);
                Ok(Step::Finish(self.report.take()))
            }
        }
    }

    fn advance(&mut self, app: &mut App) -> Result<Step, &'static str> {
        match std::mem::replace(&mut self.stage, Stage::Start) {
            Stage::Start => {
                let item = current(app)?.clone();
                match &self.action {
                    Action::Shape => {}
                    Action::AdjustShape {
                        item: expected, dry_run, ..
                    }
                    | Action::RestoreShape {
                        item: expected, dry_run, ..
                    } => {
                        if *expected != item.id {
                            return Err("worn_shape_changed");
                        }
                        write_access(app, &item)?;
                        self.report = json!({"previous_item":item.id, "backup_item":item.id, "backup_name":item.name,
                            "dry_run":dry_run, "worn":false, "saved_copy":false});
                    }
                    _ => return Err("invalid_shape_action"),
                }
                self.original = Some(item.clone());
                if let Action::RestoreShape { backup_item, dry_run, .. } = &self.action {
                    if *backup_item == item.id {
                        return Err("shape_already_worn");
                    }
                    let backup = shape(&app.world, *backup_item, app.demo)?.clone();
                    self.report["backup_item"] = json!(backup.id);
                    self.report["backup_name"] = json!(backup.name);
                    return self.wear(app, backup, *dry_run);
                }
                if !actions::appearance_xml_export_allowed(&item, app.world.agent_id) {
                    return Err("shape_not_modifiable");
                }
                if matches!(self.action, Action::AdjustShape { .. }) {
                    copy_access(app, &item)?;
                } else if let Some(preview) = app
                    .shape_ui
                    .draft
                    .as_ref()
                    .filter(|d| d.item.id == item.id && d.item.asset_id == item.asset_id)
                {
                    // Read the visible sliders directly. Do not load, save or reset the user's draft.
                    return Ok(inspect_shape(app, &item, preview));
                }
                if app.demo {
                    self.stage = Stage::Loaded(demo_data(app, &item));
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Loading(Instant::now());
                Ok(Step::send(NetCommand::PreviewInventoryItem(item)))
            }
            Stage::Loading(start) => {
                if start.elapsed() > Duration::from_secs(20) {
                    return Err("shape_load_timeout");
                }
                self.stage = Stage::Loading(start);
                Ok(Step::Wait)
            }
            Stage::Loaded(bytes) => {
                let item = current(app)?;
                let old = self.original.as_ref().ok_or("missing_shape")?;
                if item.id != old.id || !unchanged(&app.world, old, app.demo) {
                    return Err("worn_shape_changed");
                }
                if !actions::appearance_xml_export_allowed(item, app.world.agent_id) {
                    return Err("shape_not_modifiable");
                }
                let mut draft = draft(item.clone(), &bytes.map_err(|_| "shape_load_failed")?)?;
                let Action::AdjustShape {
                    changes, name, dry_run, ..
                } = &self.action
                else {
                    return Ok(inspect_shape(app, item, &draft));
                };
                copy_access(app, old)?;
                self.report["changes"] = json!(adjust(&mut draft, changes)?);
                self.report["name"] = json!(name);
                let command = save_as(&app.world, draft, name)?;
                let NetCommand::SaveWearable {
                    request,
                    copy_name: Some(_),
                    data,
                    ..
                } = &command
                else {
                    return Err("shape_copy_denied");
                };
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
            Stage::Saving(request, start) => {
                if start.elapsed() > Duration::from_secs(50) {
                    return Err("shape_save_unconfirmed_check_inventory");
                }
                self.stage = Stage::Saving(request, start);
                Ok(Step::Wait)
            }
            Stage::Saved(result) => {
                let copy = *result.map_err(|_| "shape_save_failed_check_inventory")?;
                let original = self.original.as_ref().ok_or("missing_shape")?;
                if !verified_copy(original, &copy) || app.world.agent_id != copy.owner {
                    return Err("shape_copy_unconfirmed");
                }
                self.report["saved_copy"] = json!(true);
                self.report["item"] = json!(copy.id);
                app.world.inventory.add_items(vec![copy.clone()]);
                copy_access(app, original)?;
                self.wear(app, copy, false)
            }
            Stage::Wearing(request, start) => {
                let target = self.target.as_ref().ok_or("missing_shape")?;
                let original = self.original.as_ref().ok_or("missing_shape")?;
                if request.is_some() && app.appearance_ui.pending.map(|(id, _)| id) == request {
                    if start.elapsed() > Duration::from_secs(25) {
                        return Err("shape_wear_timeout_check_outfit");
                    }
                    self.stage = Stage::Wearing(request, start);
                    return Ok(Step::Wait);
                }
                if worn_shape(&app.world) != Some(target.id) || !unchanged(&app.world, target, app.demo) {
                    return Err("shape_wear_unconfirmed");
                }
                self.report["worn"] = json!(true);
                if !unchanged(&app.world, original, app.demo) {
                    return Err("previous_shape_changed");
                }
                if app.demo {
                    demo_bake(app, target);
                }
                self.report["ok"] = json!(true);
                Ok(Step::Finish(self.report.take()))
            }
        }
    }

    fn wear(&mut self, app: &mut App, target: InvItem, dry_run: bool) -> Result<Step, &'static str> {
        let original = self.original.as_ref().ok_or("missing_shape")?;
        write_access(app, original)?;
        wardrobe::check_write(app, target.id)?;
        if !can_wear(&app.world, target.id) {
            return Err("shape_wear_restricted");
        }
        let action = || appearance::Action::ReplaceWearable {
            old: original.id,
            new: target.id,
        };
        let w = &app.world;
        // The same preflight applies to a restore dry run. The regular
        // viewer path checks locks again when it submits the actual change.
        appearance::plan_limited(&w.inventory, action(), &w.outfit_attachment_points(), w.attachment_limit())
            .map_err(|_| "shape_wear_unavailable")?;
        self.report["item"] = json!(target.id);
        self.report["name"] = json!(target.name);
        if dry_run {
            self.report["ok"] = json!(true);
            return Ok(Step::Finish(self.report.take()));
        }
        app.apply_appearance_action(action());
        self.target = Some(target);
        self.stage = Stage::Wearing(app.appearance_ui.pending.map(|(id, _)| id), Instant::now());
        Ok(Step::Wait)
    }
}

impl App {
    pub(in crate::app) fn mcp_shape_loaded(&mut self, item: Uuid, asset: Uuid, result: &Result<Vec<u8>, String>) -> bool {
        if let Some(Work::Shape(change)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(change.stage, Stage::Loading(_))
            && change.original.as_ref().is_some_and(|old| old.id == item && old.asset_id == asset)
        {
            change.stage = Stage::Loaded(result.clone());
            return true;
        }
        false
    }

    pub(in crate::app) fn mcp_shape_saved(&mut self, request: Uuid, result: &Result<InvItem, String>) -> bool {
        if let Some(Work::Shape(change)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(change.stage, Stage::Saving(id,_) if id == request)
        {
            change.stage = Stage::Saved(result.clone().map(Box::new));
            return true;
        }
        false
    }
}

fn demo_data(app: &App, item: &InvItem) -> Result<Vec<u8>, String> {
    app.demo_documents
        .get(&item.id)
        .cloned()
        .map(Ok)
        .unwrap_or_else(|| crate::world::inventory::wearable::create(0, &item.name, app.world.agent_id))
}

fn demo_bake(app: &mut App, item: &InvItem) {
    let Ok(data) = demo_data(app, item) else { return };
    let Ok(shape) = Wearable::parse(&data) else { return };
    let w = &mut app.world;
    let mut appearance = w.server_appearance().cloned().unwrap_or(aurora_net::AvatarAppearance {
        avatar_id: w.agent_id,
        texture_entry: None,
        visual_params: Vec::new(),
        cof_version: 0,
        appearance_version: 1,
        hover_height: 0.0,
        attachments: Vec::new(),
    });
    appearance.visual_params = w.avatar_lib.shape_params.edit_values(w.server_visual_params(), &shape.params);
    appearance.cof_version += 1;
    w.apply(aurora_net::NetEvent::Appearance(appearance));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slider(id: u32, value: f32) -> Slider {
        Slider { id, value }
    }

    #[test]
    fn native_percentages_and_inactive_or_invalid_edits() {
        let bytes = crate::world::inventory::wearable::create(0, "Shape", Uuid::new_v4()).unwrap();
        let mut draft = draft(InvItem::default(), &bytes).unwrap();
        draft.edited.params.insert(33, 0.0);
        draft.edited.params.insert(80, 0.0);
        let fields = sliders(&draft, true);
        let find = |id: i32| fields.iter().find(|field| field["id"] == id).unwrap();
        assert_eq!(fields.len(), catalog::PARAMS.len());
        assert!(find(33)["name"].as_str().is_some_and(|name| !name.is_empty()));
        assert!((find(33)["value"].as_f64().unwrap() - 53.48837).abs() < 0.001);
        assert_eq!(find(105)["editable"], true);
        assert_eq!(find(678)["active"], false);
        let before = draft.edited.params.clone();
        for reject in [
            slider(33, 2.),
            slider(36, 101.),
            slider(36, -0.1),
            slider(36, f32::NAN),
            slider(678, 50.),
            slider(99999, 50.),
        ] {
            assert!(adjust(&mut draft, &[slider(33, 75.), reject]).is_err());
            assert_eq!(draft.edited.params, before);
        }
        assert!(serde_json::from_str::<Slider>(r#"{"id":33,"value":50,"raw":1}"#).is_err());
        adjust(&mut draft, &[slider(33, 75.)]).unwrap();
        assert!((draft.edited.params[&33] - 0.925).abs() < 0.0001);
    }

    #[test]
    fn native_save_as_and_restore_only_swap_the_shape_link() {
        let (mut world, mut state) = crate::shape_editor::tests::fixture();
        let mut draft = state.draft.take().unwrap();
        let original = draft.item.clone();
        let cof = appearance::cof(&world.inventory).unwrap();
        let other_links = |world: &World| {
            let mut ids: Vec<_> = appearance::folder_links(&world.inventory, cof)
                .into_iter()
                .map(|link| link.target)
                .filter(|id| Some(*id) != worn_shape(world))
                .collect();
            ids.sort();
            ids
        };
        let others = other_links(&world);
        draft.edited.params.insert(33, 2.);
        let NetCommand::SaveWearable { item, data, copy_name, .. } = save_as(&world, draft, "New shape").unwrap() else {
            panic!("Save As required")
        };
        assert_eq!(copy_name.as_deref(), Some("New shape"));
        assert_eq!(item.id, original.id);
        assert_eq!(Wearable::parse(&data).unwrap().params[&33], 2.);
        assert!(!verified_copy(&original, &item));
        let mut new = *item;
        new.id = Uuid::new_v4();
        assert!(!verified_copy(&original, &new));
        new.asset_id = Uuid::new_v4();
        assert!(verified_copy(&original, &new));
        let copy = new.id;
        world.inventory.add_items(vec![new]);
        for (old, new) in [(original.id, copy), (copy, original.id)] {
            let action = appearance::Action::ReplaceWearable { old, new };
            let (change, _) = appearance::plan(&world.inventory, action, &Default::default()).unwrap();
            appearance::demo_mutate(&mut world.inventory, world.agent_id, &change).unwrap();
            assert_eq!(worn_shape(&world), Some(new));
            assert!(unchanged(&world, &original, true));
            assert_eq!(other_links(&world), others);
            let stale = appearance::Action::ReplaceWearable { old, new };
            assert!(appearance::plan(&world.inventory, stale, &Default::default()).is_err());
        }
    }

    #[test]
    fn no_copy_no_modify_stale_or_non_owned_targets_cannot_replace_the_original() {
        let (mut world, mut state) = crate::shape_editor::tests::fixture();
        let id = state.draft.take().unwrap().item.id;
        let original = world.inventory.items[&id].clone();
        let bytes = crate::world::inventory::wearable::create(0, "Shape", world.agent_id).unwrap();
        for mask in [actions::COPY, actions::MODIFY, actions::COPY | actions::MODIFY] {
            let mut item = original.clone();
            item.owner_mask = mask;
            world.inventory.add_items(vec![item.clone()]);
            let mut draft = draft(item, &bytes).unwrap();
            draft.edited.params.insert(33, 2.);
            assert_eq!(save_as(&world, draft, "Copy").is_ok(), mask == (actions::COPY | actions::MODIFY));
        }
        let mut foreign = original.clone();
        foreign.owner = Uuid::new_v4();
        world.inventory.add_items(vec![foreign]);
        assert!(shape(&world, id, true).is_err());
        let mut group = original.clone();
        group.group_owned = true;
        world.inventory.add_items(vec![group]);
        assert!(shape(&world, id, true).is_err());
        let mut stale = original.clone();
        stale.asset_id = Uuid::new_v4();
        world.inventory.add_items(vec![stale]);
        assert!(!unchanged(&world, &original, true));
        let mut trash = original;
        trash.parent = actions::system(&world.inventory, 14).unwrap();
        world.inventory.add_items(vec![trash]);
        assert!(shape(&world, id, true).is_err());
    }
}
