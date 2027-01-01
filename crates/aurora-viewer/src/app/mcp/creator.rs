//! Inventory and prim commands use the same permission checks and asset codecs as the UI.
use super::{Action, App, Step, Work, error, objects, operations};
use crate::{
    build::{self, BuildTool, contents, contents_drop},
    world::inventory::actions,
};
use aurora_llsd::llsd_map;
use aurora_net::{
    NetCommand,
    build::{BuildCmd, ObjectProps, TaskItem, derez, perm},
    inventory::notecard::Notecard,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) fn permissions(mask: u32) -> Value {
    json!({"copy":mask&perm::COPY!=0,"modify":mask&perm::MODIFY!=0,"transfer":mask&perm::TRANSFER!=0})
}

fn next_mask(old: u32, base: u32, held: u32, copy: bool, modify: bool, transfer: bool) -> Result<u32, String> {
    if !copy && !transfer {
        return Err("copy_or_transfer_required".into());
    }
    let bits = u32::from(copy) * perm::COPY + u32::from(modify) * perm::MODIFY + u32::from(transfer) * perm::TRANSFER;
    if held & perm::TRANSFER == 0 || bits & !(base & held) != 0 {
        return Err("next_owner_denied".into());
    }
    Ok((old & !perm::UNRESTRICTED) | bits | perm::MOVE)
}

fn checked_name(name: &str) -> Result<(), String> {
    if !operations::valid_name(name) || actions::clean_name(name).as_deref() != Ok(name) {
        return Err("invalid_name".into());
    }
    Ok(())
}

pub(super) struct Change {
    action: Action,
    state: State,
}
#[derive(Default)]
struct State {
    query: Option<(Uuid, Instant)>,
    props: Option<ObjectProps>,
    listing: Option<(u64, Instant)>,
    sent: Option<Instant>,
    old_ids: HashSet<Uuid>,
    new_note: Option<Uuid>,
    loading: Option<(Uuid, Uuid, Uuid)>,
    note: Option<Result<Notecard, String>>,
    saving: Option<(Uuid, Uuid, Uuid)>,
    inventory: Option<(Uuid, Uuid, u32)>,
    answer: Option<Value>,
    copy: Option<(String, Uuid)>,
}

impl Change {
    pub(super) fn new(action: Action) -> Self {
        Self {
            action,
            state: State::default(),
        }
    }
    pub(super) fn properties(&mut self, props: &[ObjectProps]) {
        if let Some((id, _)) = self.state.query
            && let Some(p) = props.iter().find(|p| p.full && p.object_id == id)
        {
            self.state.props = Some(p.clone());
        }
    }
    pub(super) fn inventory_reply(&mut self, request: Uuid, ok: bool) -> bool {
        let Some((expected, item, mask)) = self.state.inventory else {
            return false;
        };
        if expected != request {
            return false;
        }
        self.state.answer = Some(if ok {
            json!({"ok":true,"item":item,"next_owner":permissions(mask)})
        } else {
            error("inventory_permissions_unconfirmed")
        });
        true
    }
    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        use Action::*;
        let state = &mut self.state;
        if let Some(value) = state.answer.take() {
            return Ok(Step::Finish(value));
        }
        if app.world.rlva.has("showinv") {
            return Err("inventory_query_refused".into());
        }
        let (object, task) = match &self.action {
            GetNextOwner { object: None, item } | SetNextOwner { object: None, item, .. } => {
                return state.agent_item(app, &self.action, item.ok_or("missing_inventory_item")?);
            }
            GetNextOwner { object: Some(id), item }
            | SetNextOwner {
                object: Some(id), item, ..
            } => (*id, item.is_some()),
            PutContent { object, .. } | ReadNotecard { object, .. } | WriteNotecard { object, .. } => (*object, true),
            RenameObject { object, .. } | TakeCopy { object, .. } => (*object, false),
            _ => return Err("invalid_creator_operation".into()),
        };
        let idx = if matches!(self.action, ReadNotecard { .. } | GetNextOwner { .. }) {
            objects::readable(app, object)?
        } else {
            objects::editable(app, object)?
        };
        if task {
            state.task(app, &self.action, object, idx)
        } else {
            state.prim(app, &self.action, object, idx)
        }
    }
}

