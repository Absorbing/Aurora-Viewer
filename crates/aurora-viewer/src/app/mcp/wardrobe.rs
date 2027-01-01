//! Inventory-backed clothing and attachments use the same COF write as
//! Appearance. An acknowledged outfit write starts the simulator's attach
//! or detach request, so we check the avatar separately before reporting it.
use super::{Action, App, Step, objects, worn};
use crate::world::{
    appearance::{self, Action as Wear},
    bridge,
    inventory::actions,
    marketplace,
};
use serde_json::json;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn busy(app: &App) -> bool {
    app.shape_ui.open
        || app.shape_ui.loading.is_some()
        || app.shape_ui.draft.as_ref().is_some_and(|d| d.pending.is_some() || d.dirty())
        || app.wearable_ui.open
        || app.wearable_ui.loading.is_some()
        || app.physics_ui.open
        || app.physics_ui.loading.is_some()
        || app.appearance_ui.pending.is_some()
        || (app.panels.appearance && app.appearance_ui.editing)
        || app.inventory_ui.pending.is_some()
        || app.world.attachment_inventory.linking()
        || app.world.rlva.appearance_busy
        || !app.world.rlva.appearance.is_empty()
        || app.outfit_batch.is_some()
        || app.outfit_portrait.is_some()
        || app.avatar_studio.active
        || app.studio_transition.busy()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Add(u8),
    Remove,
    Layer(usize),
}

/// The viewer will replace an existing layer when an Add would exceed
/// the cap (including the single physics layer). Never accept that plan.
fn check_membership(mut current: HashSet<Uuid>, planned: HashSet<Uuid>, item: Uuid, op: Operation) -> Result<(), String> {
    match op {
        Operation::Add(_) => {
            current.insert(item);
        }
        Operation::Remove => {
            current.remove(&item);
        }
        Operation::Layer(_) => {}
    }
    if current != planned {
        return Err("outfit_would_change_other_items".into());
    }
    Ok(())
}

fn move_layer(layers: &mut Vec<Uuid>, id: Uuid, index: usize) -> Result<(), String> {
    let from = layers.iter().position(|&i| i == id).ok_or("clothing_not_worn")?;
    if index >= layers.len() {
        return Err("layer_index_out_of_range".into());
    }
    layers.remove(from);
    layers.insert(index, id);
    Ok(())
}

struct Goal {
    item: Uuid,
    name: String,
    operation: Operation,
    layer: Option<u8>,
    layers: Vec<Uuid>,
    point: Option<u8>,
    needs_hud: bool,
    before: i32,
    began: Instant,
    request: Option<Uuid>,
    answer: Option<bool>,
}

fn access(app: &App) -> Result<(), String> {
    if !app.mcp.outfit_access {
        return Err("enable_outfit_access_in_mcp_session".into());
    }
    if app.world.rlva.has("showinv") {
        return Err("restricted".into());
    }
    Ok(())
}

/// Inventory results should explain exactly why the same default change
/// would fail, including an item that needs an explicit attachment point.
pub(super) fn blocked(app: &App, entry: Uuid, worn: bool) -> Option<String> {
    let operation = if worn { Operation::Remove } else { Operation::Add(0) };
    access(app).and_then(|()| Goal::prepare(app, entry, operation)).err()
}

