//! Server replies for package steps, independent of the user's selection.
use super::{App, Step, Work, objects};
use crate::build::{self, contents};
use crate::world::inventory::actions;
use aurora_llsd::{Llsd, llsd_map};
use aurora_net::{
    NetCommand,
    build::BuildCmd,
    inventory::operations::{Operation, Reply},
};
use glam::{Quat, Vec3};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A caller can tighten the existing placement check. Reject invalid values
/// during plan deserialization, before any upload or inventory edit.
#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(try_from = "u16")]
pub(super) struct Tolerance(pub(super) u16);

impl Default for Tolerance {
    fn default() -> Self {
        Self(50)
    }
}

impl TryFrom<u16> for Tolerance {
    type Error = &'static str;
    fn try_from(mm: u16) -> Result<Self, Self::Error> {
        (1..=50).contains(&mm).then_some(Self(mm)).ok_or("expected 1 to 50 mm")
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub object: Uuid,
    pub position: Option<[f32; 3]>,
    pub rotation: Option<[f32; 4]>,
    pub scale: Option<[f32; 3]>,
}

impl Target {
    fn error_mm(&self, p: Vec3) -> Option<f32> {
        self.position.map(|v| p.distance(Vec3::from_array(v)) * 1000.)
    }
    fn matches(&self, p: Vec3, r: Quat, s: Vec3, tolerance: Tolerance) -> bool {
        self.error_mm(p).is_none_or(|mm| mm <= f32::from(tolerance.0))
            && self.rotation.is_none_or(|v| {
                let q = Quat::from_array(v);
                q.is_finite() && q.length_squared() > 1e-10 && q.normalize().dot(r).abs() >= 0.999962
            })
            && self.scale.is_none_or(|v| (Vec3::from_array(v) - s).abs().max_element() <= 0.01)
    }
}

/// A single transform can be in worn edit space or on a child. Unlike
/// Verify, do not depend on GetObjectCost supporting non-root targets.
pub(super) struct Readback {
    target: Target,
    tolerance: Tolerance,
    requested: Option<Instant>,
    observed: bool,
}
impl Readback {
    pub fn new(target: Target, tolerance: Option<Tolerance>) -> Self {
        Self {
            target,
            tolerance: tolerance.unwrap_or(Tolerance(5)),
            requested: None,
            observed: false,
        }
    }
    pub fn poll(&mut self, app: &App) -> Result<Step, String> {
        let id = self.target.object;
        let idx = objects::readable(app, id)?;
        let w = &app.world;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        if !app.demo && !self.observed {
            if let Some(t) = self.requested {
                return if t.elapsed() > Duration::from_secs(12) {
                    Err("transform_readback_timeout".into())
                } else {
                    Ok(Step::Wait)
                };
            }
            self.requested = Some(Instant::now());
            return Ok(Step::send(NetCommand::RequestObjects {
                handle: o.key.region,
                local_ids: vec![o.key.local_id],
            }));
        }
        let (p, r) = crate::build::worn_edit_values(w, idx)
            .or_else(|| crate::scene::Scene::object_transform(w, idx, Instant::now(), 0).map(|(p, r, _)| (p, r)))
            .ok_or("object_not_ready")?;
        let scale_error = self
            .target
            .scale
            .map(|v| (Vec3::from_array(v) - o.scale).abs().max_element() * 1000.);
        let ok = self.target.matches(p, r, o.scale, self.tolerance) && scale_error.is_none_or(|s| s <= f32::from(self.tolerance.0));
        let mut result = json!({"ok":ok,"object":id,"space":objects::space(w,idx),"position":p.to_array(),
    "rotation":r.to_array(),"scale":o.scale.to_array(),"position_error_mm":self.target.error_mm(p),
    "scale_error_mm":scale_error,"tolerance_mm":self.tolerance,"simulator_update":self.observed});
        if !ok {
            result["error"] = json!("transform_mismatch");
        }
        Ok(Step::Finish(result))
    }
}
pub(super) struct Verify {
    targets: Vec<Target>,
    tolerance: Tolerance,
    started: Instant,
    stable: Option<Instant>,
    refresh: Option<(Instant, HashSet<Uuid>)>,
    tag: Option<u64>,
    reply: Option<Result<Vec<f64>, String>>,
}
fn costs(reply: &Llsd, targets: &[Target]) -> Result<Vec<f64>, String> {
    targets
        .iter()
        .map(|t| {
            let entry = &reply[t.object.to_string().as_str()]["linked_set_resource_cost"];
            let n = match entry {
                Llsd::Integer(v) => *v as f64,
                Llsd::Real(v) => *v,
                _ => return Err("land_impact_missing".into()),
            };
            if !n.is_finite() || n < 0.0 {
                return Err("invalid_land_impact".into());
            }
            Ok(n)
        })
        .collect()
}
impl Verify {
    pub fn new(targets: Vec<Target>, tolerance: Tolerance) -> Self {
        Self {
            targets,
            tolerance,
            started: Instant::now(),
            stable: None,
            refresh: None,
            tag: None,
            reply: None,
        }
    }
    pub fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        if self.targets.is_empty() || self.targets.len() > 64 {
            return Err("expected_1_to_64_targets".into());
        }
        let mut seen = HashSet::new();
        let mut local_ids = Vec::new();
        let mut poses = Vec::new();
        for target in &self.targets {
            let id = target.object;
            let i = objects::readable(app, id)?;
            let w = &app.world;
            let obj = w.objects.get(i).ok_or("unknown_object")?;
            if obj.parent_id != 0 || !seen.insert(id) || build::root_of(w, i) != i {
                return Err("distinct_world_roots_required".into());
            }
            local_ids.push(obj.key.local_id);
            let mut pose = json!({"object":id,"position":obj.position.to_array(),"rotation":obj.rotation.to_array(),"scale":obj.scale.to_array(),
                "position_error_mm": target.error_mm(obj.position), "tolerance_mm":self.tolerance});
            if !target.matches(obj.position, obj.rotation, obj.scale, self.tolerance) {
                self.stable = None;
                if self.tag.is_some() || self.started.elapsed() > Duration::from_secs(12) {
                    pose["ok"] = json!(false);
                    pose["error"] = json!("placement_mismatch");
                    return Ok(Step::Finish(pose));
                }
                return Ok(Step::Wait);
            }
            poses.push(pose);
        }
        if self.stable.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(750) {
            return Ok(Step::Wait);
        }
        // set_transform updates the local scene optimistically. Require a new full
        // simulator update for every UUID before reporting a matching pose.
        if !app.demo {
            if let Some((when, waiting)) = &self.refresh {
                if !waiting.is_empty() {
                    return if when.elapsed() > Duration::from_secs(12) {
                        Err("placement_readback_unavailable".into())
                    } else {
                        Ok(Step::Wait)
                    };
                }
            } else {
                self.refresh = Some((Instant::now(), seen));
                let handle = app.world.main_region.ok_or("region_missing")?;
                return Ok(Step::send(NetCommand::RequestObjects { handle, local_ids }));
            }
        }
        if let Some(result) = self.reply.take() {
            let values = result?;
            let mut total = 0.;
            for (pose, li) in poses.iter_mut().zip(values) {
                pose["land_impact"] = json!(li);
                total += li;
            }
            return Ok(Step::Finish(json!({"ok":true,"objects":poses,"land_impact":total})));
        }
        if self.tag.is_none() {
            let body = llsd_map! {"object_ids"=>Llsd::Array(self.targets.iter().map(|t|Llsd::from(t.object)).collect())};
            let handle = app.world.main_region.ok_or("region_missing")?;
            let tag = app
                .build
                .cap(handle, "GetObjectCost", false, body, build::edits::CapPurpose::AreaSearchCost);
            self.tag = Some(tag);
            let command = app.build.out.pop().ok_or("missing_cost_request")?;
            return Ok(Step::send(command));
        }
        if self.started.elapsed() > Duration::from_secs(25) {
            return Err("land_impact_timeout".into());
        }
        Ok(Step::Wait)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Folder {
    pub id: Option<Uuid>,
    pub parent: Option<Uuid>,
    pub name: Option<String>,
}
impl Folder {
    pub fn existing(id: Uuid) -> Self {
        Self {
            id: Some(id),
            name: None,
            parent: None,
        }
    }
    pub fn valid(&self) -> bool {
        match (self.id, &self.name) {
            (Some(id), None) => !id.is_nil() && self.parent.is_none(),
            (None, Some(s)) => valid_name(s),
            _ => false,
        }
    }
}
pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && name.len() <= 63 && crate::text_validation::Policy::PrintableNoPipe.accepts(name)
}
pub(super) fn folders(app: &App, query: String, offset: usize) -> Result<Step, String> {
    if app.world.rlva.has("showinv") || query.len() > 256 {
        return Err("inventory_query_refused".into());
    }
    let inv = &app.world.inventory;
    let query = query.to_lowercase();
    let mut hits = inv
        .folders
        .values()
        .filter(|f| f.info.name.to_lowercase().contains(&query) && destination(app, f.info.id))
        .collect::<Vec<_>>();
    hits.sort_by_key(|f| (&f.info.name, f.info.id));
    let page = hits
        .iter()
        .skip(offset)
        .take(50)
        .map(|f| json!({"id":f.info.id,"parent":f.info.parent,"name":f.info.name}))
        .collect::<Vec<_>>();
    Ok(Step::Finish(json!({"ok":true,"root":inv.root,"folders":page,"total":hits.len()})))
}
pub(super) fn destination(app: &App, id: Uuid) -> bool {
    let inv = &app.world.inventory;
    actions::destination(inv, id)
        && actions::under(inv, id, inv.root)
        && !app.settings.inventory.protected.contains(&id)
        && !crate::world::marketplace::root(inv).is_some_and(|root| actions::under(inv, id, root))
}

pub(super) struct Sort {
    items: Vec<Uuid>,
    folder: Folder,
    creating: Option<Uuid>,
    request: Option<Uuid>,
    response: Option<Result<(), String>>,
    submitted: Option<usize>,
}
impl Sort {
    pub fn new(items: Vec<Uuid>, folder: Folder) -> Self {
        Self {
            items,
            folder,
            creating: None,
            request: None,
            response: None,
            submitted: None,
        }
    }
    pub fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        if self.request.is_some() {
            return Ok(Step::Wait);
        }
        if let Some(res) = self.response.take() {
            res?;
        }
        let inv = &app.world.inventory;
        if app.world.rlva.has("showinv")
            || !self.folder.valid()
            || self.items.len() > 128
            || self.items.iter().collect::<HashSet<_>>().len() != self.items.len()
        {
            return Err("invalid_or_restricted_sort".into());
        }
        let parent = self.folder.id.or(self.folder.parent).unwrap_or(inv.root);
        if !destination(app, parent) {
            return Err("destination_not_available".into());
        }
        if let Some(count) = self.submitted {
            if self.items.iter().any(|id| actions::parent(inv, *id) != Some(parent)) {
                return Ok(Step::Wait);
            }
            return Ok(Step::Finish(
                json!({"ok":true,"folder":parent,"name":actions::name(inv,parent),"count":count}),
            ));
        }
        if app.inventory_ui.pending.is_some() || inv.undo.busy() {
            return Err("inventory_busy".into());
        }
        let worn = crate::ui::appearance::items::worn_labels(&app.world)
            .into_keys()
            .collect::<HashSet<_>>();
        let protected = &app.settings.inventory.protected;
        for id in &self.items {
            if !inv.items.contains_key(id)
                || worn.contains(id)
                || !actions::relocatable(inv, *id, protected)
                || actions::in_type(inv, *id, 14)
                || actions::in_type(inv, *id, 46)
                || crate::world::marketplace::root(inv).is_some_and(|root| actions::under(inv, *id, root))
            {
                return Err("protected_or_unknown_inventory_item".into());
            }
        }
        let change = if let Some(name) = &self.folder.name {
            let mut matches = inv.folders.values().filter(|f| f.info.parent == parent && f.info.name == *name);
            if let Some(found) = matches.next() {
                if matches.next().is_some() {
                    return Err("ambiguous_folder_use_id".into());
                }
                self.folder = Folder::existing(found.info.id);
                return Ok(Step::Wait);
            }
            let change = actions::create_folder(parent, name)?;
            let Some(Operation::Folder { id, .. }) = change.operations.first() else {
                return Err("could_not_create_folder".into());
            };
            self.creating = Some(*id);
            change
        } else {
            // Several packages can rez copies of the same inventory item.
            // Verify all destinations, but only submit and count actual moves.
            let moves: Vec<_> = self
                .items
                .iter()
                .copied()
                .filter(|id| actions::parent(inv, *id) != Some(parent))
                .collect();
            self.submitted = Some(moves.len());
            if moves.is_empty() {
                return Ok(Step::Wait);
            }
            let change = actions::move_selection(inv, &moves, parent, protected, &worn)?;
            if change.operations.is_empty() {
                return Ok(Step::Wait);
            }
            change
        };
        let request = Uuid::new_v4();
        self.request = Some(request);
        Ok(Step::send(NetCommand::EditInventory { request, change }))
    }
}

