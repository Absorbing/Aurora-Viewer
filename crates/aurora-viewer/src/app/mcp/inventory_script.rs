//! Create a new inventory script. Only the server-confirmed item may become a watch target.
use super::{App, Step, Work, folder, operations::valid_name};
use aurora_net::{
    NetCommand,
    inventory::InvItem,
    scripts::{CompileTarget, ScriptSaved, ScriptTarget},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};
use uuid::Uuid;

pub(super) struct Import {
    root: String,
    path: String,
    name: String,
    watch: bool,
    compile: CompileTarget,
    load: Receiver<Result<String, String>>,
    original: String,
    pending: Option<(Uuid, Uuid)>,
    result: Option<Value>,
}

impl Import {
    pub(super) fn new(app: &App, path: String, name: Option<String>, watch: bool, compile: Option<super::scripts::Runtime>) -> Self {
        let root = app.mcp.root.trim().to_owned();
        let name = name.unwrap_or_else(|| {
            Path::new(&path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .trim()
                .to_owned()
        });
        let (tx, load) = mpsc::channel();
        if app.mcp_watch_enabled(&root) && crate::app::script_import::is_lsl(Path::new(&path)) && valid_name(&name) {
            let (base, file) = (root.clone(), path.clone());
            app.scene.jobs.execute(move || {
                let _ = tx.send(folder::script_text(&base, &file));
            });
        } else {
            let _ = tx.send(Err("invalid_or_restricted_lsl_import".into()));
        }
        Self {
            root,
            path,
            name,
            watch,
            compile: compile.map_or(CompileTarget::Mono, super::scripts::Runtime::target),
            load,
            original: String::new(),
            pending: None,
            result: None,
        }
    }
    pub(super) fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        if let Some(value) = self.result.take() {
            return Ok(Step::Finish(value));
        }
        if self.pending.is_some() {
            return Ok(Step::Wait);
        }
        let source = match self.load.try_recv() {
            Err(TryRecvError::Empty) => return Ok(Step::Wait),
            Err(_) => return Err("script_file_unavailable".into()),
            Ok(text) => text?,
        };
        if !app.mcp_watch_enabled(&self.root) {
            return Err("script_import_disabled".into());
        }
        let (parent, mut import) = app.inventory_script_options().ok_or("scripts_folder_unavailable")?;
        if self.compile == CompileTarget::LslLuau && !app.world.main().is_some_and(|r| r.lua_scripts) {
            return Err("lsl_luau_unavailable".into());
        }
        import.compile = self.compile;
        let request = Uuid::new_v4();
        self.pending = Some((request, parent));
        if self.watch {
            self.original = source.clone();
        }
        Ok(Step::send(NetCommand::CreateScriptItem {
            request,
            parent,
            name: self.name.clone(),
            description: String::new(),
            source,
            import: Some(import),
        }))
    }
}

impl App {
    fn pending_import(&mut self, request: Uuid) -> Option<&mut Import> {
        let Work::InventoryScript(task) = &mut self.mcp.job.as_mut()?.work else {
            return None;
        };
        task.pending.is_some_and(|(id, _)| id == request).then_some(task)
    }

    pub(in crate::app) fn mcp_import_failed(&mut self, request: Uuid, item: Uuid, reason: &str) -> bool {
        let Some(task) = self.pending_import(request) else { return false };
        task.result = Some(json!({"ok":false,"error":"script_import_failed","item":item,"detail":reason}));
        true
    }

    pub(in crate::app) fn mcp_imported_script(&mut self, request: Uuid, item: &InvItem, saved: &ScriptSaved) -> bool {
        let agent = self.world.agent_id;
        let Some(task) = self.pending_import(request) else { return false };
        if item.owner != agent || item.asset_type != 10 || item.id.is_nil() || task.pending != Some((request, item.parent)) {
            task.result = Some(super::error("script_identity_mismatch"));
            return true;
        }
        // Some grids confirm the inventory asset without running a compiler.
        let accepted = !saved.asset.is_nil() && saved.compiled && saved.errors.is_empty();
        let compile = task.compile;
        let mapping = (accepted && task.watch).then(|| (task.root.clone(), task.path.clone(), std::mem::take(&mut task.original)));
        let mut it = item.clone();
        if !saved.asset.is_nil() {
            it.asset_id = saved.asset;
        }
        self.world.inventory.add_items(vec![it]);
        let target = ScriptTarget {
            object: Uuid::nil(),
            item: item.id,
        };
        let mapped = mapping
            .map(|(root, path, original)| {
                if !self.mcp_watch_enabled(&root) {
                    return Err("script_mapping_disabled");
                }
                self.watch_mcp_script(target, root, path, original, compile)
            })
            .transpose();
        let error = if saved.asset.is_nil() {
            Some("script_save_unconfirmed")
        } else if !accepted {
            Some("compile_failed")
        } else {
            mapped.as_ref().err().copied()
        };
        if let Some(task) = self.pending_import(request) {
            task.result = Some(
                json!({"ok":error.is_none(),"error":error,"item":item.id,"name":item.name,"folder":item.parent,
                "compile":super::scripts::target_name(compile),"compiled":saved.checked && accepted,"checked":saved.checked,"errors":saved.errors,"watch":matches!(mapped,Ok(Some(())))}),
            );
        }
        true
    }
}