impl Goal {
    fn prepare(app: &App, entry: Uuid, op: Operation) -> Result<(Self, Wear), String> {
        if busy(app) {
            return Err("user_editing".into());
        }
        let w = &app.world;
        let inv = &w.inventory;
        let cof = appearance::cof(inv).ok_or("outfit_not_ready")?;
        if !appearance::complete(inv, cof) || (!app.demo && (!w.inventory_writable() || !w.outfit.is_idle())) {
            return Err("outfit_not_ready".into());
        }
        let item = actions::original(inv, entry).ok_or("unknown_inventory_item")?;
        let it = inv.items.get(&item).ok_or("unknown_inventory_item")?;
        if item.is_nil()
            || it.owner != w.agent_id
            || item == app.bridge_runtime.item()
            || appearance::is_bridge(inv, item)
            || bridge::own_bridge(inv, item)
            || appearance::coalesced(it)
            || [entry, item]
                .iter()
                .any(|&id| actions::library(inv, id) || actions::in_type(inv, id, 14))
            || marketplace::root(inv).is_some_and(|r| actions::under(inv, entry, r) || actions::under(inv, item, r))
        {
            return Err("unavailable_outfit_item".into());
        }
        let saved = (it.flags & 0xff) as u8;
        let layer = match it.asset_type {
            5 if (4..=16).contains(&saved) => Some(saved),
            6 => None,
            13 => return Err("body_part_replacement_not_supported".into()),
            _ => return Err("expected_clothing_or_attachment".into()),
        };
        let attached = w.outfit_attachment_points();
        let links = appearance::folder_links(inv, cof);
        // A COF sync also tries to put back any missing object on its list.
        // Leave that to the viewer's own outstanding restore.
        if links.iter().any(|link| {
            !link.folder && inv.items.get(&link.target).is_some_and(|v| v.asset_type == 6) && !attached.contains_key(&link.target)
        }) {
            return Err("outfit_attachments_not_ready".into());
        }
        let current: HashSet<_> = links
            .iter()
            .filter(|link| !link.folder)
            .map(|link| link.target)
            .chain(attached.keys().copied())
            .collect();
        let mut layers = layer.map(|kind| worn::layer_ids(app, kind)).unwrap_or_default();
        let locks = w.rlva_wear_locks();
        let mut point = attached.get(&item).copied();
        let action = match op {
            Operation::Add(requested) => {
                if current.contains(&item) {
                    return Err("already_worn".into());
                }
                if layer.is_some() && requested != 0 {
                    return Err("clothing_has_no_attachment_point".into());
                }
                if layer.is_none() {
                    if attached.len() + w.temp_attachments().len() >= w.attachment_limit() {
                        return Err("attachment_limit_reached".into());
                    }
                    // Pin a known default to the checked point. A zero with no
                    // saved point leaves the choice to the simulator.
                    let resolved = w.rlva_rez_point(item, requested);
                    point = Some(if resolved == 0 { saved } else { resolved });
                }
                let at = point.unwrap_or(0);
                if !locks.wear(inv, entry, at).add || !w.rlva_can_add(item, at, Uuid::nil()) {
                    return Err("wear_restricted".into());
                }
                Wear::WearItem {
                    item: entry,
                    replace: false,
                    point: at,
                }
            }
            Operation::Remove | Operation::Layer(_) => {
                if !current.contains(&item) || (layer.is_none() && point.is_none()) {
                    return Err("item_not_worn".into());
                }
                if let Some(i) = w.worn_attachment(&item) {
                    if w.concealed(i) || w.objects.get(i).is_none_or(|o| o.is_client_preview()) {
                        return Err("unavailable_outfit_item".into());
                    }
                    if objects::locked(app, i) {
                        return Err("user_editing".into());
                    }
                    if w.rlva_locked_attachment(i) {
                        return Err("attachment_locked".into());
                    }
                }
                if !locks.can_remove(item) || !w.rlva_can_remove(item, Uuid::nil()) {
                    return Err("removal_restricted".into());
                }
                if let Operation::Layer(index) = op {
                    if layer.is_none() {
                        return Err("expected_clothing_layer".into());
                    }
                    if !locks.wear(inv, entry, 0).add || !w.rlva_can_add(item, 0, Uuid::nil()) {
                        return Err("wear_restricted".into());
                    }
                    move_layer(&mut layers, item, index)?;
                    Wear::PlaceLayer(item, index)
                } else {
                    Wear::Remove(item)
                }
            }
        };
        let needs_hud = match point {
            None => false,
            Some(0) => true,
            Some(at) => {
                w.avatar_lib.attach_points.get(&at).ok_or("unknown_attachment_point")?.hud || crate::scene::complexity::is_hud_point(at)
            }
        };
        if needs_hud && !app.mcp.hud_access {
            return Err("enable_hud_access_or_choose_body_point".into());
        }
        let (change, _) = appearance::plan_limited(inv, action.clone(), &attached, w.attachment_limit())?;
        if !w.rlva_outfit_allowed(&links, &change.links, Uuid::nil()) {
            return Err("outfit_restricted".into());
        }
        let planned = change.links.iter().filter(|link| !link.folder).map(|link| link.target).collect();
        check_membership(current, planned, item, op)?;
        if let Some(kind) = layer {
            let mut links: Vec<_> = change
                .links
                .iter()
                .filter(|l| {
                    !l.folder
                        && inv
                            .items
                            .get(&l.target)
                            .is_some_and(|it| it.asset_type == 5 && it.flags & 0xff == u32::from(kind))
                })
                .collect();
            links.sort_by_cached_key(|l| appearance::layer_rank(l, u32::from(kind)));
            let expected: Vec<_> = links.iter().map(|l| l.target).collect();
            if matches!(op, Operation::Layer(_)) && expected != layers {
                return Err("layer_order_not_ready".into());
            }
            layers = expected;
        }
        Ok((
            Self {
                item,
                name: it.name.clone(),
                operation: op,
                layer,
                layers,
                point,
                needs_hud,
                before: w.appearance_cof_version(&w.agent_id),
                began: Instant::now(),
                request: None,
                answer: None,
            },
            action,
        ))
    }

