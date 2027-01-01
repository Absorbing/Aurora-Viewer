//! Insert a stopped item first. Save directly to the object's script
//! capability so diagnostics and running status refer to the task item.
use super::{App, Step, Work, objects};
use crate::build::{BuildTool, contents};
use aurora_net::NetCommand;
use aurora_net::build::BuildCmd;
use aurora_net::scripts::{CompileTarget, MAX_SOURCE, ScriptOptions, ScriptSaved, ScriptTarget};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

// MCP accepts LSL source only. Native SLua and LSL running on the Luau VM
// have distinct source formats even when the simulator uses the same VM.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Runtime {
    Mono,
    Lsl2,
    LslLuau,
}

impl Runtime {
    pub(super) fn target(self) -> CompileTarget {
        match self {
            Self::Mono => CompileTarget::Mono,
            Self::Lsl2 => CompileTarget::Lsl2,
            Self::LslLuau => CompileTarget::LslLuau,
        }
    }
}

pub(super) fn target_name(target: CompileTarget) -> &'static str {
    match target {
        CompileTarget::LslLuau => "lsl_luau",
        other => other.name(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Control {
    Status,
    Start,
    Stop,
    Reset,
}

impl Control {
    fn expected(self) -> Option<bool> {
        match self {
            Self::Start => Some(true),
            Self::Stop => Some(false),
            Self::Status | Self::Reset => None,
        }
    }
}

fn confirmed(expected: Option<bool>, observed: Option<bool>) -> bool {
    observed.is_some_and(|running| expected.is_none_or(|goal| running == goal))
}

pub(super) struct Script {
    object: Uuid,
    name: String,
    source: String,
    watch: Option<(String, String)>,
    item: Option<Uuid>,
    stage: Stage,
    list_offset: Option<usize>,
    reading: bool,
    control: Option<Control>,
    compile: CompileTarget,
    running: bool,
    observed: Option<(bool, Option<CompileTarget>)>,
    file: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
}

// Read the scripts of a page of prims, never the agent's inventory or
// other people's attachments. A missing reply is not an empty prim.
pub(super) struct Search {
    object: Uuid,
    offset: usize,
    members: Vec<Uuid>,
    next: usize,
    pending: Vec<(usize, u64, Instant)>,
    missing: Vec<Uuid>,
    items: Vec<Value>,
}
impl Search {
    pub(super) fn new(object: Uuid, offset: usize) -> Self {
        Self {
            object,
            offset,
            members: Vec::new(),
            next: offset,
            pending: Vec::new(),
            missing: Vec::new(),
            items: Vec::new(),
        }
    }
    pub(super) fn poll(&mut self, app: &App) -> Result<Step, String> {
        let w = &app.world;
        if w.rlva.has("showinv") {
            return Err("inventory_query_refused".into());
        }
        let idx = objects::readable(app, self.object)?;
        let members: Vec<_> = crate::build::family(w, crate::build::root_of(w, idx))
            .into_iter()
            .filter_map(|i| w.objects.get(i))
            .filter(|o| !o.is_avatar())
            .map(|o| o.full_id)
            .collect();
        if self.members.is_empty() {
            if self.offset >= members.len() {
                return Err("invalid_prim_offset".into());
            }
            self.members = members;
        } else if members != self.members {
            return Err("linkset_changed".into());
        }
        let end = self.members.len().min(self.offset + 64);
        self.pending.retain(|&(index, generation, when)| {
            let id = self.members[index];
            if let Some(inv) = app
                .build
                .contents
                .objects
                .get(&id)
                .filter(|l| !l.loading && l.generation != generation)
            {
                for item in inv.items.iter().filter(|it| it.asset_type == contents::AT_LSL_TEXT) {
                    self.items.push(
                        json!({"object":id,"prim":objects::name(app,id),"link":if self.members.len()==1 {0}else{index+1},
                        "item":item.item_id,"name":item.name,"renameable":contents::item_renameable(w,item)}),
                    );
                }
                false
            } else if when.elapsed() > Duration::from_secs(4) {
                self.missing.push(id);
                false
            } else {
                true
            }
        });
        while self.next < end && self.pending.len() < 5 {
            let index = self.next;
            self.next += 1;
            let id = self.members[index];
            let Ok(i) = objects::readable(app, id) else {
                self.missing.push(id);
                continue;
            };
            if !app.build.contents_items_editable(w, i) {
                self.missing.push(id);
                continue;
            }
            let key = w.objects.get(i).ok_or("unknown_object")?.key;
            let generation = app.build.contents.objects.get(&id).map_or(0, |l| l.generation);
            self.pending.push((index, generation, Instant::now()));
            return Ok(Step::send(NetCommand::Build(BuildCmd::RequestTaskInventory {
                handle: key.region,
                local_id: key.local_id,
                object_id: id,
            })));
        }
        if !self.pending.is_empty() {
            return Ok(Step::Wait);
        }
        self.items.sort_by_key(|v| v["link"].as_u64());
        Ok(Step::Finish(
            json!({"ok":true,"object":self.object,"items":self.items,"total":self.items.len(),
            "checked":end-self.offset-self.missing.len(),"missing":self.missing,"complete":self.missing.is_empty() && end==self.members.len(),
            "next_offset":(end<self.members.len()).then_some(end),"prims":self.members.len()}),
        ))
    }
}

enum Stage {
    Start,
    Properties(Instant),
    Listing(u64, bool, Instant),
    Loading(Uuid, Instant),
    Loaded(Uuid, Result<String, String>),
    Inserted(Instant),
    Saving(Uuid),
    Saved(Result<ScriptSaved, String>),
    Sent(Instant),
    Running(Instant, Instant),
}

fn diagnostics(item: Uuid, saved: &ScriptSaved) -> Option<Value> {
    if saved.checked && saved.compiled && saved.errors.is_empty() {
        return None;
    }
    Some(json!({
        "ok":false, "item":item, "compiled":false, "checked":saved.checked, "errors":saved.errors,
        "error":if saved.checked { "compile_failed" } else { "compile_unconfirmed" }
    }))
}

impl Script {
    pub(super) fn new(object: Uuid, name: String, source: String, item: Option<Uuid>) -> Self {
        Self {
            object,
            name,
            source,
            item,
            stage: Stage::Start,
            list_offset: None,
            reading: false,
            control: None,
            compile: CompileTarget::Mono,
            running: true,
            observed: None,
            watch: None,
            file: None,
        }
    }

    pub(super) fn control(object: Uuid, item: Uuid, operation: Control) -> Self {
        Self {
            control: Some(operation),
            ..Self::new(object, String::new(), String::new(), Some(item))
        }
    }

    pub(super) fn options(mut self, compile: Option<Runtime>, running: Option<bool>) -> Self {
        self.compile = compile.unwrap_or(Runtime::Mono).target();
        self.running = running.unwrap_or(true);
        self
    }

    fn observe(&mut self, object: Uuid, item: Uuid, running: bool, compile: Option<CompileTarget>) {
        if matches!(self.stage, Stage::Running(..)) && self.object == object && self.item == Some(item) {
            self.observed = Some((running, compile));
        }
    }

    pub(super) fn input(
        app: &App,
        object: Uuid,
        name: String,
        source: Option<String>,
        path: Option<String>,
        item: Option<Uuid>,
        watch: bool,
    ) -> Self {
        let mut script = Self::new(object, name, String::new(), item);
        match (source, path) {
            (Some(text), None) if !watch => script.source = text,
            (None, Some(path)) => {
                let root = app.mcp.root.trim().to_owned();
                if watch {
                    script.watch = Some((root.clone(), path.clone()));
                }
                let (tx, rx) = std::sync::mpsc::channel();
                script.file = Some(rx);
                app.scene.jobs.execute(move || {
                    let _ = tx.send(super::folder::script_text(&root, &path));
                });
            }
            _ => {} // Empty source is rejected before any item is created.
        }
        script
    }

    pub(super) fn read(object: Uuid, item: Uuid) -> Self {
        Self {
            reading: true,
            ..Self::new(object, String::new(), String::new(), Some(item))
        }
    }

    pub(super) fn list(object: Uuid, offset: usize) -> Self {
        Self {
            list_offset: Some(offset),
            ..Self::new(object, String::new(), String::new(), None)
        }
    }

    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        let object = self.object;
        let read_only = self.reading || self.list_offset.is_some() || self.control == Some(Control::Status);
        if self.control.is_some() && app.world.rlva.has("showinv") {
            return Err("inventory_query_refused".into());
        }
        if self.watch.as_ref().is_some_and(|(root, _)| !app.mcp_watch_enabled(root)) {
            return Err("script_mapping_disabled".into());
        }
        let idx = if read_only {
            objects::readable(app, object)?
        } else {
            objects::editable(app, object)?
        };
        if let Some(rx) = &self.file {
            match rx.try_recv() {
                Ok(result) => {
                    self.source = result?;
                    self.file = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(Step::Wait),
                Err(_) => return Err("script_file_unavailable".into()),
            }
        }
        if self.reading && (app.world.rlva.has("viewscript") || app.world.rlva.has("showinv")) {
            return Err("script_read_denied".into());
        }
        if !read_only && (!app.world.rlva_can_save_script(object) || !app.build.contents_items_editable(&app.world, idx)) {
            return Err("script_edit_denied".into());
        }
        let o = app.world.objects.get(idx).ok_or("unknown_object")?;
        let (handle, local_id) = (o.key.region, o.key.local_id);
        let listing = app.build.contents.objects.get(&object);
        let generation = listing.map_or(0, |v| v.generation);
        let list = || {
            Step::send(NetCommand::Build(BuildCmd::RequestTaskInventory {
                handle,
                local_id,
                object_id: object,
            }))
        };
        let now = Instant::now();
        match &self.stage {
            Stage::Start if self.list_offset.is_some() || self.reading || self.control.is_some() => {
                self.stage = Stage::Listing(generation, false, now);
                Ok(list())
            }
            Stage::Properties(at) => {
                if app.build.props.get(&object).is_some_and(|p| p.full) {
                    self.stage = Stage::Listing(generation, false, now);
                    return Ok(list());
                }
                if at.elapsed() > Duration::from_secs(8) {
                    return Err("object_properties_unavailable".into());
                }
                Ok(Step::Wait)
            }
            Stage::Start => {
                if self.compile == CompileTarget::LslLuau && !app.world.main().is_some_and(|r| r.lua_scripts) {
                    return Err("lsl_luau_unavailable".into());
                }
                if self.name.trim().is_empty()
                    || self.name.len() > 63
                    || self.name.trim() != self.name
                    || !crate::text_validation::Policy::PrintableNoPipe.accepts(&self.name)
                    || self.source.trim().is_empty()
                    || self.source.len() > MAX_SOURCE
                    || self.source.contains('\0')
                {
                    return Err("invalid_script_name_or_source".into());
                }
                if self.item.is_none() && !app.build.props.get(&object).is_some_and(|p| p.full) {
                    self.stage = Stage::Properties(now);
                    for cmd in app.build.prim_properties_query(&app.world, o.key) {
                        app.send(cmd);
                    }
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Listing(generation, false, now);
                Ok(list())
            }
            Stage::Inserted(at) => {
                if at.elapsed() < Duration::from_millis(600) {
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Listing(generation, true, now);
                Ok(list())
            }
            Stage::Listing(previous, inserted, sent) => {
                let Some(inv) = listing.filter(|inv| !inv.loading && inv.generation != *previous) else {
                    return if sent.elapsed() > Duration::from_secs(10) {
                        Err("contents_unavailable".into())
                    } else {
                        Ok(Step::Wait)
                    };
                };
                if let Some(operation) = self.control {
                    let item = self.item.filter(|id| !id.is_nil()).ok_or("missing_task_item")?;
                    let target = ScriptTarget { object, item };
                    let it = inv
                        .items
                        .iter()
                        .find(|it| it.item_id == item && !it.is_folder && it.asset_type == contents::AT_LSL_TEXT)
                        .ok_or("task_script_not_found")?;
                    if !app.mcp_script_control_allowed(target, !read_only) {
                        return Err("script_control_denied".into());
                    }
                    if !read_only && app.script_watch.saving(target) {
                        return Err("script_save_pending".into());
                    }
                    self.name = it.name.clone();
                    let command = match operation {
                        Control::Status => {
                            self.stage = Stage::Running(now, now);
                            BuildCmd::GetScriptRunning {
                                handle,
                                object_id: object,
                                item_id: item,
                            }
                        }
                        Control::Start | Control::Stop => {
                            self.stage = Stage::Sent(now);
                            BuildCmd::SetScriptRunning {
                                handle,
                                object_id: object,
                                item_id: item,
                                running: operation == Control::Start,
                            }
                        }
                        Control::Reset => {
                            self.stage = Stage::Sent(now);
                            BuildCmd::ScriptReset {
                                handle,
                                object_id: object,
                                item_id: item,
                            }
                        }
                    };
                    return Ok(Step::send(NetCommand::Build(command)));
                }
                if self.reading {
                    let item = self.item.filter(|id| !id.is_nil()).ok_or("missing_task_item")?;
                    let target = ScriptTarget { object, item };
                    let request = Uuid::new_v4();
                    let cmd = app.mcp_load_script(target, request).ok_or("script_read_denied")?;
                    self.name = inv
                        .items
                        .iter()
                        .find(|it| it.item_id == item)
                        .ok_or("task_item_not_found")?
                        .name
                        .clone();
                    self.stage = Stage::Loading(request, now);
                    return Ok(Step::send(cmd));
                }
                if let Some(offset) = self.list_offset {
                    if app.world.rlva.has("showinv") {
                        return Err("inventory_query_refused".into());
                    }
                    let items: Vec<_> = inv
                        .items
                        .iter()
                        .skip(offset)
                        .take(50)
                        .map(|it| {
                            json!({"item":it.item_id,"name":it.name,"type":it.asset_type,
                            "next_owner":super::creator::permissions(it.next_owner_mask)})
                        })
                        .collect();
                    return Ok(Step::Finish(
                        json!({"ok":true,"object":object,"items":items,"total":inv.items.len()}),
                    ));
                }
                let mut matches = inv.items.iter().filter(|it| it.name == self.name);
                let found = matches.next();
                if matches.next().is_some() {
                    return Err("ambiguous_item_name".into());
                }
                if self.item.is_none() && !inserted {
                    if found.is_some() {
                        return Err("name_in_use_supply_task_item_id".into());
                    }
                    if !app.build.contents_editable(&app.world, idx) {
                        return Err("cannot_add_contents".into());
                    }
                    let item = BuildTool::new_task_item(
                        &app.world,
                        object,
                        contents::AT_LSL_TEXT,
                        contents::IT_LSL,
                        self.name.clone(),
                        String::new(),
                    );
                    self.stage = Stage::Inserted(now);
                    return Ok(Step::send(NetCommand::Build(BuildCmd::RezScript {
                        handle,
                        local_id,
                        enabled: false,
                        group_id: app.world.groups.active,
                        item: Box::new(item),
                    })));
                }
                let Some(it) = found else {
                    if *inserted {
                        self.stage = Stage::Inserted(now);
                        return Ok(Step::Wait);
                    }
                    return Err("task_item_not_found".into());
                };
                if it.asset_type != contents::AT_LSL_TEXT
                    || it.item_id.is_nil()
                    || self.item.is_some_and(|id| id != it.item_id)
                    || (*inserted && it.creator_id != app.world.agent_id)
                {
                    return Err("script_identity_mismatch".into());
                }
                let target = ScriptTarget { object, item: it.item_id };
                if app.script_watch.mapped(target) {
                    return Err("script_already_mapped".into());
                }
                if !app.mcp_can_save_script(target) {
                    return Err("script_not_editable_lsl".into());
                }
                let request = Uuid::new_v4();
                self.item = Some(target.item);
                self.stage = Stage::Saving(request);
                Ok(Step::send(NetCommand::SaveScript {
                    request,
                    target,
                    handle,
                    source: if self.watch.is_some() {
                        self.source.clone()
                    } else {
                        std::mem::take(&mut self.source)
                    },
                    options: ScriptOptions {
                        compile: self.compile,
                        running: self.running,
                        experience: Uuid::nil(),
                    },
                }))
            }
            Stage::Loading(_, start) => {
                if start.elapsed() > Duration::from_secs(20) {
                    return Err("script_load_timeout".into());
                }
                Ok(Step::Wait)
            }
            Stage::Loaded(request, result) => {
                let item = self.item.ok_or("missing_task_item")?;
                let target = ScriptTarget { object, item };
                app.mcp_load_script(target, *request).ok_or("script_read_denied")?;
                let source = result.as_ref().map_err(|_| "script_load_failed")?;
                Ok(Step::Finish(
                    json!({"ok":true,"object":object,"item":item,"name":self.name,"source":source}),
                ))
            }
            Stage::Saving(_) => Ok(Step::Wait),
            Stage::Saved(result) => {
                let item = self.item.ok_or("missing_task_item")?;
                let Ok(saved) = result else {
                    return Ok(Step::Finish(json!({"ok":false,"item":item,"error":"save_failed_check_contents"})));
                };
                if let Some(report) = diagnostics(item, saved) {
                    return Ok(Step::Finish(report));
                }
                if let Some((root, path)) = &self.watch {
                    if let Some(it) = app
                        .build
                        .contents
                        .objects
                        .get_mut(&object)
                        .and_then(|listing| listing.items.iter_mut().find(|it| it.item_id == item))
                    {
                        it.asset_id = saved.asset;
                    }
                    if let Err(reason) = app.watch_mcp_script(
                        ScriptTarget { object, item },
                        root.clone(),
                        path.clone(),
                        std::mem::take(&mut self.source),
                        self.compile,
                    ) {
                        return Ok(Step::Finish(
                            json!({"ok":false,"object":object,"item":item,"compiled":true,"watch":false,"error":reason}),
                        ));
                    }
                }
                self.stage = Stage::Running(now, now);
                Ok(Step::send(NetCommand::Build(BuildCmd::GetScriptRunning {
                    handle,
                    object_id: object,
                    item_id: item,
                })))
            }
            Stage::Sent(at) => {
                // The simulator gives reset no acknowledgement. Query running
                // separately and report exactly what that query establishes.
                if at.elapsed() < Duration::from_millis(200) {
                    return Ok(Step::Wait);
                }
                let item = self.item.ok_or("missing_task_item")?;
                self.stage = Stage::Running(now, now);
                Ok(Step::send(NetCommand::Build(BuildCmd::GetScriptRunning {
                    handle,
                    object_id: object,
                    item_id: item,
                })))
            }
            Stage::Running(start, last) => {
                let item = self.item.ok_or("missing_task_item")?;
                let state = self.observed;
                let running = state.map(|(running, _)| running);
                let expected = self.control.map_or(Some(self.running), Control::expected);
                let runtime = state.and_then(|(_, vm)| vm);
                let wrong_vm = self.control.is_none() && runtime.is_some_and(|vm| vm != self.compile);
                let ok = confirmed(expected, running) && !wrong_vm;
                if ok || start.elapsed() > Duration::from_secs(8) {
                    let mut reply = json!({"ok":ok,"object":object,"item":item,"name":self.name,
                        "running":running,"runtime":runtime.map(target_name),
                        "error":(!ok).then_some(if wrong_vm {"compile_target_mismatch"} else {"running_unconfirmed"})});
                    if let Some(operation) = self.control {
                        if ok && operation == Control::Stop {
                            app.script_watch.stopped(ScriptTarget { object, item });
                        }
                        reply["operation"] = json!(operation);
                        reply["submitted"] = json!(operation != Control::Status);
                        if operation == Control::Reset {
                            reply["reset_confirmed"] = json!(false);
                        }
                    } else {
                        reply["compile"] = json!(target_name(self.compile));
                        reply["runtime_verified"] = json!(runtime.map(|vm| vm == self.compile));
                        reply["compiled"] = json!(true);
                        reply["watch"] = json!(self.watch.is_some());
                        reply["errors"] = json!([]);
                    }
                    return Ok(Step::Finish(reply));
                }
                if last.elapsed() < Duration::from_secs(1) {
                    return Ok(Step::Wait);
                }
                self.stage = Stage::Running(*start, now);
                Ok(Step::send(NetCommand::Build(BuildCmd::GetScriptRunning {
                    handle,
                    object_id: object,
                    item_id: item,
                })))
            }
        }
    }
}

impl App {
    // The shared cache is also used by the script editor and the file watcher.
    // Wait for the live reply without deleting their last known running state.
    pub(in crate::app) fn mcp_running_reply(&mut self, object: Uuid, item: Uuid, running: bool, compile: Option<CompileTarget>) {
        if let Some(Work::Script(script)) = self.mcp.job.as_mut().map(|job| &mut job.work) {
            script.observe(object, item, running, compile);
        }
    }

    pub(in crate::app) fn mcp_source_reply(&mut self, request: Uuid, target: ScriptTarget, result: &Result<String, String>) -> bool {
        if let Some(Work::Script(script)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(script.stage, Stage::Loading(id, _) if id == request)
            && script.object == target.object
            && script.item == Some(target.item)
        {
            script.stage = Stage::Loaded(request, result.clone());
            return true;
        }
        false
    }

    pub(in crate::app) fn mcp_script_reply(&mut self, request: Uuid, target: ScriptTarget, result: &Result<ScriptSaved, String>) -> bool {
        if let Some(Work::Script(script)) = self.mcp.job.as_mut().map(|job| &mut job.work)
            && matches!(script.stage, Stage::Saving(id) if id == request)
            && script.object == target.object
            && script.item == Some(target.item)
        {
            script.stage = Stage::Saved(result.clone());
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_and_running_are_independent_and_default_to_running_mono() {
        let script = || Script::new(Uuid::nil(), String::new(), String::new(), None);
        let default = script().options(None, None);
        assert!(default.running);
        assert_eq!(default.compile, CompileTarget::Mono);
        for label in ["lsl2", "mono", "lsl_luau"] {
            let runtime = serde_json::from_value::<Runtime>(json!(label)).unwrap();
            let stopped = script().options(Some(runtime), Some(false));
            assert_eq!(target_name(stopped.compile), label);
            assert!(!stopped.running);
        }
        assert!(serde_json::from_value::<Runtime>(json!("luau")).is_err());
    }

    #[test]
    fn script_status_requires_a_fresh_reply_for_the_exact_task_item() {
        let (object, item) = (Uuid::new_v4(), Uuid::new_v4());
        let mut script = Script::control(object, item, Control::Status);
        script.observe(object, item, true, None);
        assert!(script.observed.is_none());
        let now = Instant::now();
        script.stage = Stage::Running(now, now);
        script.observe(Uuid::new_v4(), item, true, None);
        script.observe(object, Uuid::new_v4(), true, None);
        assert!(script.observed.is_none());
        script.observe(object, item, false, Some(CompileTarget::Lsl2));
        assert_eq!(script.observed, Some((false, Some(CompileTarget::Lsl2))));
    }

    #[test]
    fn control_verifies_the_requested_state_and_never_assumes_missing_replies() {
        for operation in [Control::Status, Control::Reset, Control::Start, Control::Stop] {
            assert!(!confirmed(operation.expected(), None));
            assert_eq!(confirmed(operation.expected(), Some(true)), operation != Control::Stop);
            assert_eq!(confirmed(operation.expected(), Some(false)), operation != Control::Start);
        }
    }

    #[test]
    fn saving_an_asset_does_not_imply_successful_compilation() {
        let item = Uuid::new_v4();
        let mut saved = ScriptSaved {
            asset: Uuid::new_v4(),
            compiled: false,
            checked: true,
            errors: vec!["(4, 2) syntax error".into()],
        };
        let report = diagnostics(item, &saved).unwrap();
        assert_eq!(report["item"], json!(item));
        assert_eq!(report["errors"][0], "(4, 2) syntax error");
        saved.compiled = true;
        saved.errors.clear();
        saved.checked = false;
        assert!(diagnostics(item, &saved).is_some());
        saved.checked = true;
        assert!(diagnostics(item, &saved).is_none());
    }
}
