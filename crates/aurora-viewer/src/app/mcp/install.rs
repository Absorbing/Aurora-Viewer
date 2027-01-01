//! A plan is a bounded, ordered queue of the same operations available to a paired client.
//! It never retries a write. Only an observed, matching rez can be edited automatically.
use super::{
    Action, App, Step, Surface, objects,
    operations::{Folder, Target, valid_name},
    reports::{Report, Row},
};
use crate::imports::mcp::Spec;
use glam::{Quat, Vec3};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub(super) name: String,
    #[serde(default)]
    max_cost: i32,
    #[serde(default)]
    rez_path: objects::RezPath,
    #[serde(default)]
    tolerance_mm: super::operations::Tolerance,
    folder: Option<Folder>,
    #[serde(default)]
    assets: Vec<Dependency>,
    packages: Vec<Package>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    key: String,
    spec: Spec,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    item: Option<Uuid>,
    mesh: Option<Spec>,
    object: Option<Uuid>,
    position: objects::Placement,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
    #[serde(default)]
    faces: Vec<Face>,
    #[serde(default)]
    scripts: Vec<Script>,
    #[serde(default)]
    remove: Vec<Cleanup>,
    #[serde(default)]
    sort: Vec<Uuid>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Face {
    face: u8,
    item: Option<Uuid>,
    asset: Option<String>,
    kind: Surface,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    name: String,
    source: Option<String>,
    path: Option<String>,
    setup_ms: Option<u64>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cleanup {
    item: Uuid,
    name: String,
}

enum Task {
    Dependency(String, Box<Spec>),
    Upload(Box<Spec>),
    Rez,
    Confirm,
    Place,
    Apply(Face),
    Insert(Script),
    Check,
    Remove(Cleanup),
    Sort,
    Finish,
    // Only inserted by the fixed offline Activity exercise below.
    Demo(fn(Uuid, Uuid, [f32; 3]) -> Action),
    DemoNote(Uuid, bool),
    Final,
}

pub(super) struct Run {
    pending_asset: Option<String>,
    resolved: HashMap<String, Uuid>,
    checkpoint: Option<(super::recovery::Save, Action)>,
    pub session: Uuid,
    pub region: Option<(u32, u32)>,
    pub report: Report,
    queue: VecDeque<(usize, Task)>,
    folder: Option<Folder>,
    setup: Vec<(usize, Cleanup)>,
    delay: Option<(String, u64)>,
    until: Instant,
    cap: i32,
}

impl Plan {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name)
            || !(1..=64).contains(&self.packages.len())
            || self.max_cost < 0
            || self.folder.as_ref().is_some_and(|d| !d.valid())
        {
            return Err("invalid_plan_name_size_folder_or_limit".into());
        }
        use crate::imports::mcp::Asset;
        let mut assets = HashMap::new();
        if self.assets.len() > 128
            || self
                .assets
                .iter()
                .any(|dep| !valid_name(&dep.key) || dep.spec.is_mesh() || assets.insert(dep.key.as_str(), dep.spec.kind()).is_some())
        {
            return Err("invalid_or_duplicate_dependency".into());
        }
        let mut used = HashSet::new();
        let mut roots = HashSet::new();
        for p in &self.packages {
            if !valid_name(&p.name)
                || [p.item.is_some(), p.mesh.is_some(), p.object.is_some()]
                    .into_iter()
                    .filter(|b| *b)
                    .count()
                    != 1
                || p.item.is_some_and(|id| id.is_nil())
                || p.object.is_some_and(|id| id.is_nil() || !roots.insert(id))
                || p.mesh.as_ref().is_some_and(|s| !s.is_mesh())
                || matches!(p.position,objects::Placement::Region(pos) if !Vec3::from_array(pos).is_finite())
                || p.rotation
                    .is_some_and(|r| !(1e-10..f32::MAX).contains(&Quat::from_array(r).length_squared()))
                || p.scale.is_some_and(|s| s.iter().any(|n| !n.is_finite() || *n <= 0.0))
                || p.scripts.len() > 16
                || p.remove.len() > 16
                || p.faces.len() > 64
                || p.sort.len() > 96
                || (!p.sort.is_empty() && self.folder.is_none())
            {
                return Err("invalid_package_source_or_geometry".into());
            }
            let mut slots = HashSet::new();
            for f in &p.faces {
                let kind = match f.kind {
                    Surface::Texture => Asset::Texture,
                    Surface::Material => Asset::Material,
                };
                if !slots.insert((f.face, kind as u8)) {
                    return Err("duplicate_face_layer".into());
                }
                match (&f.item, &f.asset) {
                    (Some(id), None) if !id.is_nil() => (),
                    (None, Some(key)) if assets.get(key.as_str()) == Some(&kind) => {
                        used.insert(key);
                    }
                    _ => return Err("missing_or_mismatched_face_dependency".into()),
                }
            }
            let mut names = HashSet::new();
            for s in &p.scripts {
                if !valid_name(&s.name)
                    || !names.insert(&s.name)
                    || s.path.is_some() == s.source.is_some()
                    || s.path.as_ref().is_some_and(|path| !super::folder::valid_script_path(path))
                    || s.source
                        .as_ref()
                        .is_some_and(|text| text.trim().is_empty() || text.contains('\0') || text.len() > aurora_net::scripts::MAX_SOURCE)
                    || s.setup_ms.is_some_and(|n| !(500..=60000).contains(&n))
                {
                    return Err("invalid_package_script".into());
                }
            }
            if p.remove
                .iter()
                .any(|s| !valid_name(&s.name) || s.item.is_nil() || !names.insert(&s.name))
            {
                return Err("invalid_cleanup_identity".into());
            }
        }
        if used.len() != assets.len() {
            return Err("unused_dependency".into());
        }
        Ok(())
    }
    pub fn start(self, app: &App, session: Uuid) -> Result<Run, String> {
        self.validate()?;
        // Reject obvious defects across the entire plan before the first paid action.
        for p in &self.packages {
            p.position.resolve(app)?;
            if p.scale
                .is_some_and(|v| app.world.prim_limits().clamp3(Vec3::from_array(v)) != Vec3::from_array(v))
            {
                return Err("invalid_scale".into());
            }
            if let Some(object) = p.object {
                let idx = objects::editable(app, object)?;
                if app.world.objects.get(idx).is_none_or(|o| o.parent_id != 0) {
                    return Err("expected_world_root".into());
                }
            }
            if (p.mesh.is_some() || !self.assets.is_empty() || p.scripts.iter().any(|s| s.path.is_some())) && app.mcp.root.trim().is_empty()
            {
                return Err("set_import_folder".into());
            }
            if let Some(id) = p.item {
                let it = app.world.inventory.items.get(&id).ok_or("unknown_object_item")?;
                if it.asset_type != 6 || !crate::build::contents_drop::copyable(it, app.world.agent_id) {
                    return Err("copyable_object_item_required".into());
                }
            }
            if p.sort
                .iter()
                .chain(p.faces.iter().filter_map(|f| f.item.as_ref()))
                .any(|id| !app.world.inventory.items.contains_key(id))
            {
                return Err("unknown_package_item".into());
            }
        }
        let mut queue = VecDeque::new();
        let mut report = Report::new(self.name, app.demo);
        report.rez_path = Some(
            if self
                .packages
                .iter()
                .any(|p| matches!(p.position, objects::Placement::Forward { .. }))
            {
                objects::RezPath::Vertical
            } else {
                self.rez_path
            },
        );
        report.tolerance_mm = Some(self.tolerance_mm);
        let mut assets: HashMap<_, _> = self.assets.into_iter().map(|d| (d.key, d.spec)).collect();
        for (i, p) in self.packages.into_iter().enumerate() {
            let mut add = |task| queue.push_back((i, task));
            for key in p.faces.iter().filter_map(|f| f.asset.as_ref()) {
                if let Some(spec) = assets.remove(key) {
                    add(Task::Dependency(key.clone(), Box::new(spec)));
                }
            }
            if let Some(mesh) = p.mesh {
                add(Task::Upload(Box::new(mesh)))
            }
            if p.object.is_none() {
                add(Task::Rez);
                add(Task::Confirm)
            }
            add(Task::Place);
            for face in p.faces {
                add(Task::Apply(face))
            }
            for script in p.scripts {
                add(Task::Insert(script))
            }
            add(Task::Check);
            for c in p.remove {
                add(Task::Remove(c))
            }
            if self.folder.is_some() {
                add(Task::Sort)
            }
            add(Task::Finish);
            let mut items = p.sort;
            if let Some(item) = p.item {
                items.push(item)
            }
            report.packages.push(Row {
                name: p.name,
                object: p.object,
                item: p.item,
                items,
                position: p.position.resolve(app)?.to_array(),
                rotation: p.rotation,
                scale: p.scale,
                ..Default::default()
            });
        }
        queue.push_back((report.packages.len() - 1, Task::Final));
        Ok(Run {
            pending_asset: None,
            resolved: HashMap::new(),
            checkpoint: None,
            session,
            region: app.world.main_origin(),
            report,
            queue,
            folder: self.folder,
            delay: None,
            setup: Vec::new(),
            until: Instant::now(),
            cap: self.max_cost,
        })
    }
}