    fn observed(&self, app: &App) -> bool {
        let w = &app.world;
        if let Some(kind) = self.layer {
            return appearance::cof(&w.inventory).is_some_and(|cof| appearance::complete(&w.inventory, cof))
                && worn::layer_ids(app, kind) == self.layers;
        }
        if w.objects.index_of_uuid(&w.agent_id).is_none() {
            return false;
        }
        let root = w.worn_attachment(&self.item);
        match self.operation {
            Operation::Remove => root.is_none(),
            Operation::Add(_) => root
                .filter(|&i| !w.concealed(i))
                .and_then(|i| w.objects.get(i))
                .is_some_and(|object| {
                    !object.is_client_preview()
                        && !object.full_id.is_nil()
                        && object.attachment_point() != 0
                        && (self.point == Some(0) || self.point == Some(object.attachment_point()))
                }),
            Operation::Layer(_) => false,
        }
    }

    fn result(&self, app: &App, dry_run: bool, submitted: bool) -> Step {
        let w = &app.world;
        let attachment = w.worn_attachment(&self.item).and_then(|i| w.objects.get(i));
        let point = attachment.map(|o| o.attachment_point()).or(self.point);
        let hud = point
            .is_some_and(|at| crate::scene::complexity::is_hud_point(at) || w.avatar_lib.attach_points.get(&at).is_some_and(|p| p.hud));
        let index = self.layers.iter().position(|id| *id == self.item);
        let fresh = app.demo || w.bakes_locally() || w.appearance_cof_version(&w.agent_id) > self.before;
        Step::Finish(json!({
            "ok":true,"item":self.item,"name":self.name,"dry_run":dry_run,"submitted":submitted,
            "confirmed":!dry_run,"kind":if self.layer.is_some() {"clothing"} else if hud {"hud"} else {"attachment"},
            "wearable_type":self.layer,"wearable_name":self.layer.and_then(|k| appearance::wearables().get(usize::from(k))),
            "layer_index":index,"point":point,
            "attached":attachment.is_some(),"object":attachment.map(|o|o.full_id),
            "appearance_new":submitted && fresh,
            "look_complete":app.scene.own_look_complete(w)
        }))
    }
}

pub(super) struct Change {
    action: Action,
    pending: Option<Goal>,
}

impl Change {
    pub(super) fn new(action: Action) -> Self {
        Self { action, pending: None }
    }

