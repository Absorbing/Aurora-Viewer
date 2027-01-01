//! Object properties, per-face changes and world building for local MCP.
//! Nothing here changes the user's selection. A submission is never retried.
mod faces;
mod physics;
mod prim;

use super::{Action, App, Step, materials, objects, operations};
use crate::build::{self, BuildTool, edits::CapPurpose};
use aurora_llsd::{Llsd, llsd_map};
use aurora_net::{
    NetCommand,
    build::{BuildCmd, ObjectProps, PhysicsParams},
    objects::ObjectUpdate,
};
use aurora_prim::te::TextureFace;
pub(super) use faces::Face;
pub(super) use physics::Physics;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn details(app: &App, object: Uuid) -> Result<Value, String> {
    let idx = objects::readable(app, object)?;
    let w = &app.world;
    let root = w.objects.get(build::root_of(w, idx)).ok_or("unknown_root")?;
    let (faces, complete) = faces::inspect(app, idx);
    let physics = physics::inspect(app, idx)?;
    let prop = app.build.props.get(&object);
    Ok(
        json!({"ok":true,"object":object,"root":root.full_id,"name":objects::name(app,object),
        "description":prop.map(|p|p.description.as_str()),"untrusted":true,"physics":physics,
        "faces":faces,"faces_complete":complete,"user_editing":objects::locked(app,idx)}),
    )
}

#[derive(Default)]
struct Query {
    began: Option<Instant>,
    object: Uuid,
    root: Uuid,
    properties: Option<ObjectProps>,
    physics_tag: Option<u64>,
    physics: Option<PhysicsParams>,
    cost_tag: Option<u64>,
    impact: Option<f32>,
    weights_tag: Option<u64>,
    weights: Value,
}

impl Query {
    fn start(&mut self, app: &mut App, idx: usize, properties: bool, params: bool, costs: bool) -> Result<(), String> {
        let w = &app.world;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        let root = w.objects.get(build::root_of(w, idx)).ok_or("unknown_root")?;
        *self = Self {
            began: Some(Instant::now()),
            object: o.full_id,
            root: root.full_id,
            ..Default::default()
        };
        if properties {
            app.mcp.queries.extend(app.build.prim_properties_query(w, o.key));
        }
        let handle = o.key.region;
        let first = app.build.out.len();
        if params {
            let body = llsd_map! {"object_ids"=>Llsd::Array(vec![Llsd::from(self.object)])};
            self.physics_tag = Some(app.build.cap(
                handle,
                "GetObjectPhysicsData",
                false,
                body,
                CapPurpose::PhysicsData(vec![self.object]),
            ));
        }
        if costs && root.parent_id == 0 {
            let body = llsd_map! {"object_ids"=>Llsd::Array(vec![Llsd::from(self.root)])};
            self.cost_tag = Some(
                app.build
                    .cap(handle, "GetObjectCost", false, body, CapPurpose::ObjectCost(vec![self.root])),
            );
            let body = llsd_map! {"selected_roots"=>Llsd::Array(vec![Llsd::from(self.root)])};
            // Use a separate purpose to avoid overwriting the user's current selection weights.
            self.weights_tag = Some(
                app.build
                    .cap(handle, "ResourceCostSelected", false, body, CapPurpose::AreaSearchCost),
            );
        }
        // Demo can reply synchronously. Send only after Step::Wait has
        // reinstalled this job, just like the object properties requests.
        app.mcp.queries.extend(app.build.out.drain(first..));
        Ok(())
    }

    fn elapsed(&self) -> Duration {
        self.began.map_or(Duration::ZERO, |t| t.elapsed())
    }

    fn response(&mut self, tag: u64, result: &Result<Llsd, String>) {
        if self.physics_tag == Some(tag) {
            self.physics_tag = None;
            if let Ok(body) = result {
                self.physics = physics::received(&body[self.object.to_string().as_str()]);
            }
        }
        if self.cost_tag == Some(tag) {
            self.cost_tag = None;
            if let Ok(body) = result {
                self.impact = physics::number(&body[self.root.to_string().as_str()]["linked_set_resource_cost"]).filter(|n| *n >= 0.0);
            }
        }
        if self.weights_tag == Some(tag) {
            self.weights_tag = None;
            if let Ok(body) = result {
                let field = |key: &str| physics::number(&body["selected"][key]).filter(|n| *n >= 0.0);
                self.weights = json!({"physics":field("physics"),"download":field("streaming"),"server":field("simulation")});
            }
        }
    }
}