impl App {
    pub(in crate::app) fn mcp_observe_roots(&mut self, sent: Instant, updates: &[aurora_net::objects::ObjectUpdate]) {
        if let Some(Work::WorldEdit(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            edit.observe(sent, updates);
        }
        if let Some(Work::Readback(check)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && check.requested.is_some_and(|t| sent >= t)
            && updates.iter().any(|o| o.full_id == check.target.object)
        {
            check.observed = true;
        }
        if let Some(Work::Object(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            edit.check.read.observe(sent, updates);
        }
        if let Some(Work::Verify(v)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && let Some((since, pending)) = &mut v.refresh
            && sent >= *since
        {
            for update in updates {
                pending.remove(&update.full_id);
            }
        }
    }

    pub(in crate::app) fn mcp_cost_reply(&mut self, tag: u64, result: &Result<Llsd, String>) {
        if let Some(Work::WorldEdit(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            edit.reply(tag, result);
        }
        if let Some(Work::Object(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            edit.check.read.reply(
                tag,
                result.as_ref().is_ok_and(|body| !matches!(&body["success"], Llsd::Boolean(false))),
            );
        }
        if let Some(Work::Verify(v)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && v.tag == Some(tag)
        {
            v.reply = Some(match result {
                Ok(body) => costs(body, &v.targets),
                Err(_) => Err("land_impact_unavailable".into()),
            });
        }
    }
    pub(in crate::app) fn mcp_sort_reply(&mut self, request: Uuid, result: &Result<Reply, String>) -> bool {
        if let Some(Work::Creator(change)) = self.mcp.job.as_mut().map(|j| &mut j.work)
            && change.inventory_reply(request, result.is_ok())
        {
            if let Ok(reply) = result {
                self.world.inventory.apply(reply.contents.clone());
            }
            return true;
        }
        let Some(Work::Sort(s)) = self.mcp.job.as_mut().map(|j| &mut j.work) else {
            return false;
        };
        if s.request != Some(request) {
            return false;
        }
        s.request = None;
        s.response = Some(match result {
            Err(_) => Err("inventory_change_failed_check_folder".into()),
            Ok(reply) => {
                if let Some(id) = s.creating.take() {
                    s.folder = Folder::existing(reply.created.get(&id).copied().unwrap_or(id));
                }
                self.world.inventory.apply(reply.contents.clone());
                self.world.inventory.created_folders(reply.folders.clone());
                Ok(())
            }
        });
        true
    }
}

// Request the listing afresh twice. Only the simulator can confirm a change.
pub(super) struct ContentsChange {
    object: Uuid,
    item: Uuid,
    name: String,
    new_name: Option<String>,
    sent: bool,
    wait: Option<(u64, Instant)>,
    after: Instant,
}
impl ContentsChange {
    pub fn new(object: Uuid, item: Uuid, name: String, new_name: Option<String>) -> Self {
        Self {
            object,
            item,
            name,
            new_name,
            sent: false,
            wait: None,
            after: Instant::now(),
        }
    }
    pub fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        let idx = objects::editable(app, self.object)?;
        if app.world.rlva.has("showinv") || self.item.is_nil() {
            return Err("contents_change_denied".into());
        }
        if let Some(new_name) = &self.new_name {
            if !app.build.contents_items_editable(&app.world, idx)
                || !valid_name(new_name)
                || self.name == *new_name
                || actions::clean_name(new_name).ok().as_ref() != Some(new_name)
            {
                return Err("rename_denied_or_invalid_name".into());
            }
        } else if !app.build.contents_removable(&app.world, idx) || !app.world.rlva_can_save_script(self.object) || !valid_name(&self.name)
        {
            return Err("script_removal_denied".into());
        }
        let obj = app.world.objects.get(idx).ok_or("unknown_object")?;
        let handle = obj.key.region;
        let local_id = obj.key.local_id;
        let current = app.build.contents.objects.get(&self.object);
        if Instant::now() < self.after {
            return Ok(Step::Wait);
        }
        let Some((generation, time)) = self.wait else {
            self.wait = Some((current.map_or(0, |l| l.generation), Instant::now()));
            return Ok(Step::send(NetCommand::Build(BuildCmd::RequestTaskInventory {
                handle,
                local_id,
                object_id: self.object,
            })));
        };
        let Some(inv) = current.filter(|l| !l.loading && l.generation != generation) else {
            return if time.elapsed() > Duration::from_secs(10) {
                Err("contents_unavailable".into())
            } else {
                Ok(Step::Wait)
            };
        };
        let found = inv.items.iter().find(|i| i.item_id == self.item);
        if let Some(new_name) = &self.new_name {
            let item = found.ok_or("task_item_not_found")?;
            if self.sent {
                if item.name != *new_name {
                    return Err("rename_unconfirmed_check_contents".into());
                }
                return Ok(Step::Finish(json!({"ok":true,"object":self.object,"item":self.item,
                    "previous":self.name,"name":item.name,"type":item.asset_type})));
            }
            if item.name != self.name || !contents::item_renameable(&app.world, item) {
                return Err("item_changed_or_rename_denied".into());
            }
            if inv.items.iter().any(|it| it.name == *new_name) {
                return Err("name_in_use".into());
            }
            let mut item = Box::new(item.clone());
            item.name.clone_from(new_name);
            self.sent = true;
            self.wait = None;
            self.after = Instant::now() + Duration::from_millis(900);
            return Ok(Step::send(NetCommand::Build(BuildCmd::UpdateTaskInventory {
                handle,
                local_id,
                item,
            })));
        }
        if self.sent {
            return if found.is_some() {
                Err("script_removal_unconfirmed".into())
            } else {
                Ok(Step::Finish(
                    json!({"ok":true,"object":self.object,"removed":self.item,"name":self.name}),
                ))
            };
        }
        if !found.is_some_and(|it| it.asset_type == contents::AT_LSL_TEXT && it.name == self.name) {
            return Err("script_identity_mismatch".into());
        }
        self.wait = None;
        self.sent = true;
        self.after = Instant::now() + Duration::from_millis(900);
        Ok(Step::send(NetCommand::Build(BuildCmd::RemoveTaskInventory {
            handle,
            local_id,
            item_id: self.item,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target() -> Target {
        Target {
            object: Uuid::new_v4(),
            position: Some([1., 2., 3.]),
            rotation: Some([0., 0., 0., 1.]),
            scale: None,
        }
    }
    #[test]
    fn placement_compares_distance_and_quaternion_sign() {
        let t = target();
        let default = Tolerance::default();
        assert!(t.matches(Vec3::new(1.02, 2., 3.), -Quat::IDENTITY, Vec3::ONE, default));
        assert!(!t.matches(Vec3::new(1.1, 2., 3.), Quat::IDENTITY, Vec3::ONE, default));
        assert!(!t.matches(Vec3::new(1., 2., 3.), Quat::from_rotation_x(0.1), Vec3::ONE, default));
        assert!(t.matches(Vec3::new(1.004, 2., 3.), Quat::IDENTITY, Vec3::ONE, Tolerance(5)));
        assert!(!t.matches(Vec3::new(1.004, 2.004, 3.), Quat::IDENTITY, Vec3::ONE, Tolerance(5)));
        assert!(serde_json::from_str::<Tolerance>("0").is_err());
        assert!(serde_json::from_str::<Tolerance>("51").is_err());
    }
    #[test]
    fn missing_cost_is_not_zero() {
        let t = target();
        let mut body = Llsd::new_map();
        body.insert(t.object.to_string(), llsd_map! {"linked_set_resource_cost"=>2.5});
        assert_eq!(costs(&body, std::slice::from_ref(&t)).unwrap(), vec![2.5]);
        assert!(costs(&body, &[t, target()]).is_err());
    }
    #[test]
    fn ambiguous_folder_specs_are_invalid() {
        let mut f = Folder::existing(Uuid::new_v4());
        assert!(f.valid());
        f.name = Some("Assets".into());
        assert!(!f.valid());
    }
}