    pub(super) fn answered(&mut self, request: Uuid, ok: bool) {
        if let Some(goal) = &mut self.pending
            && goal.request == Some(request)
            && goal.answer.is_none()
        {
            goal.answer = Some(ok);
        }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        access(app)?;
        if let Some(goal) = &self.pending {
            if goal.needs_hud && !app.mcp.hud_access {
                return Err("hud_access_revoked_check_outfit".into());
            }
            if goal.answer == Some(false) {
                return Err("outfit_update_failed_check_outfit".into());
            }
            if goal.answer == Some(true) && goal.observed(app) {
                return Ok(goal.result(app, false, true));
            }
            if goal.began.elapsed() >= Duration::from_secs(35) {
                return Err("outfit_unconfirmed_check_avatar_before_retry".into());
            }
            return Ok(Step::Wait);
        }
        let (entry, op, dry) = match self.action {
            Action::Wear { item, point, dry_run } => (item, Operation::Add(point.unwrap_or(0)), dry_run),
            Action::Unwear { item, dry_run } => (item, Operation::Remove, dry_run),
            Action::MoveLayer { item, index, dry_run } => (item, Operation::Layer(index), dry_run),
            _ => return Err("invalid_outfit_action".into()),
        };
        let (mut goal, action) = Goal::prepare(app, entry, op)?;
        if dry || (matches!(op, Operation::Layer(_)) && goal.observed(app)) {
            return Ok(goal.result(app, dry, false));
        }
        app.appearance_ui.message.clear();
        app.appearance_ui.rlva_refused = false;
        app.apply_appearance_action(action);
        goal.request = app.appearance_ui.pending.map(|(id, _)| id);
        if goal.request.is_none() {
            // Only the offline simulator answers inside the call to send.
            if !app.demo || !app.appearance_ui.message.is_empty() || app.appearance_ui.rlva_refused {
                return Err("outfit_request_refused".into());
            }
            goal.answer = Some(true);
        }
        self.pending = Some(goal);
        Ok(Step::Wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outfit_reply_must_match_and_cannot_overwrite_a_refusal() {
        let item = Uuid::from_u128(1);
        let request = Uuid::from_u128(2);
        let mut change = Change::new(Action::Unwear { item, dry_run: false });
        change.pending = Some(Goal {
            item,
            name: String::new(),
            operation: Operation::Remove,
            layer: Some(4),
            layers: Vec::new(),
            point: None,
            needs_hud: false,
            before: 1,
            began: Instant::now(),
            request: Some(request),
            answer: None,
        });
        change.answered(Uuid::from_u128(3), true);
        assert_eq!(change.pending.as_ref().unwrap().answer, None);
        change.answered(request, false);
        change.answered(request, true);
        assert_eq!(change.pending.as_ref().unwrap().answer, Some(false));
    }

    #[test]
    fn adding_never_silently_replaces_an_existing_layer() {
        let old = Uuid::from_u128(1);
        let new = Uuid::from_u128(2);
        let current = HashSet::from([old]);
        assert!(check_membership(current.clone(), HashSet::from([new]), new, Operation::Add(0)).is_err());
        assert!(check_membership(current.clone(), HashSet::from([old, new]), new, Operation::Add(0)).is_ok());
        assert!(check_membership(current.clone(), current.clone(), old, Operation::Remove).is_err());
        assert!(check_membership(current, HashSet::new(), old, Operation::Remove).is_ok());
    }

    #[test]
    fn layer_indices_are_zero_based_and_never_clamped() {
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        let mut layers = vec![a, b, c];
        move_layer(&mut layers, c, 0).unwrap();
        assert_eq!(layers, [c, a, b]);
        move_layer(&mut layers, c, 2).unwrap();
        assert_eq!(layers, [a, b, c]);
        assert!(move_layer(&mut layers, b, 3).is_err());
        assert!(move_layer(&mut layers, Uuid::nil(), 1).is_err());
        assert_eq!(layers, [a, b, c]);
    }
}