#[derive(Default)]
struct State {
    query: Query,
    sent: Option<Instant>,
    requested: Option<Instant>,
    observed_flags: Option<u32>,
    observed_faces: Option<Vec<TextureFace>>,
    placement: Option<prim::Placement>,
    taking: Option<prim::Taking>,
}

pub(super) struct Edit {
    action: Action,
    state: State,
}
impl Edit {
    pub(super) fn new(action: Action) -> Self {
        Self {
            action,
            state: State::default(),
        }
    }
    pub(super) fn properties(&mut self, props: &[ObjectProps]) {
        let q = &mut self.state.query;
        if q.began.is_some()
            && let Some(p) = props.iter().find(|p| p.full && p.object_id == q.object)
        {
            q.properties = Some(p.clone());
        }
    }
    pub(super) fn reply(&mut self, tag: u64, result: &Result<Llsd, String>) {
        self.state.query.response(tag, result);
    }
    pub(super) fn observe(&mut self, sent: Instant, updates: &[ObjectUpdate]) {
        let s = &mut self.state;
        if let Action::EditObject { object, .. } = &self.action
            && s.requested.is_some_and(|t| sent >= t)
            && let Some(o) = updates.iter().find(|o| o.full_id == *object)
        {
            s.observed_flags = Some(o.update_flags);
            if let Some(te) = &o.texture_entry {
                s.observed_faces = Some(te.faces.clone());
            }
        }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        let s = &mut self.state;
        match &self.action {
            Action::ObjectDetails { object } => s.inspect(app, *object),
            Action::EditObject {
                object,
                faces,
                physics,
                description,
                dry_run,
            } => s.patch(app, *object, faces.as_deref(), physics.as_ref(), description.as_deref(), *dry_run),
            Action::CreatePrim {
                kind,
                position,
                scale,
                dry_run,
            } => s.create(app, kind, *position, *scale, *dry_run),
            Action::Duplicate { object, offset, dry_run } => s.duplicate(app, *object, *offset, *dry_run),
            Action::Unlink { object, root, dry_run } => s.unlink(app, *object, *root, *dry_run),
            Action::TakeObject {
                object,
                confirm,
                folder,
                dry_run,
            } => s.take(app, *object, *confirm, *folder, *dry_run),
            _ => Err("invalid_world_operation".into()),
        }
    }
}

fn checked_description(description: &str) -> Result<(), String> {
    // The LL viewer description editor reserves the pipe separator.
    if description.len() > 127 || description.contains('|') || description.chars().any(char::is_control) {
        Err("invalid_description".into())
    } else {
        Ok(())
    }
}

impl State {
    fn inspect(&mut self, app: &mut App, object: Uuid) -> Result<Step, String> {
        let idx = objects::readable(app, object)?;
        let q = &mut self.query;
        if q.began.is_none() {
            q.start(app, idx, true, true, true)?;
            return Ok(Step::Wait);
        }
        if (q.properties.is_none() || q.cost_tag.is_some() || q.physics_tag.is_some() || q.weights_tag.is_some())
            && q.elapsed() < Duration::from_secs(6)
        {
            return Ok(Step::Wait);
        }
        let mut result = details(app, object)?;
        if result["root"] != json!(q.root) {
            return Err("linkset_changed".into());
        }
        if let Some(p) = &q.properties {
            result["description"] = json!(p.description);
            result["name"] = json!(p.name);
        }
        result["properties_fresh"] = json!(q.properties.is_some());
        result["physics_materials_fresh"] = json!(q.physics.is_some());
        result["land_impact"] = json!(q.impact);
        result["linkset_weights"] = q.weights.take();
        Ok(Step::Finish(result))
    }

