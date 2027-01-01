//! Local MCP control of a running viewer. The viewer alone decides which
//! calls may write, checks permissions at dispatch and owns the upload budget.
mod activity;
mod capture;
mod controls;
mod creator;
mod events;
pub(super) mod folder;
mod hud;
mod install;
mod interact;
mod interactive;
mod inventory_script;
mod journal;
mod manifest;
mod materials;
mod objects;
mod operations;
mod panel;
mod recovery;
mod replace;
mod reports;
mod scripts;
mod shape;
mod uploads;
mod wardrobe;
mod wearable;
mod wire;
mod world_edit;
mod worn;

use super::{App, Screen};
use crate::imports::mcp::Spec;
use aurora_net::NetCommand;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Surface {
    Texture,
    Material,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Wearable {
        item: Uuid,
    },
    EditWearable {
        item: Uuid,
        name: String,
        tint: Option<[f32; 3]>,
        #[serde(default)]
        textures: Vec<wearable::Texture>,
        #[serde(default)]
        dry_run: bool,
    },
    TakeObject {
        object: Uuid,
        confirm: Uuid,
        folder: Option<Uuid>,
        #[serde(default)]
        dry_run: bool,
    },
    HudGesture {
        object: Uuid,
        face: u32,
        points: Vec<[f32; 2]>,
        duration_ms: u32,
        #[serde(default)]
        dry_run: bool,
    },
    VerifyTransform {
        object: Uuid,
        position: Option<[f32; 3]>,
        scale: Option<[f32; 3]>,
        rotation: Option<[f32; 4]>,
        tolerance_mm: Option<operations::Tolerance>,
    },
    ScriptControl {
        object: Uuid,
        item: Uuid,
        operation: scripts::Control,
    },
    Wait {
        object: Uuid,
        event: events::Event,
        after_ms: Option<u64>,
        timeout_ms: Option<u32>,
        text: Option<String>,
    },
    Drive {
        steps: Vec<controls::Segment>,
        #[serde(default)]
        shots_ms: Vec<u32>,
        #[serde(default)]
        view: capture::View,
    },
    Views {
        object: Option<Uuid>,
        #[serde(default)]
        angles: Vec<f32>,
        distance: Option<f32>,
        elevation: Option<f32>,
        offset: Option<[f32; 3]>,
        #[serde(default)]
        view: capture::View,
        wait_ready_ms: Option<u32>,
    },
    ObjectDetails {
        object: Uuid,
    },
    EditObject {
        object: Uuid,
        faces: Option<Vec<world_edit::Face>>,
        physics: Option<world_edit::Physics>,
        description: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    Duplicate {
        object: Uuid,
        offset: [f32; 3],
        #[serde(default)]
        dry_run: bool,
    },
    Unlink {
        object: Uuid,
        root: Uuid,
        #[serde(default)]
        dry_run: bool,
    },
    CreatePrim {
        kind: String,
        position: [f32; 3],
        scale: [f32; 3],
        #[serde(default)]
        dry_run: bool,
    },
    TextReply {
        object: Uuid,
        dialog: u64,
        text: String,
    },
    Connect,
    Recovery {
        job: Option<Uuid>,
    },
    Controls {
        keys: Vec<String>,
        duration_ms: u32,
    },
    HudElements {
        offset: Option<usize>,
    },
    ImportScript {
        compile: Option<scripts::Runtime>,
        path: String,
        name: Option<String>,
        #[serde(default)]
        watch: bool,
    },
    ScriptMappings,
    UnmapScript {
        object: Option<Uuid>,
        item: Uuid,
    },
    SaveManifest {
        plan: Value,
    },
    Manifests {
        id: Option<Uuid>,
    },
    HudScreenshot,
    HudClick {
        x: f32,
        y: f32,
        expected: Option<Uuid>,
        #[serde(default)]
        dry_run: bool,
    },
    Status {
        directory: Option<String>,
        offset: Option<u32>,
    },
    Folders {
        query: Option<String>,
        offset: Option<usize>,
    },
    Organize {
        items: Vec<Uuid>,
        folder: operations::Folder,
    },
    Verify {
        targets: Vec<operations::Target>,
        #[serde(default)]
        tolerance_mm: operations::Tolerance,
    },
    RemoveScript {
        object: Uuid,
        item: Uuid,
        name: String,
    },
    BeginBuild {
        name: String,
    },
    UpdateBuild {
        job: Uuid,
        message: String,
        progress: Option<u8>,
    },
    FinishBuild {
        job: Uuid,
        summary: String,
        status: Option<interactive::Outcome>,
    },
    Install {
        plan: Box<install::Plan>,
    },
    Report {
        job: Option<Uuid>,
    },
    Cancel {
        job: Uuid,
    },
    ConfirmRez {
        object: Uuid,
        item: Uuid,
    },
    Contents {
        object: Uuid,
        offset: Option<usize>,
    },
    PutContent {
        object: Uuid,
        item: Uuid,
    },
    ReadNotecard {
        object: Uuid,
        item: Uuid,
    },
    WriteNotecard {
        object: Uuid,
        name: String,
        item: Option<Uuid>,
        text: String,
    },
    GetNextOwner {
        object: Option<Uuid>,
        item: Option<Uuid>,
    },
    SetNextOwner {
        object: Option<Uuid>,
        item: Option<Uuid>,
        copy: bool,
        modify: bool,
        transfer: bool,
    },
    RenameObject {
        object: Uuid,
        name: String,
    },
    TakeCopy {
        object: Uuid,
        folder: Option<Uuid>,
    },
    ScriptErrors {
        object: Uuid,
    },
    ScriptOutput {
        object: Uuid,
        after_ms: Option<u64>,
    },
    FindScripts {
        object: Uuid,
        offset: Option<usize>,
    },
    ScriptSource {
        object: Uuid,
        item: Uuid,
    },
    RenameContent {
        object: Uuid,
        item: Uuid,
        name: String,
        new_name: String,
    },
    Touch {
        object: Uuid,
    },
    Sit {
        object: Uuid,
    },
    Stand {
        object: Uuid,
    },
    Chat {
        channel: i32,
        message: String,
    },
    Dialogs {
        object: Uuid,
        history: Option<bool>,
    },
    DialogReply {
        object: Uuid,
        dialog: u64,
        index: usize,
        label: String,
    },
    Nearby {
        radius: Option<f32>,
        offset: Option<usize>,
    },
    Worn {
        offset: Option<usize>,
    },
    AttachmentPoints,
    Wear {
        item: Uuid,
        point: Option<u8>,
        #[serde(default)]
        dry_run: bool,
    },
    Unwear {
        item: Uuid,
        #[serde(default)]
        dry_run: bool,
    },
    MoveLayer {
        item: Uuid,
        index: usize,
        #[serde(default)]
        dry_run: bool,
    },
    Shape,
    AdjustShape {
        item: Uuid,
        changes: Vec<shape::Slider>,
        name: String,
        #[serde(default)]
        dry_run: bool,
    },
    RestoreShape {
        item: Uuid,
        backup_item: Uuid,
        #[serde(default)]
        dry_run: bool,
    },
    Inventory {
        query: Option<String>,
        kind: Option<String>,
        offset: Option<usize>,
    },
    Upload {
        spec: Spec,
        max_cost: Option<i32>,
    },
    Inspect {
        object: Uuid,
    },
    VerifyMaterial {
        object: Uuid,
        item: Uuid,
        face: u8,
        kind: Surface,
    },
    ReplaceMesh {
        object: Uuid,
        replacement: Uuid,
        face_mapping: Option<Vec<u8>>,
        dry_run: Option<bool>,
        tolerance_mm: Option<operations::Tolerance>,
        preserve_appearance: Option<bool>,
        preserve_contents: Option<bool>,
    },
    Apply {
        object: Uuid,
        item: Uuid,
        face: u8,
        kind: Surface,
    },
    Rez {
        item: Uuid,
        position: objects::Placement,
        #[serde(default)]
        rez_path: objects::RezPath,
    },
    Transform {
        object: Uuid,
        position: Option<[f32; 3]>,
        rotation: Option<[f32; 4]>,
        scale: Option<[f32; 3]>,
    },
    Link {
        objects: Vec<Uuid>,
    },
    Script {
        compile: Option<scripts::Runtime>,
        running: Option<bool>,
        object: Uuid,
        name: String,
        source: Option<String>,
        path: Option<String>,
        #[serde(default)]
        watch: bool,
        item: Option<Uuid>,
    },
    Burst {
        count: u32,
        interval_ms: u32,
        start_ms: Option<i64>,
        view: capture::View,
    },
    Screenshot {
        eye: [f32; 3],
        target: [f32; 3],
        width: Option<u32>,
        height: Option<u32>,
        fov_degrees: Option<f32>,
        midday: Option<bool>,
        lod_factor: Option<f32>,
    },
}

impl Action {
    fn label(&self) -> &'static str {
        match self {
            Self::ScriptControl { .. } => "script_control",
            Self::Wait { .. } => "wait",
            Self::Drive { .. } => "drive",
            Self::Views { .. } => "views",
            Self::ObjectDetails { .. } => "object_details",
            Self::EditObject { .. } => "edit_object",
            Self::Duplicate { .. } => "duplicate",
            Self::Unlink { .. } => "unlink",
            Self::CreatePrim { .. } => "create_prim",
            Self::TextReply { .. } => "text_reply",
            Self::TakeObject { .. } => "take_object",
            Self::HudGesture { .. } => "hud_gesture",
            Self::VerifyTransform { .. } => "verify_transform",
            Self::Wearable { .. } => "wearable",
            Self::EditWearable { .. } => "edit_wearable",
            Self::Connect => "connect",
            Self::Recovery { .. } => "recovery",
            Self::Controls { .. } => "controls",
            Self::HudElements { .. } => "hud_elements",
            Self::ImportScript { .. } => "import_script",
            Self::ScriptMappings => "script_mappings",
            Self::UnmapScript { .. } => "unmap_script",
            Self::SaveManifest { .. } => "save_manifest",
            Self::Manifests { .. } => "manifests",
            Self::HudScreenshot => "hud_screenshot",
            Self::HudClick { .. } => "hud_click",
            Self::Status { .. } => "status",
            Self::Folders { .. } => "folders",
            Self::Organize { .. } => "organize",
            Self::Verify { .. } => "verify",
            Self::RemoveScript { .. } => "remove_script",
            Self::BeginBuild { .. } => "begin_build",
            Self::UpdateBuild { .. } => "update_build",
            Self::FinishBuild { .. } => "finish_build",
            Self::Install { .. } => "install",
            Self::Report { .. } => "report",
            Self::Cancel { .. } => "cancel",
            Self::ConfirmRez { .. } => "confirm_rez",
            Self::Contents { .. } => "contents",
            Self::PutContent { .. } => "put_content",
            Self::ReadNotecard { .. } => "read_notecard",
            Self::WriteNotecard { .. } => "write_notecard",
            Self::GetNextOwner { .. } => "get_next_owner",
            Self::SetNextOwner { .. } => "set_next_owner",
            Self::RenameObject { .. } => "rename_object",
            Self::TakeCopy { .. } => "take_copy",
            Self::ScriptErrors { .. } => "script_errors",
            Self::ScriptOutput { .. } => "script_output",
            Self::ScriptSource { .. } => "script_source",
            Self::FindScripts { .. } => "find_scripts",
            Self::RenameContent { .. } => "rename_content",
            Self::Touch { .. } => "touch",
            Self::Sit { .. } => "sit",
            Self::Stand { .. } => "stand",
            Self::Chat { .. } => "chat",
            Self::Dialogs { .. } => "dialogs",
            Self::DialogReply { .. } => "dialog_reply",
            Self::Nearby { .. } => "nearby",
            Self::Worn { .. } => "worn",
            Self::AttachmentPoints => "attachment_points",
            Self::Wear { .. } => "wear",
            Self::Unwear { .. } => "unwear",
            Self::MoveLayer { .. } => "move_layer",
            Self::Shape => "shape",
            Self::AdjustShape { .. } => "adjust_shape",
            Self::RestoreShape { .. } => "restore_shape",
            Self::Inventory { .. } => "inventory",
            Self::Upload { max_cost: None, .. } => "quote",
            Self::Upload { .. } => "upload",
            Self::Inspect { .. } => "inspect",
            Self::Apply { .. } => "apply",
            Self::VerifyMaterial { .. } => "verify_material",
            Self::ReplaceMesh { .. } => "replace_mesh",
            Self::Rez { .. } => "rez",
            Self::Transform { .. } => "transform",
            Self::Link { .. } => "link",
            Self::Script { .. } => "script",
            Self::Screenshot { .. } => "screenshot",
            Self::Burst { .. } => "burst",
        }
    }
}