impl State {
    fn agent_item(&mut self, app: &App, action: &Action, id: Uuid) -> Result<Step, String> {
        if self.inventory.is_some() {
            return Ok(Step::Wait);
        }
        let inv = &app.world.inventory;
        let it = inv.items.get(&id).ok_or("missing_inventory_item")?;
        let Action::SetNextOwner {
            copy, modify, transfer, ..
        } = action
        else {
            return Ok(Step::Finish(
                json!({"ok":true,"item":id,"next_owner":permissions(it.next_owner_mask)}),
            ));
        };
        if super::wardrobe::editing(app, actions::original(inv, id).unwrap_or(id)) {
            return Err("user_editing".into());
        }
        if it.owner != app.world.agent_id
            || !actions::mutable(inv, id)
            || !actions::next_owner_editable(it)
            || matches!(it.asset_type, 2 | 24 | 25)
            || it.asset_type == 56 && !copy
            || app.settings.inventory.protected.contains(&id)
            || !operations::destination(app, it.parent)
        {
            return Err("next_owner_denied".into());
        }
        let mask = next_mask(it.next_owner_mask, it.base_mask, it.owner_mask, *copy, *modify, *transfer)?;
        let body = llsd_map! {"permissions"=>llsd_map!{"next_owner_mask"=>mask as i32,"group_mask"=>it.group_mask as i32,"everyone_mask"=>it.everyone_mask as i32}};
        let change = actions::patch(inv, id, body)?;
        let request = Uuid::new_v4();
        self.inventory = Some((request, id, mask));
        Ok(Step::send(NetCommand::EditInventory { request, change }))
    }