fn uuid(value: &Value) -> Result<Uuid, String> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|v: &Uuid| !v.is_nil())
        .ok_or_else(|| "missing_result_id".to_owned())
}
impl Run {
    pub fn next(&mut self, app: &App) -> Result<Option<Action>, String> {
        if self.region != app.world.main_origin() || !app.mcp_ready() {
            return Err("world_changed_or_restricted".into());
        }
        if let Some((save, _)) = &self.checkpoint {
            if !save.ready()? {
                return Ok(None);
            }
            return Ok(self.checkpoint.take().map(|(_, action)| action));
        }
        if Instant::now() < self.until {
            return Ok(None);
        }
        let Some((i, task)) = self.queue.pop_front() else {
            return Err("empty_install_queue".into());
        };
        self.report.index = i;
        let row = &mut self.report.packages[i];
        let obj = || row.object.ok_or("missing_object");
        let item = || row.item.ok_or("missing_item");
        let action = match task {
            Task::Dependency(key, spec) => {
                self.pending_asset = Some(key);
                Action::Upload {
                    spec: *spec,
                    max_cost: Some(self.cap),
                }
            }
            Task::Upload(spec) => Action::Upload {
                spec: *spec,
                max_cost: Some(self.cap),
            },
            Task::Rez => Action::Rez {
                item: item()?,
                position: objects::Placement::Region(row.position),
                rez_path: self.report.rez_path.unwrap_or_default(),
            },
            Task::Confirm => Action::ConfirmRez {
                object: obj()?,
                item: item()?,
            },
            Task::Place => Action::Transform {
                object: obj()?,
                position: Some(row.position),
                rotation: row.rotation,
                scale: row.scale,
            },
            Task::Apply(f) => Action::Apply {
                object: obj()?,
                item: f
                    .item
                    .or_else(|| self.resolved.get(f.asset.as_ref()?).copied())
                    .ok_or("unresolved_face_dependency")?,
                face: f.face,
                kind: f.kind,
            },
            Task::Insert(s) => {
                self.delay = s.setup_ms.map(|ms| (s.name.clone(), ms));
                Action::Script {
                    object: obj()?,
                    name: s.name,
                    source: s.source,
                    path: s.path,
                    watch: false,
                    compile: None,
                    running: None,
                    item: None,
                }
            }
            Task::Check => Action::Verify {
                targets: vec![row.target()?],
                tolerance_mm: self.report.tolerance_mm.unwrap_or_default(),
            },
            Task::Remove(c) => Action::RemoveScript {
                object: obj()?,
                item: c.item,
                name: c.name,
            },
            Task::Sort => {
                row.items.sort_unstable();
                row.items.dedup();
                if row.items.is_empty() {
                    return Ok(None);
                }
                Action::Organize {
                    items: row.items.clone(),
                    folder: self.folder.clone().ok_or("missing_folder")?,
                }
            }
            Task::Finish => {
                row.done = true;
                return Ok(None);
            }
            Task::DemoNote(item, read) => {
                if !app.demo {
                    return Err("offline_only".into());
                }
                if read {
                    Action::ReadNotecard { object: obj()?, item }
                } else {
                    Action::WriteNotecard {
                        object: obj()?,
                        item: Some(item),
                        name: "Welcome".into(),
                        text: "Updated instructions".into(),
                    }
                }
            }
            Task::Demo(step) => {
                if !app.demo {
                    return Err("offline_only".into());
                }
                step(obj()?, *row.scripts.first().ok_or("missing_demo_script")?, row.position)
            }
            Task::Final => Action::Verify {
                targets: self.report.packages.iter().map(Row::target).collect::<Result<Vec<Target>, _>>()?,
                tolerance_mm: self.report.tolerance_mm.unwrap_or_default(),
            },
        };
        self.report.phase = action.label().into();
        if app.demo {
            return Ok(Some(action));
        }
        let save = super::recovery::Save::start(
            app,
            self.report.job,
            serde_json::json!({
                "kind":"install","phase":self.report.phase,"status":"pending_check_world","index":i,
                "packages":self.report.packages,"remaining_limit":self.cap,"tolerance_mm":self.report.tolerance_mm,
                "pending_asset":self.pending_asset
            }),
        )?;
        self.checkpoint = Some((save, action));
        Ok(None)
    }