pub(super) struct Panel {
    server: Option<wire::Server>,
    port: u16,
    root: String,
    folder_account: Option<Uuid>,
    limit: i32,
    remaining: i32,
    failed: bool,
    started: std::time::SystemTime,
    agent: Uuid,
    clients: Vec<Uuid>,
    fps_target: u32,
    journal: journal::Journal,
    pause: bool,
    drive: Option<controls::Drive>,
    control_access: bool,
    hud_access: bool,
    outfit_access: bool,
    shape_access: bool,
    pairing: Option<(Uuid, Instant)>,
    job: Option<Box<Job>>,
    queries: Vec<NetCommand>,
    preview: Option<Box<capture::Preview>>,
    history: VecDeque<activity::Entry>,
    live: std::collections::HashMap<Uuid, reports::Report>,
    pictures: VecDeque<(Uuid, Instant, egui::TextureHandle)>,
    run: Option<install::Run>,
    archive: reports::Archive,
    tab: usize,
    selected: Option<Uuid>,
    demo_opened: bool,
    picker: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            server: None,
            port: 48762,
            root: String::new(),
            folder_account: None,
            limit: 0,
            remaining: 0,
            failed: false,
            started: std::time::SystemTime::now(),
            agent: Uuid::nil(),
            clients: Vec::new(),
            fps_target: 30,
            journal: Default::default(),
            pause: false,
            drive: None,
            control_access: false,
            hud_access: false,
            outfit_access: false,
            shape_access: false,
            pairing: None,
            job: None,
            queries: Vec::new(),
            preview: None,
            history: VecDeque::new(),
            live: Default::default(),
            pictures: VecDeque::new(),
            run: None,
            archive: Default::default(),
            tab: 0,
            selected: None,
            demo_opened: false,
            picker: None,
        }
    }
}