    fn patch(
        &mut self,
        app: &mut App,
        object: Uuid,
        faces: Option<&[Face]>,
        physics: Option<&Physics>,
        description: Option<&str>,
        dry: bool,
    ) -> Result<Step, String> {
        if let Some(sent) = self.sent {
            return self.verify(app, object, faces, physics, description, sent);
        }
        let idx = objects::editable(app, object)?;
        if faces.is_none() && physics.is_none() && description.is_none() {
            return Err("empty_object_patch".into());
        }
        if let Some(text) = description {
            checked_description(text)?;
        }
        let root = build::root_of(&app.world, idx);
        if let Some(p) = physics {
            p.validate(root == idx)?;
        }
        if physics.is_some_and(Physics::extra) {
            if self.query.began.is_none() {
                self.query.start(app, idx, false, true, false)?;
                return Ok(Step::Wait);
            }
            if self.query.physics_tag.is_some() && self.query.elapsed() < Duration::from_secs(6) {
                return Ok(Step::Wait);
            }
            if app.world.objects.get(root).is_none_or(|o| o.full_id != self.query.root) {
                return Err("linkset_changed".into());
            }
        }
        // Validate every component before the first write.
        let mut tool = faces.map(|f| faces::prepare(app, idx, f)).transpose()?;
        let cmd = physics.map(|p| p.command(app, idx, self.query.physics)).transpose()?;
        let o = app.world.objects.get(idx).ok_or("unknown_object")?;
        let desc = description.map(|s| BuildCmd::SetDescription {
            handle: o.key.region,
            local_ids: vec![o.key.local_id],
            description: s.to_owned(),
        });
        if dry {
            return Ok(Step::Finish(json!({"ok":true,"object":object,"dry_run":true,"submitted":false})));
        }
        self.sent = Some(Instant::now());
        self.query = Query::default();
        if let (Some(patches), Some(tool)) = (faces, &mut tool) {
            faces::apply(app, tool, patches);
        }
        for c in cmd.into_iter().chain(desc) {
            app.send(NetCommand::Build(c));
        }
        Ok(Step::Wait)
    }

    fn verify(
        &mut self,
        app: &mut App,
        object: Uuid,
        faces: Option<&[Face]>,
        physics: Option<&Physics>,
        description: Option<&str>,
        sent: Instant,
    ) -> Result<Step, String> {
        if sent.elapsed() < Duration::from_millis(750) {
            return Ok(Step::Wait);
        }
        let idx = objects::readable(app, object)?;
        if self.query.began.is_none() {
            self.query
                .start(app, idx, description.is_some(), physics.is_some_and(Physics::extra), false)?;
        }
        if (faces.is_some() || physics.is_some_and(Physics::flags)) && self.requested.is_none() {
            let o = app.world.objects.get(idx).ok_or("unknown_object")?;
            self.requested = Some(Instant::now());
            if app.demo {
                self.observed_faces = o.te.as_ref().map(|t| t.faces.clone());
                self.observed_flags = Some(o.update_flags);
            } else {
                app.mcp.queries.push(NetCommand::RequestObjects {
                    handle: o.key.region,
                    local_ids: vec![o.key.local_id],
                });
            }
        }
        if self.query.elapsed() < Duration::from_secs(8)
            && ((description.is_some() && self.query.properties.is_none())
                || self.query.physics_tag.is_some()
                || (faces.is_some() && self.observed_faces.is_none())
                || (physics.is_some_and(Physics::flags) && self.observed_flags.is_none()))
        {
            return Ok(Step::Wait);
        }
        let failed_faces: Vec<u8> = faces
            .unwrap_or_default()
            .iter()
            .filter(|f| {
                !self
                    .observed_faces
                    .as_ref()
                    .and_then(|list| list.get(usize::from(f.face)))
                    .is_some_and(|actual| f.matches(actual))
            })
            .map(|f| f.face)
            .collect();
        let physics_ok = physics.is_none_or(|p| p.matches(self.observed_flags, self.query.physics));
        let description_ok = description.is_none_or(|d| self.query.properties.as_ref().is_some_and(|p| p.description == d));
        let ok = failed_faces.is_empty() && physics_ok && description_ok;
        let mut result = json!({"ok":ok,"object":object,"submitted":true,"verified":ok,"failed_faces":failed_faces,
            "physics_verified":physics.map(|_|physics_ok),"description_verified":description.map(|_|description_ok),
            "verification":if app.demo{"demo"}else{"simulator_update"}});
        if !ok {
            result["error"] = json!("edit_unconfirmed_check_object");
        }
        Ok(Step::Finish(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allows_clearing_description_but_rejects_unrepresentable_input() {
        assert!(checked_description("").is_ok());
        for d in ["bad|text", "bad\ntext", &"a".repeat(128)] {
            assert!(checked_description(d).is_err());
        }
    }
    #[test]
    fn unrelated_cost_reply_and_partial_weights_are_never_reported_as_zero() {
        let mut q = Query {
            weights_tag: Some(24),
            ..Query::default()
        };
        let body = Ok(llsd_map! {"selected"=>llsd_map!{"physics"=>3.5}});
        q.response(14, &body);
        assert_eq!(q.weights_tag, Some(24));
        q.response(24, &body);
        assert_eq!(q.weights["physics"], json!(3.5));
        assert!(q.weights["server"].is_null());
    }
}