    fn prim(&mut self, app: &mut App, action: &Action, id: Uuid, idx: usize) -> Result<Step, String> {
        let w = &app.world;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        let (handle, local_id) = (o.key.region, o.key.local_id);
        if let Some((name, folder)) = &self.copy {
            let mut candidates = w
                .inventory
                .items
                .values()
                .filter(|it| it.asset_type == 6 && it.parent == *folder && it.name == *name && !self.old_ids.contains(&it.id));
            if let Some(it) = candidates.next() {
                if candidates.next().is_some() {
                    return Err("copy_ambiguous_check_inventory".into());
                }
                return Ok(Step::Finish(
                    json!({"ok":true,"object":id,"folder":folder,"candidate_item":it.id,"name":it.name,"submitted":true}),
                ));
            }
            if self.sent.is_some_and(|t| t.elapsed() > Duration::from_secs(12)) {
                return Err("copy_unconfirmed_check_inventory".into());
            }
            return Ok(Step::Wait);
        }
        if self.sent.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
            return Ok(Step::Wait);
        }
        if self.query.is_none() {
            self.query = Some((id, Instant::now()));
            app.mcp.queries.extend(app.build.prim_properties_query(w, o.key));
            return Ok(Step::Wait);
        }
        let Some(p) = self.props.take() else {
            if self.query.is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(8)) {
                return Err("properties_unconfirmed".into());
            }
            return Ok(Step::Wait);
        };
        self.query = None;
        let cmd = match action {
            Action::RenameObject { name, .. } => {
                checked_name(name)?;
                if p.name == *name {
                    return Ok(Step::Finish(json!({"ok":true,"object":id,"name":name})));
                }
                if self.sent.is_some() {
                    return Err("rename_unconfirmed_check_object".into());
                }
                BuildCmd::SetName {
                    handle,
                    local_ids: vec![local_id],
                    name: name.clone(),
                }
            }
            Action::GetNextOwner { .. } => {
                return Ok(Step::Finish(
                    json!({"ok":true,"object":id,"next_owner":permissions(p.next_owner_mask)}),
                ));
            }
            Action::SetNextOwner {
                copy, modify, transfer, ..
            } => {
                if p.owner_id != w.agent_id {
                    return Err("next_owner_denied".into());
                }
                let new = next_mask(p.next_owner_mask, p.base_mask, p.owner_mask, *copy, *modify, *transfer)?;
                if permissions(new) == permissions(p.next_owner_mask) {
                    return Ok(Step::Finish(json!({"ok":true,"object":id,"next_owner":permissions(new)})));
                }
                if self.sent.is_some() {
                    return Err("permissions_unconfirmed_check_object".into());
                }
                BuildCmd::SetNewObjectNextOwner {
                    handle,
                    local_id,
                    modify: *modify,
                    copy: *copy,
                    transfer: *transfer,
                }
            }
            Action::TakeCopy { folder, .. } => {
                if build::root_of(w, idx) != idx
                    || !build::copyable_object(w, idx)
                    || !w.rlva_can_take_copy(idx)
                    || p.owner_mask & perm::COPY == 0
                    || (p.owner_id != w.agent_id && p.owner_mask & perm::TRANSFER == 0)
                {
                    return Err("copy_requires_copyable_world_root".into());
                }
                let folder = folder
                    .or_else(|| actions::system(&w.inventory, 6))
                    .filter(|&f| operations::destination(app, f))
                    .ok_or("invalid_destination")?;
                self.old_ids = w
                    .inventory
                    .items
                    .values()
                    .filter(|i| i.asset_type == 6 && i.parent == folder && i.name == p.name)
                    .map(|i| i.id)
                    .collect();
                self.copy = Some((p.name, folder));
                BuildCmd::DeRez {
                    handle,
                    local_ids: vec![local_id],
                    destination: derez::ACQUIRE_TO_AGENT_INVENTORY,
                    destination_id: folder,
                    group_id: w.groups.active,
                }
            }
            _ => return Err("invalid_prim_operation".into()),
        };
        self.sent = Some(Instant::now());
        Ok(Step::send(NetCommand::Build(cmd)))
    }

    fn task(&mut self, app: &mut App, action: &Action, id: Uuid, idx: usize) -> Result<Step, String> {
        let w = &app.world;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        let (handle, local_id) = (o.key.region, o.key.local_id);
        if self.sent.is_some_and(|t| t.elapsed() < Duration::from_millis(700)) {
            return Ok(Step::Wait);
        }
        let current = app.build.contents.objects.get(&id);
        let Some((generation, at)) = self.listing else {
            self.listing = Some((current.map_or(0, |v| v.generation), Instant::now()));
            return Ok(Step::send(NetCommand::Build(BuildCmd::RequestTaskInventory {
                handle,
                local_id,
                object_id: id,
            })));
        };
        let Some(inv) = current.filter(|v| !v.loading && v.generation != generation) else {
            if at.elapsed() > Duration::from_secs(10) {
                return Err("contents_unavailable".into());
            }
            return Ok(Step::Wait);
        };
        let task = |item: Uuid| {
            inv.items
                .iter()
                .find(|it| it.item_id == item && !it.is_folder)
                .ok_or("task_item_not_found")
        };
        let cmd = match action {
            Action::PutContent { item, .. } => {
                let source = w
                    .inventory
                    .items
                    .get(item)
                    .filter(|it| matches!(it.asset_type, 0 | 1 | 6 | 7 | 20))
                    .ok_or("expected_texture_sound_object_notecard_or_animation")?;
                if self.sent.is_some() {
                    let mut added = inv.items.iter().filter(|it| {
                        !self.old_ids.contains(&it.item_id) && it.name == source.name && i32::from(it.asset_type) == source.asset_type
                    });
                    let found = added.next().ok_or("drop_unconfirmed_check_contents")?;
                    if added.next().is_some() {
                        return Err("ambiguous_drop_check_contents".into());
                    }
                    return Ok(Step::Finish(
                        json!({"ok":true,"object":id,"item":found.item_id,"name":found.name,"type":found.asset_type}),
                    ));
                }
                if inv.items.iter().any(|it| it.name == source.name) {
                    return Err("name_in_use".into());
                }
                let mut drops = contents_drop::plan(w, &[*item], idx, false, contents_drop::Target::Panel)?;
                let drop = drops
                    .pop()
                    .filter(|v| v.consume.is_none() && drops.is_empty())
                    .ok_or("copyable_item_required")?;
                self.old_ids = inv.items.iter().map(|it| it.item_id).collect();
                drop.command
            }
            Action::GetNextOwner { item: Some(item), .. } => {
                let it = task(*item)?;
                return Ok(Step::Finish(
                    json!({"ok":true,"object":id,"item":item,"next_owner":permissions(it.next_owner_mask)}),
                ));
            }
            Action::SetNextOwner {
                item: Some(item),
                copy,
                modify,
                transfer,
                ..
            } => {
                let it = task(*item)?;
                if it.owner_id != w.agent_id
                    || !app.build.contents_items_editable(w, idx)
                    || !it.to_inv_item().is_some_and(|it| actions::next_owner_editable(&it))
                    || matches!(it.asset_type, 2 | 24 | 25)
                    || it.asset_type == 56 && !copy
                {
                    return Err("next_owner_denied".into());
                }
                let mask = next_mask(it.next_owner_mask, it.base_mask, it.owner_mask, *copy, *modify, *transfer)?;
                if permissions(mask) == permissions(it.next_owner_mask) {
                    return Ok(Step::Finish(
                        json!({"ok":true,"object":id,"item":item,"next_owner":permissions(mask)}),
                    ));
                }
                if self.sent.is_some() {
                    return Err("permissions_unconfirmed_check_contents".into());
                }
                let mut value = Box::new(it.clone());
                if it.asset_type == 6 {
                    value.flags = actions::object_permission_flags(
                        it.flags,
                        [it.group_mask, it.everyone_mask, it.next_owner_mask],
                        [it.group_mask, it.everyone_mask, mask],
                    );
                }
                value.next_owner_mask = mask;
                BuildCmd::UpdateTaskInventory {
                    handle,
                    local_id,
                    item: value,
                }
            }
            Action::WriteNotecard {
                name, item: None, text, ..
            } if self.new_note.is_none() => {
                checked_name(name)?;
                Notecard::validate_text(text)?;
                if w.rlva.has("viewnote") || !app.build.contents_editable(w, idx) || !BuildTool::contents_create_cap(w, idx) {
                    return Err("notecard_create_denied".into());
                }
                if self.sent.is_some() {
                    let mut notes = inv.items.iter().filter(|it| {
                        it.name == *name && it.asset_type == 7 && !self.old_ids.contains(&it.item_id) && it.owner_id == w.agent_id
                    });
                    let found = notes.next().ok_or("creation_unconfirmed_check_contents")?;
                    if notes.next().is_some() {
                        return Err("ambiguous_notecard".into());
                    }
                    self.new_note = Some(found.item_id);
                    return Ok(Step::Wait);
                }
                if inv.items.iter().any(|it| it.name == *name) {
                    return Err("name_in_use_supply_task_item_id".into());
                }
                self.old_ids = inv.items.iter().map(|it| it.item_id).collect();
                let note = BuildTool::new_task_item(w, id, contents::AT_NOTECARD, contents::IT_NOTECARD, name.clone(), String::new());
                app.build.create_task_item(handle, note);
                self.sent = Some(Instant::now());
                self.listing = None;
                return Ok(Step::send(app.build.out.pop().ok_or("notecard_create_unavailable")?));
            }
            Action::ReadNotecard { item, .. } => return self.note(app, id, task(*item)?, None),
            Action::WriteNotecard { item, name, text, .. } => {
                let item = task(item.or(self.new_note).ok_or("missing_notecard")?)?;
                if item.name != *name {
                    return Err("notecard_name_changed".into());
                }
                return self.note(app, id, item, Some(text));
            }
            _ => return Err("invalid_task_operation".into()),
        };
        self.sent = Some(Instant::now());
        self.listing = None;
        Ok(Step::send(NetCommand::Build(cmd)))
    }

    fn note(&mut self, app: &App, object: Uuid, task: &TaskItem, text: Option<&String>) -> Result<Step, String> {
        let item = task.item_id;
        let w = &app.world;
        let metadata = app
            .task_notecard_item(object, item)
            .filter(|it| it.asset_type == 7 && it.owner_mask & perm::COPY != 0)
            .ok_or("notecard_read_denied")?;
        if w.rlva.has("viewnote") || text.is_some() && metadata.owner_mask & perm::MODIFY == 0 {
            return Err("notecard_permission_denied".into());
        }
        let handle = w.main_region.ok_or("no_region")?;
        if self.saving.is_some() {
            return Ok(Step::Wait);
        }
        if self.loading.is_none() && !metadata.asset_id.is_nil() {
            self.loading = Some((object, item, metadata.asset_id));
            return Ok(Step::send(NetCommand::PreviewTaskNotecard {
                handle,
                object,
                item: Box::new(metadata),
            }));
        }
        let note = if let Some((_, _, asset)) = self.loading {
            if asset != metadata.asset_id {
                return Err("notecard_changed".into());
            }
            let Some(note) = self.note.take() else { return Ok(Step::Wait) };
            note?
        } else {
            Notecard::default()
        };
        let embedded = note.attachment_names(&note.text).len();
        let Some(text) = text else {
            return Ok(Step::Finish(
                json!({"ok":true,"object":object,"item":item,"name":task.name,"text":note.text,"embedded":embedded,"untrusted":true}),
            ));
        };
        if embedded != 0 {
            return Err("notecard_has_embedded_inventory".into());
        }
        Notecard::validate_text(text)?;
        let data = note.encode(text)?;
        let request = Uuid::new_v4();
        self.saving = Some((request, object, item));
        Ok(Step::send(NetCommand::SaveTaskNotecard {
            request,
            handle,
            object,
            item,
            data,
        }))
    }
}