struct Job {
    session: Uuid,
    reply: Option<wire::Reply>,
    method: &'static str,
    activity: activity::Entry,
    region: Option<(u32, u32)>,
    began: Instant,
    wait_free: Option<Duration>,
    work: Work,
}

enum Work {
    Wearable(Box<wearable::Change>),
    Gesture(Box<hud::Gesture>),
    Readback(Box<operations::Readback>),
    Drive(Box<controls::Trial>),
    Views(Box<capture::Views>),
    Wait(Box<events::Wait>),
    WorldEdit(Box<world_edit::Edit>),
    Worn(usize),
    AttachmentPoints,
    Wardrobe(Box<wardrobe::Change>),
    Shape(Box<shape::Change>),
    Creator(Box<creator::Change>),
    Sort(Box<operations::Sort>),
    ContentsChange(operations::ContentsChange),
    Verify(operations::Verify),
    Confirm(install::Confirm),
    Import(Box<uploads::Import>),
    InventoryScript(Box<inventory_script::Import>),
    Manifest(Box<manifest::Request>),
    Script(scripts::Script),
    Search(Box<scripts::Search>),
    Object(Box<objects::Edit>),
    Capture(capture::Photo),
    Hud(hud::Photo),
    Recovery(recovery::Query, Option<Uuid>),
    Burst(Box<capture::Burst>),
}