    pub fn accept(&mut self, method: &str, result: &Value) -> Result<bool, String> {
        let i = self.report.index;
        let r = &mut self.report.packages[i];
        if method == "upload" {
            let held = result["reserved"].as_i64().unwrap_or(0) as i32;
            self.cap = self.cap.saturating_sub(held);
            r.reserved = r.reserved.saturating_add(held);
            if let Some(items) = result["items"].as_array() {
                r.items.extend(items.iter().filter_map(|it| uuid(it).ok()));
            }
        }
        if result["ok"] != true {
            if method != "burst" {
                self.report.detail = Some(result.clone());
            }
            return Err(result["error"].as_str().unwrap_or("step_failed").to_string());
        }
        if self.report.demo && method == "write_notecard" && result["created"] == true {
            let note = uuid(&result["item"])?;
            self.queue.push_front((i, Task::DemoNote(note, true)));
            self.queue.push_front((i, Task::DemoNote(note, false)));
        }
        if self.report.demo && method == "read_notecard" && result["text"] != "Updated instructions" {
            return Err("demo_notecard_readback_failed".into());
        }
        if self.report.demo && method == "burst" {
            let frames = result["frames"].as_array().ok_or("missing_burst")?;
            if frames.len() != 8
                || frames
                    .iter()
                    .any(|f| !f["png"].is_string() || !f["timestamp_ms"].is_i64() || !f["health"]["fps"].is_number())
            {
                return Err("invalid_burst".into());
            }
            for f in frames {
                log::info!(
                    "MCP demo frame {} requested {} health {}",
                    f["timestamp_ms"],
                    f["scheduled_ms"],
                    f["health"]
                );
            }
        }
        match method {
            "upload" => {
                let item = uuid(&result["item"])?;
                if let Some(key) = self.pending_asset.take() {
                    r.assets.insert(key.clone(), item);
                    self.resolved.insert(key, item);
                } else {
                    r.item = Some(item);
                }
            }
            "rez" => r.object = Some(uuid(&result["object"])?),
            "script" => {
                let item = uuid(&result["item"])?;
                r.scripts.push(item);
                if let Some((name, ms)) = self.delay.take() {
                    self.setup.push((i, Cleanup { item, name }));
                    self.until = Instant::now() + Duration::from_millis(ms);
                }
            }
            "remove_script" => r.removed.push(uuid(&result["removed"])?),
            "organize" => {
                let id = uuid(&result["folder"])?;
                self.folder = Some(Folder::existing(id));
                r.folder = Some(id);
                r.sorted = result["count"].as_u64().unwrap_or(0) as usize;
                self.report.folder = result["name"].as_str().map(str::to_string);
            }
            "apply" if result["verified"] == true => r.faces += 1,
            "apply" => return Err("material_unverified".into()),
            "verify" if self.queue.is_empty() => {
                let poses = result["objects"].as_array().ok_or("missing_final_check")?;
                if poses.len() != self.report.packages.len() {
                    return Err("missing_final_check".into());
                }
                for (row, pose) in self.report.packages.iter_mut().zip(poses) {
                    if Some(uuid(&pose["object"])?) != row.object {
                        return Err("object_changed".into());
                    }
                    row.land_impact = Some(pose["land_impact"].as_f64().ok_or("missing_cost")?);
                    row.observed = Some(pose.clone());
                }
                self.report.land_impact = Some(result["land_impact"].as_f64().ok_or("missing_cost")?);
                return Ok(true);
            }
            "verify" => {
                r.land_impact = result["land_impact"].as_f64();
                r.observed = result["objects"].get(0).cloned();
                for (n, cleanup) in self.setup.drain(..).rev() {
                    self.queue.push_front((n, Task::Remove(cleanup)))
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

pub(super) struct Confirm {
    pub object: Uuid,
    pub item: Uuid,
    pub asked: Option<Instant>,
}
impl Confirm {
    pub fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        let idx = objects::editable(app, self.object)?;
        let o = app.world.objects.get(idx).ok_or("unknown_object")?;
        if let Some(props) = app.build.props.get(&self.object).filter(|p| p.full) {
            if props.item_id != self.item || props.owner_id != app.world.agent_id || o.parent_id != 0 {
                return Err("rez_identity_unconfirmed_check_world".into());
            }
            return Ok(Step::Finish(json!({"ok":true,"object":self.object})));
        }
        if let Some(t) = self.asked {
            if t.elapsed() > Duration::from_secs(10) {
                return Err("rez_properties_unavailable".into());
            }
        } else {
            self.asked = Some(Instant::now());
            for cmd in app.build.prim_properties_query(&app.world, o.key) {
                app.send(cmd);
            }
        }
        Ok(Step::Wait)
    }
}

// Deterministic offline exercise of the same queue. It never starts a listener,
// approves a client, reads a manifest from disk or contacts a live region.
impl App {
    pub(super) fn mcp_demo_install(&mut self) {
        let Ok(mode) = std::env::var("AURORA_DEMO_MCP") else { return };
        if !self.demo || self.mcp.run.is_some() || self.mcp.job.is_some() || self.mcp.server.is_some() {
            return;
        }
        self.panels.mcp = true;
        if !matches!(mode.as_str(), "install" | "activity" | "build" | "creator") {
            return;
        }
        let item = Uuid::from_u128(8100);
        if !self.world.inventory.items.contains_key(&item) {
            crate::world::inventory::demo::seed(&mut self.world.inventory, self.world.agent_id);
        }
        let texture = Uuid::from_u128(8104);
        let p = self.world.agent.position;
        let pos = |x: f32| (p + Vec3::new(x, 3., 0.)).to_array();
        let plan = json!({"name":"Aurora Plaza","rez_path":"vertical","tolerance_mm":5,"folder":{"name":"Plaza inventory"},"packages":[
            {"name":"Information desk","item":item,"position":pos(-1.5),
             "scripts":[{"name":"Plaza setup","source":"default { state_entry() { } }","setup_ms":500}]},
            {"name":"Display stand","item":item,"position":pos(0.0),
             "faces":[{"face":0,"kind":"texture","item":texture}],"sort":[texture]},
            {"name":"Welcome board","item":item,"position":pos(1.5)}
        ]});
        if let Ok(plan) = serde_json::from_value(plan) {
            let session = Uuid::new_v4();
            if matches!(mode.as_str(), "build" | "creator") {
                self.mcp_build_action(
                    session,
                    Action::BeginBuild {
                        name: "Aurora Plaza".into(),
                    },
                );
                let job = self.mcp.live[&session].job;
                self.mcp_build_action(
                    session,
                    Action::UpdateBuild {
                        job,
                        message: "Placing three displays and testing the welcome board".into(),
                        progress: Some(15),
                    },
                );
            }
            let result = self.mcp_install(plan, session);
            if matches!(mode.as_str(), "activity" | "build" | "creator")
                && let Some(run) = self.mcp.run.as_mut()
            {
                if mode == "activity" {
                    self.mcp.tab = 2;
                }
                // The last package has a script whose UUID is known only after
                // insertion. Exercise the ordinary read, rename and readback paths.
                let before_finish = run.queue.len() - 2;
                if mode == "creator" {
                    let extra = [
                        Task::Demo(|object, _, _| Action::RenameObject {
                            object,
                            name: "Plaza sign".into(),
                        }),
                        Task::Demo(|object, _, _| Action::Inspect { object }),
                        Task::Demo(|object, _, _| Action::GetNextOwner {
                            object: Some(object),
                            item: None,
                        }),
                        Task::Demo(|object, _, _| Action::SetNextOwner {
                            object: Some(object),
                            item: None,
                            modify: true,
                            copy: true,
                            transfer: false,
                        }),
                        Task::Demo(|object, _, _| Action::PutContent {
                            object,
                            item: Uuid::from_u128(8104),
                        }),
                        Task::Demo(|object, _, _| Action::WriteNotecard {
                            object,
                            item: None,
                            name: "Welcome".into(),
                            text: "Instructions".into(),
                        }),
                        Task::Demo(|object, _, _| Action::TakeCopy {
                            object,
                            folder: Some(Uuid::from_u128(8000)),
                        }),
                        Task::Demo(|_, _, _| Action::Burst {
                            count: 8,
                            interval_ms: 300,
                            start_ms: Some(chrono::Utc::now().timestamp_millis() + 2000),
                            view: super::capture::View::default(),
                        }),
                    ];
                    for task in extra.into_iter().rev() {
                        run.queue.insert(before_finish, (2, task));
                    }
                }
                let steps = [
                    Task::Insert(Script {
                        name: "New Script".into(),
                        source: Some("default { state_entry() { } }".into()),
                        path: None,
                        setup_ms: None,
                    }),
                    Task::Demo(|object, _, _| Action::Inspect { object }),
                    Task::Demo(|object, _, _| Action::Touch { object }),
                    Task::Demo(|object, _, _| Action::Dialogs { object, history: None }),
                    Task::Demo(|object, _, _| Action::ScriptOutput { object, after_ms: None }),
                    Task::Demo(|_, _, target| Action::Screenshot {
                        eye: (Vec3::from_array(target) + Vec3::new(0., -4., 1.)).to_array(),
                        target,
                        width: Some(640),
                        height: Some(360),
                        fov_degrees: None,
                        midday: Some(true),
                        lod_factor: Some(3.),
                    }),
                    Task::Demo(|object, item, _| Action::ScriptSource { object, item }),
                    Task::Demo(|object, item, _| Action::RenameContent {
                        object,
                        item,
                        name: "New Script".into(),
                        new_name: "Display controller".into(),
                    }),
                    Task::Demo(|object, _, _| Action::Contents { object, offset: None }),
                    Task::Demo(|object, _, _| Action::FindScripts { object, offset: None }),
                ];
                for step in steps.into_iter().rev() {
                    run.queue.insert(before_finish, (2, step));
                }
            }
            log::info!("MCP offline exercise: {result}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_asset_keys_and_file_scripts_are_validated_before_dispatch() {
        let mut plan = json!({"name":"RC40","assets":[{"key":"paint","spec":{"kind":"material","path":"paint.gltf"}}],
            "packages":[{"name":"Cab","object":Uuid::new_v4(),"position":[1,2,3],
            "faces":[{"face":0,"kind":"material","asset":"paint"},{"face":1,"kind":"material","asset":"paint"}],
            "scripts":[{"name":"Drive","path":"scripts/Drive.lsl"}]}]});
        let valid = |v: &Value| serde_json::from_value::<Plan>(v.clone()).is_ok_and(|p| p.validate().is_ok());
        assert!(valid(&plan));
        for (pointer, bad) in [
            ("/assets/0/spec/kind", json!("texture")),
            ("/assets/0/key", json!("unused")),
            ("/packages/0/faces/0/asset", json!("unknown")),
            ("/packages/0/faces/0/face", json!(1)),
            ("/packages/0/scripts/0/path", json!("../Drive.lsl")),
        ] {
            let mut v = plan.clone();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(!valid(&v), "{pointer}");
        }
        plan["packages"][0]["scripts"][0]["source"] = json!("extra source");
        assert!(!valid(&plan));
    }

    #[test]
    fn plan_requires_one_source_and_explicit_cleanup_identity() {
        let obj = Uuid::new_v4();
        let mut p = json!({"name":"Bay A","object":obj,"position":[1,2,3]});
        let valid = |p: Value| serde_json::from_value::<Plan>(json!({"name":"Store","packages":[p]})).is_ok_and(|p| p.validate().is_ok());
        assert!(valid(p.clone()));
        p["item"] = json!(Uuid::new_v4());
        assert!(!valid(p.clone()));
        p["item"] = Value::Null;
        p["remove"] = json!([{"name":"Setup"}]);
        assert!(!valid(p.clone()));
        p["remove"] = json!([{"name":"Setup","item":Uuid::new_v4()}]);
        assert!(valid(p));
    }
}