impl App {
    pub(in crate::app) fn mcp_note_loaded(&mut self, object: Uuid, item: Uuid, asset: Uuid, result: &Result<Vec<u8>, String>) {
        if let Some(Work::Creator(c)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && c.state.loading == Some((object, item, asset))
        {
            c.state.note = Some(
                result
                    .as_ref()
                    .map_err(|_| "notecard_load_failed".to_owned())
                    .and_then(|bytes| Notecard::decode(bytes)),
            );
        }
    }
    pub(in crate::app) fn mcp_note_saved(&mut self, request: Uuid, object: Uuid, item: Uuid, result: &Result<Uuid, String>) -> bool {
        if let Some(Work::Creator(c)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && c.state.saving == Some((request, object, item))
        {
            c.state.answer = Some(match result {
                Ok(asset) if !asset.is_nil() => {
                    self.build.contents_changed(object);
                    json!({"ok":true,"object":object,"item":item,"saved":true,"created":c.state.new_note.is_some()})
                }
                _ => json!({"ok":false,"error":"notecard_save_failed_check_contents","object":object,"item":item}),
            });
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_owner_keeps_unrelated_flags_and_enforces_copy_or_transfer() {
        let all = perm::UNRESTRICTED;
        assert!(next_mask(0, all, all, false, true, false).is_err());
        assert!(next_mask(0, all, perm::TRANSFER, true, false, true).is_err());
        let m = next_mask(perm::EXPORT | perm::COPY, all, all, false, true, true).unwrap();
        assert_eq!(m, perm::MOVE | perm::EXPORT | perm::TRANSFER | perm::MODIFY);
    }
    #[test]
    fn inventory_replies_do_not_cross_jobs() {
        let mut change = Change::new(Action::GetNextOwner { object: None, item: None });
        let req = Uuid::new_v4();
        change.state.inventory = Some((req, Uuid::new_v4(), perm::TRANSFER));
        assert!(!change.inventory_reply(Uuid::new_v4(), true));
        assert!(change.inventory_reply(req, false));
        assert_eq!(change.state.answer.unwrap()["ok"], false);
    }
}