enum Step {
    Wait,
    Send(Box<NetCommand>),
    Finish(Value),
}

impl Step {
    fn send(cmd: NetCommand) -> Self {
        Self::Send(Box::new(cmd))
    }
}

fn error(code: &str) -> Value {
    json!({"ok":false,"error":code})
}

fn code(session: Uuid) -> String {
    session.simple().to_string()[..8].to_owned()
}

impl Panel {
    fn stop(&mut self) {
        self.journal.disconnect();
        self.drive = None;
        self.control_access = false;
        self.hud_access = false;
        self.outfit_access = false;
        self.shape_access = false;
        self.server = None;
        self.clients.clear();
        self.pairing = None;
        self.agent = Uuid::nil();
        self.pictures.clear();
        if let Some(preview) = self.preview.take() {
            preview.unavailable("stopped");
        }
        if let Some(reply) = self.job.take().and_then(|job| job.reply) {
            let _ = reply.tx.send(error("stopped_check_world_and_inventory"));
        }
    }

    fn authorize(&mut self, session: Uuid, connect: bool) -> Option<Value> {
        if self.clients.contains(&session) {
            return connect.then(|| json!({"ok":true,"paired":true}));
        }
        if !connect {
            return Some(error("pair_in_viewer_first"));
        }
        if self.clients.len() >= 8 || self.pairing.is_some_and(|(other, _)| other != session) {
            return Some(error("pairing_busy"));
        }
        self.pairing = Some((session, Instant::now()));
        self.tab = 0;
        Some(json!({"ok":true,"pending":true}))
    }
}

impl App {
    fn mcp_ready(&self) -> bool {
        matches!(self.screen, Screen::World)
            && self.camera.initialized()
            && !self.world.teleporting
            && self.tp_overlay.is_none()
            && !self.exit_prompt.quitting()
            && !self.world.rlva.second_camera_blocked()
            && !self.world.rlva.camera_view_held()
            && !self.world.rlva.has("showloc")
            && !self.world.rlva_has_locked_hud()
            && self.vr_camera.is_none()
    }

    pub(super) fn mcp_watch_enabled(&self, root: &str) -> bool {
        self.mcp_ready()
            && self.mcp.server.is_some()
            && self.mcp.agent == self.world.agent_id
            && !self.mcp.clients.is_empty()
            && !root.is_empty()
            && self.mcp.root.trim() == root
            && !self.world.rlva.has("showinv")
            && !self.world.rlva.has("viewscript")
    }

    pub(super) fn mcp_watch_editable(&self, object: Uuid) -> bool {
        self.mcp.job.is_none() && self.mcp.run.is_none() && (object.is_nil() || objects::editable(self, object).is_ok())
    }

    fn mcp_stop(&mut self) {
        self.script_watch.stop_mcp();
        self.mcp_interrupt_builds();
        self.mcp_finish_run(Some("cancelled".into()));
        if let Some(mut job) = self.mcp.job.take() {
            if let Work::Gesture(g) = &mut job.work {
                g.release(self);
            }
            if let Work::Object(edit) = &mut job.work {
                edit.release(self);
            }
            self.mcp.job = Some(job);
        }
        self.mcp.stop();
    }

    pub(super) fn mcp_outfit_answered(&mut self, request: Uuid, ok: bool) {
        if let Some(Work::Wardrobe(change)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            change.answered(request, ok);
        }
    }

    pub(super) fn mcp_tick(&mut self) {
        if self.demo && !self.mcp.demo_opened && self.frame_count >= 350 && self.mcp_ready() {
            self.mcp.demo_opened = true;
            self.mcp_demo_install();
        }
        self.mcp_archive();
        if self.mcp.server.is_none() && self.mcp.run.is_none() {
            return;
        }
        if (self.mcp.server.is_some() && self.world.agent_id != self.mcp.agent) || self.exit_prompt.quitting() {
            self.mcp_stop();
            return;
        }
        self.mcp_preview_tick();
        if self.mcp.server.is_some() && self.mcp_ready() && !self.mcp.clients.is_empty() {
            self.mcp.journal.observe(&self.world, self.mcp.started);
        }
        if self.mcp.pairing.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(90)) {
            self.mcp.pairing = None;
        }
        if let Some(server) = &self.mcp.server {
            match server.calls.try_recv() {
                Ok(call) => self.mcp_call(call),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.mcp_stop(),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.mcp.job.is_none()
            && let Some(mut run) = self.mcp.run.take()
        {
            let next = run.next(self);
            let session = run.session;
            self.mcp.run = Some(run);
            match next {
                Ok(Some(action)) => self.mcp_begin(action, session, None),
                Ok(None) => return,
                Err(reason) => {
                    self.mcp_finish_run(Some(reason));
                    return;
                }
            }
        }
        let Some(mut job) = self.mcp.job.take() else { return };
        let mut remaining = self.mcp.remaining;
        let step = if !self.mcp_ready() || job.region != self.world.main_origin() {
            Step::Finish(error("world_changed_or_restricted"))
        } else if let Some(limit) = job.wait_free
            && job
                .activity
                .targets
                .iter()
                .any(|id| objects::editable(self, *id).err().as_deref() == Some("user_editing_linkset"))
        {
            if job.began.elapsed() < limit {
                Step::Wait
            } else {
                Step::Finish(error("user_editing_linkset"))
            }
        } else if job.began.elapsed() > Duration::from_secs(110) {
            Step::Finish(error("timed_out_check_inventory_and_world"))
        } else {
            // Only wait before dispatch. A partially sent change is never replayed.
            let free = job.wait_free.take();
            match &mut job.work {
                Work::Worn(offset) => worn::list(self, *offset),
                Work::AttachmentPoints => worn::points(self),
                Work::Wardrobe(change) => change.poll(self),
                Work::Wearable(change) => change.poll(self),
                Work::Shape(change) => change.poll(self),
                Work::Verify(v) => v.poll(self),
                Work::Confirm(v) => v.poll(self),
                Work::ContentsChange(v) => v.poll(self),
                Work::Sort(v) => v.poll(self),
                Work::Import(task) => task.poll(self, &mut remaining),
                Work::Object(edit) => edit.poll(self, job.session),
                Work::Creator(change) => change.poll(self),
                Work::InventoryScript(import) => import.poll(self),
                Work::Manifest(request) => request.poll(self),
                Work::Script(script) => script.poll(self),
                Work::Search(search) => search.poll(self),
                Work::Capture(photo) => photo.poll(self),
                Work::Hud(photo) => photo.poll(self),
                Work::Recovery(query, id) => query.poll(self, *id),
                Work::Burst(burst) => burst.poll(self),
                Work::Drive(trial) => trial.poll(self, job.session),
                Work::Views(views) => views.poll(self),
                Work::Wait(wait) => wait.poll(self, job.session),
                Work::WorldEdit(edit) => edit.poll(self),
                Work::Readback(check) => check.poll(self),
                Work::Gesture(g) => g.poll(self),
            }
            .unwrap_or_else(|reason| {
                if matches!(reason.as_str(), "user_editing" | "outfit_busy") && free.is_some_and(|limit| job.began.elapsed() < limit) {
                    job.wait_free = free;
                    Step::Wait
                } else {
                    Step::Finish(error(&reason))
                }
            })
        };
        self.mcp.remaining = remaining;
        match step {
            Step::Finish(mut result) => {
                if let Work::Import(task) = &job.work {
                    task.finish(self, &mut result);
                }
                if let Work::Gesture(g) = &mut job.work {
                    g.release(self);
                }
                if let Work::Object(edit) = &mut job.work {
                    edit.release(self);
                }
                result["demo"] = json!(self.demo);
                result["remaining"] = json!(remaining);
                job.activity.finish(self, &result);
                self.mcp.record(job.session, &job.activity, &mut result);
                if let Work::Capture(photo) = &mut job.work {
                    self.mcp.picture(&result, &result, photo);
                }
                if let Work::Drive(trial) = &mut job.work {
                    trial.record(&mut self.mcp, &result);
                }
                if let Work::Views(views) = &mut job.work {
                    views.record(&mut self.mcp, &result);
                }
                if let Work::Burst(burst) = &mut job.work {
                    burst.record(&mut self.mcp, &result);
                }
                self.mcp.history.push_front(job.activity);
                self.mcp.history.truncate(100);
                if let Some(reply) = job.reply {
                    self.mcp_answer(reply, result);
                } else if let Some(run) = self.mcp.run.as_mut() {
                    match run.accept(job.method, &result) {
                        Ok(true) => self.mcp_finish_run(None),
                        Err(reason) => self.mcp_finish_run(Some(reason)),
                        Ok(false) => {}
                    }
                }
            }
            Step::Wait => {
                self.mcp.job = Some(job);
                // The offline simulator can reply synchronously. Install the job first.
                for cmd in std::mem::take(&mut self.mcp.queries) {
                    self.send(cmd);
                }
                self.mcp_flush_link();
            }
            Step::Send(cmd) => {
                // Demo can deliver the matching reply before send returns.
                self.mcp.job = Some(job);
                self.send(*cmd);
            }
        }
    }

    fn mcp_call(&mut self, call: wire::Call) {
        let wire::Call {
            received,
            session,
            key,
            action,
            wait_until_free_ms,
            reply,
        } = call;
        if received.elapsed() > Duration::from_secs(10) {
            let _ = reply.tx.send(error("stale_call"));
            return;
        }
        let connect = matches!(action, Action::Connect);
        if !self.mcp.clients.contains(&session) && self.mcp.clients.len() < 8 && self.mcp.journal.resume(session, key) {
            self.mcp.clients.push(session);
        }
        if let Some(answer) = self.mcp.authorize(session, connect) {
            if answer["pending"] == true {
                self.mcp.journal.pending(session, key);
            }
            if answer["paired"] == true {
                self.mcp_answer(reply, answer);
            } else {
                let _ = reply.tx.send(answer);
            }
            return;
        }
        let ready = self.mcp_ready();
        let busy = self.mcp.job.is_some() || self.mcp.run.is_some();
        if matches!(
            action,
            Action::BeginBuild { .. } | Action::UpdateBuild { .. } | Action::FinishBuild { .. }
        ) {
            let result = if !ready || self.world.rlva.has("showinv") {
                error("not_ready_or_restricted")
            } else {
                self.mcp_build_action(session, action)
            };
            self.mcp_answer(reply, result);
            return;
        }
        if matches!(action, Action::Status { .. }) {
            let folder = self.mcp.root.trim();
            self.mcp_answer(
                reply,
                json!({
                    "ok":true, "demo":self.demo, "ready":ready, "busy":busy,
 "account":ready.then_some(self.mcp.agent), "region_origin":ready.then(||self.world.main_origin()), "bridge_api":4,"job":self.mcp.run.as_ref().map(|r|r.report.job),
                    "active_build":self.mcp.live.get(&session).filter(|_|ready && !self.world.rlva.has("showinv")).map(reports::Report::brief),
                    "limit":self.mcp.limit, "remaining":self.mcp.remaining, "uploads":!folder.is_empty(),
                    "remembered":self.mcp.journal.trusted(session),"background_fps_target":self.mcp.fps_target,"hud_access":self.mcp.hud_access,
                "control_access": self.mcp.control_access, "outfit_access":self.mcp.outfit_access, "shape_access":self.mcp.shape_access,
                    "import_folder":(!folder.is_empty()).then_some(folder),
                    "position":ready.then(|| self.world.agent.position.to_array())
                }),
            );
            return;
        }
        if let Action::Cancel { job } = action {
            if self.mcp.live.get(&session).is_some_and(|r| r.job == job) {
                let result = self.mcp_close_build(session, job, interactive::Outcome::Cancelled, String::new());
                self.mcp_answer(reply, result);
                return;
            }
            if self.mcp.run.as_ref().is_some_and(|r| r.session == session && r.report.job == job) {
                self.mcp_cancel();
                self.mcp_answer(reply, json!({"ok":true,"cancelled":job,"check_world":true}));
            } else {
                self.mcp_answer(reply, error("unknown_job_or_wrong_session"));
            }
            return;
        }
        if let Action::Report { job } = action {
            self.mcp_answer(
                reply,
                if ready && !self.world.rlva.has("showinv") {
                    self.mcp.report(job)
                } else {
                    error("not_ready_or_restricted")
                },
            );
            return;
        }
        if busy && matches!(&action, Action::Controls { keys, .. } if keys.is_empty()) {
            let result = controls::release(self, session).unwrap_or_else(|reason| error(&reason));
            self.mcp_answer(reply, result);
            return;
        }
        if !ready
            || busy
            || (self.mcp.preview.is_some()
                && matches!(
                    action,
                    Action::Screenshot { .. } | Action::Burst { .. } | Action::Drive { .. } | Action::Views { .. }
                ))
        {
            let mut result = error(if ready { "busy" } else { "not_ready_or_restricted" });
            if ready && self.mcp.live.contains_key(&session) {
                let activity = activity::Entry::begin(self, &action, session);
                self.mcp.record(session, &activity, &mut result);
            }
            self.mcp_answer(reply, result);
            return;
        }
        if matches!(action, Action::ScriptMappings | Action::UnmapScript { .. }) {
            let activity = activity::Entry::begin(self, &action, session);
            let mut result = if self.world.rlva.has("showinv") || self.world.rlva.has("viewscript") {
                error("restricted")
            } else if let Action::UnmapScript { object, item } = action {
                if self.script_watch.unmap_mcp(aurora_net::scripts::ScriptTarget {
                    object: object.unwrap_or_default(),
                    item,
                }) {
                    json!({"ok":true, "item":item})
                } else {
                    error("unknown_script_mapping")
                }
            } else {
                json!({"ok":true,"mappings":self.script_watch.mcp_status()})
            };
            self.mcp.record(session, &activity, &mut result);
            self.mcp_answer(reply, result);
            return;
        }
        if matches!(action, Action::Install { .. }) {
            let activity = activity::Entry::begin(self, &action, session);
            let Action::Install { plan } = action else { unreachable!() };
            let mut result = self.mcp_install(*plan, session);
            self.mcp.record(session, &activity, &mut result);
            self.mcp_answer(reply, result);
            return;
        }
        let wait = match &action {
            Action::ScriptControl {
                operation: scripts::Control::Status,
                ..
            } => None,
            Action::Script { .. }
            | Action::RenameContent { .. }
            | Action::RemoveScript { .. }
            | Action::Link { .. }
            | Action::Transform { .. }
            | Action::ReplaceMesh { .. }
            | Action::Apply { .. }
            | Action::Touch { .. }
            | Action::Sit { .. }
            | Action::Stand { .. }
            | Action::DialogReply { .. }
            | Action::PutContent { .. }
            | Action::WriteNotecard { .. }
            | Action::SetNextOwner { .. }
            | Action::RenameObject { .. }
            | Action::Wear { .. }
            | Action::Unwear { .. }
            | Action::MoveLayer { .. }
            | Action::AdjustShape { .. }
            | Action::RestoreShape { .. }
            | Action::EditWearable { .. }
            | Action::TakeObject { .. }
            | Action::HudGesture { .. }
            | Action::ScriptControl { .. }
            | Action::TextReply { .. }
            | Action::EditObject { .. }
            | Action::Duplicate { .. }
            | Action::Unlink { .. }
            | Action::TakeCopy { .. } => wait_until_free_ms,
            _ => None,
        };
        self.mcp_begin(action, session, Some(reply));
        if let Some(job) = self.mcp.job.as_mut() {
            job.wait_free = wait.map(|ms| Duration::from_millis(ms.into()));
        }
    }
    fn mcp_cancel(&mut self) {
        if self.mcp.run.is_some() {
            self.mcp.job = None;
            self.mcp_finish_run(Some("cancelled".into()));
        }
    }
    fn mcp_install(&mut self, plan: install::Plan, session: Uuid) -> Value {
        match plan.start(self, session) {
            Err(reason) => error(&reason),
            Ok(run) => {
                let id = run.report.job;
                self.mcp.run = Some(run);
                self.mcp.selected = Some(self.mcp.live.get(&session).map_or(id, |r| r.job));
                if self.mcp.pairing.is_none() {
                    self.mcp.tab = 1;
                }
                json!({"ok":true,"job":id,"status":"running"})
            }
        }
    }
    fn mcp_begin(&mut self, action: Action, session: Uuid, reply: Option<wire::Reply>) {
        let method = action.label();
        let activity = activity::Entry::begin(self, &action, session);
        let work = match action {
            Action::Drive { steps, shots_ms, view } => Work::Drive(Box::new(controls::Trial::new(steps, shots_ms, view))),
            Action::Views { .. } => Work::Views(Box::new(capture::Views::new(action))),
            Action::ScriptControl { object, item, operation } => Work::Script(scripts::Script::control(object, item, operation)),
            Action::Wait {
                object,
                event,
                after_ms,
                timeout_ms,
                text,
            } => Work::Wait(Box::new(events::Wait::new(object, event, after_ms, timeout_ms, text))),
            Action::HudGesture {
                object,
                face,
                points,
                duration_ms,
                dry_run,
            } => Work::Gesture(Box::new(hud::Gesture::new(object, face, points, duration_ms, dry_run))),
            Action::VerifyTransform {
                object,
                position,
                rotation,
                scale,
                tolerance_mm,
            } => Work::Readback(Box::new(operations::Readback::new(
                operations::Target {
                    object,
                    position,
                    rotation,
                    scale,
                },
                tolerance_mm,
            ))),
            a @ (Action::TakeObject { .. }
            | Action::ObjectDetails { .. }
            | Action::EditObject { .. }
            | Action::Duplicate { .. }
            | Action::Unlink { .. }
            | Action::CreatePrim { .. }) => Work::WorldEdit(Box::new(world_edit::Edit::new(a))),
            Action::Wearable { .. } | Action::EditWearable { .. } => Work::Wearable(Box::new(wearable::Change::new(action))),
            Action::Worn { offset } => Work::Worn(offset.unwrap_or(0)),
            Action::AttachmentPoints => Work::AttachmentPoints,
            Action::Wear { .. } | Action::Unwear { .. } | Action::MoveLayer { .. } => {
                Work::Wardrobe(Box::new(wardrobe::Change::new(action)))
            }
            Action::Shape | Action::AdjustShape { .. } | Action::RestoreShape { .. } => Work::Shape(Box::new(shape::Change::new(action))),
            Action::SaveManifest { plan } => Work::Manifest(Box::new(manifest::Request::save(plan))),
            Action::Manifests { id } => Work::Manifest(Box::new(manifest::Request::read(id))),
            Action::ImportScript {
                path,
                name,
                watch,
                compile,
            } => Work::InventoryScript(Box::new(inventory_script::Import::new(self, path, name, watch, compile))),
            Action::PutContent { .. }
            | Action::ReadNotecard { .. }
            | Action::WriteNotecard { .. }
            | Action::GetNextOwner { .. }
            | Action::SetNextOwner { .. }
            | Action::RenameObject { .. }
            | Action::TakeCopy { .. } => Work::Creator(Box::new(creator::Change::new(action))),
            Action::Verify { targets, tolerance_mm } => Work::Verify(operations::Verify::new(targets, tolerance_mm)),
            Action::FindScripts { object, offset } => Work::Search(Box::new(scripts::Search::new(object, offset.unwrap_or(0)))),
            Action::Organize { items, folder } => Work::Sort(Box::new(operations::Sort::new(items, folder))),
            Action::RemoveScript { object, item, name } => Work::ContentsChange(operations::ContentsChange::new(object, item, name, None)),
            Action::RenameContent {
                object,
                item,
                name,
                new_name,
            } => Work::ContentsChange(operations::ContentsChange::new(object, item, name, Some(new_name))),
            Action::ConfirmRez { object, item } => Work::Confirm(install::Confirm { object, item, asked: None }),
            Action::Upload { spec, max_cost } => {
                if self.mcp.root.trim().is_empty() || max_cost.is_some_and(|n| n < 0) {
                    let reason = "set_import_folder_and_nonnegative_limit";
                    let mut result = error(reason);
                    self.mcp.record(session, &activity, &mut result);
                    if let Some(reply) = reply {
                        self.mcp_answer(reply, result);
                    } else {
                        self.mcp_finish_run(Some(reason.into()));
                    }
                    return;
                }
                Work::Import(Box::new(uploads::Import::new(self, spec, max_cost)))
            }
            Action::Contents { object, offset } => Work::Script(scripts::Script::list(object, offset.unwrap_or(0))),
            Action::ScriptSource { object, item } => Work::Script(scripts::Script::read(object, item)),
            Action::Script {
                compile,
                running,
                object,
                name,
                source,
                path,
                item,
                watch,
            } => Work::Script(scripts::Script::input(self, object, name, source, path, item, watch).options(compile, running)),
            Action::Burst {
                count,
                interval_ms,
                start_ms,
                view,
            } => Work::Burst(Box::new(capture::Burst::new(self, count, interval_ms, start_ms, view))),
            Action::HudScreenshot => Work::Hud(hud::Photo::default()),
            Action::Recovery { job } => Work::Recovery(Default::default(), job),
            Action::Screenshot {
                eye,
                target,
                width,
                height,
                fov_degrees,
                midday,
                lod_factor,
            } => Work::Capture(capture::Photo::new(
                eye,
                target,
                width,
                height,
                fov_degrees,
                midday.unwrap_or(false),
                lod_factor,
            )),
            other => Work::Object(Box::new(objects::Edit::new(other))),
        };
        self.mcp.job = Some(Box::new(Job {
            session,
            reply,
            method,
            activity,
            work,
            region: self.world.main_origin(),
            began: Instant::now(),
            wait_free: None,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_connection_cannot_approve_itself_or_replace_the_pending_code() {
        let mut panel = Panel::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(panel.authorize(a, false).is_some());
        assert_eq!(panel.authorize(a, true).unwrap()["pending"], true);
        assert_eq!(panel.authorize(b, true).unwrap()["ok"], false);
        assert_eq!(panel.pairing.unwrap().0, a);
        panel.clients.push(a);
        assert!(panel.authorize(a, false).is_none());
        assert!(panel.authorize(b, false).is_some());
        assert!(!panel.outfit_access && !panel.shape_access);
        panel.outfit_access = true;
        panel.shape_access = true;
        panel.stop();
        assert!(!panel.outfit_access && !panel.shape_access);
        assert!(panel.authorize(a, false).is_some());
    }

    #[test]
    fn no_unknown_actions_or_arguments() {
        assert!(serde_json::from_str::<Action>(r#"{"type":"delete"}"#).is_err());
        assert!(serde_json::from_str::<Action>(r#"{"type":"nearby","extra":1}"#).is_err());
    }
}
