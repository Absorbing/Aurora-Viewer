//! Session-only, one-way mappings from an explicitly selected file to an
//! acknowledged script item. Never search by name or write the file back.
use super::{App, Screen, mcp};
use crate::{
    ui::scripts::{Action, FileWatch, ImportOutput, ImportProcessor},
    world::notice_topics::Topic,
};
use aurora_i18n::tr;
use aurora_net::scripts::{CompileTarget, MAX_SOURCE, ScriptOptions, ScriptSaved, ScriptTarget};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const INTERVAL: Duration = Duration::from_millis(750);
const SAVE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_WATCHES: usize = 32;

#[derive(Clone)]
enum File {
    Local(PathBuf),
    Mcp { root: String, relative: String },
}

impl File {
    /// Worker only. Check the path and size again on every read, including
    /// after editors replace files atomically.
    fn read(&self) -> Result<String, String> {
        match self {
            Self::Mcp { root, relative } => mcp::folder::script_text(root, relative),
            Self::Local(path) => read_local(path),
        }
    }
}

/// Shared by the Import queue and its watcher. The caller pins the canonical
/// path when the file is selected, so a later directory link cannot redirect it.
pub(super) fn read_local(path: &Path) -> Result<String, String> {
    let invalid = || "invalid_script_file".to_owned();
    if !super::script_import::is_lsl(path) || !path.is_file() || path.canonicalize().ok().as_deref() != Some(path) {
        return Err(invalid());
    }
    let mut source = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take((MAX_SOURCE + 4) as u64).read_to_string(&mut source))
        .map_err(|_| invalid())?;
    if source.starts_with('\u{feff}') {
        source.remove(0);
    }
    if source.len() > MAX_SOURCE || source.trim().is_empty() || source.contains('\0') {
        return Err(invalid());
    }
    Ok(source)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Watching,
    Waiting,
    Invalid,
    Processing,
    Saving,
    Saved,
    Unchecked,
    Failed,
}

impl State {
    fn code(self) -> &'static str {
        match self {
            Self::Watching => "watching",
            Self::Waiting => "waiting",
            Self::Invalid => "file_error",
            Self::Processing => "processing",
            Self::Saving => "saving",
            Self::Saved => "compiled",
            Self::Unchecked => "saved_unchecked",
            Self::Failed => "compile_failed",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Watching => tr!("script-watch-active"),
            Self::Waiting => tr!("script-watch-waiting"),
            Self::Invalid => tr!("lsl-import-invalid"),
            Self::Processing => tr!("script-preproc-processing"),
            Self::Saving => tr!("script-saving"),
            Self::Saved => tr!("script-saved"),
            Self::Unchecked => tr!("script-saved-not-compiled"),
            Self::Failed => tr!("script-compile-failed"),
        }
    }
}

struct Mapping {
    id: Uuid,
    agent: Uuid,
    asset: Uuid,
    file: File,
    compile: CompileTarget,
    resume_after_failure: bool,
    preprocess: bool,
    processing: Option<ImportProcessor>,
    processed: Option<ImportOutput>,
    baseline: String,
    candidate: Option<String>,
    state: State,
    errors: Vec<String>,
}

impl Mapping {
    fn new(agent: Uuid, asset: Uuid, file: File, baseline: String, compile: CompileTarget, preprocess: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            agent,
            asset,
            file,
            compile,
            resume_after_failure: false,
            preprocess,
            processing: None,
            processed: None,
            baseline,
            candidate: None,
            state: State::Watching,
            errors: Vec::new(),
        }
    }

    /// Require two matching full reads. A timestamp bump, transient empty
    /// file or a write reverted before it settles must not save anything.
    fn changed(&mut self, result: Result<String, String>) -> Option<String> {
        let source = match result {
            Ok(source) => source,
            Err(reason) => {
                self.state = State::Invalid;
                self.candidate = None;
                self.processed = None;
                self.errors = vec![reason];
                return None;
            }
        };
        if matches!(self.state, State::Waiting | State::Invalid) {
            self.state = State::Watching;
            self.errors.clear();
        }
        if source == self.baseline {
            self.candidate = None;
            self.processed = None;
            return None;
        }
        if self.candidate.as_ref() != Some(&source) {
            self.processed = None;
            self.candidate = Some(source);
            return None;
        }
        self.candidate.take()
    }
}

type Scan = Vec<(ScriptTarget, Uuid, Result<String, String>)>;

#[derive(Default)]
pub(super) struct Watches {
    links: HashMap<ScriptTarget, Mapping>,
    // In-flight acknowledgements still belong to the normal save path
    // after the user unmaps a file. No new save can overtake them.
    pending: HashMap<ScriptTarget, (Uuid, Instant)>,
    scan: Option<crossbeam_channel::Receiver<Scan>>,
    next: Option<Instant>,
}

impl Watches {
    // An explicit Stop supersedes the remembered intent to restart the
    // script automatically when a failed compilation is corrected.
    pub(super) fn stopped(&mut self, target: ScriptTarget) {
        if let Some(mapping) = self.links.get_mut(&target) {
            mapping.resume_after_failure = false;
        }
    }

    pub(super) fn mapped(&self, target: ScriptTarget) -> bool {
        self.links.contains_key(&target) || self.saving(target)
    }

    pub(super) fn saving(&self, target: ScriptTarget) -> bool {
        self.pending.contains_key(&target)
    }

    pub(super) fn unmap(&mut self, target: ScriptTarget) {
        self.links.remove(&target);
    }

    pub(super) fn unmap_mcp(&mut self, target: ScriptTarget) -> bool {
        if self.links.get(&target).is_none_or(|entry| matches!(entry.file, File::Local(_))) {
            return false;
        }
        self.unmap(target);
        true
    }

    pub(super) fn stop_mcp(&mut self) {
        self.links.retain(|_, entry| matches!(entry.file, File::Local(_)));
    }

    pub(super) fn mcp_status(&self) -> Value {
        let mut rows = self.links.iter().collect::<Vec<_>>();
        rows.sort_by_key(|(target, _)| (target.object, target.item));
        Value::Array(
            rows.into_iter()
                .filter_map(|(target, entry)| {
                    let File::Mcp { relative, .. } = &entry.file else { return None };
                    Some(json!({
                        "object": target.object, "item": target.item, "path": relative,
                        "state": entry.state.code(), "errors": entry.errors,
                    }))
                })
                .collect(),
        )
    }

    pub(super) fn editor_status(&self, target: ScriptTarget) -> Option<FileWatch> {
        let entry = self.links.get(&target)?;
        Some(FileWatch {
            file: match &entry.file {
                File::Local(path) => path.to_string_lossy().into_owned(),
                File::Mcp { relative, .. } => relative.clone(),
            },
            status: entry.state.label().to_owned(),
            warning: matches!(entry.state, State::Invalid | State::Waiting | State::Failed),
        })
    }
}

impl App {
    pub(super) fn watch_imported_script(
        &mut self,
        target: ScriptTarget,
        path: PathBuf,
        original: String,
        compile: CompileTarget,
        preprocess: bool,
    ) {
        if self
            .map_script_file(target, File::Local(path), original, compile, preprocess)
            .is_err()
        {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
        }
    }

    pub(super) fn watch_mcp_script(
        &mut self,
        target: ScriptTarget,
        root: String,
        relative: String,
        original: String,
        compile: CompileTarget,
    ) -> Result<(), &'static str> {
        if !self.mcp_watch_enabled(&root) {
            return Err("script_watch_disabled");
        }
        self.map_script_file(target, File::Mcp { root, relative }, original, compile, false)
    }

    fn map_script_file(
        &mut self,
        target: ScriptTarget,
        file: File,
        original: String,
        compile: CompileTarget,
        preprocess: bool,
    ) -> Result<(), &'static str> {
        if self.script_watch.mapped(target) {
            return Err("script_already_mapped");
        }
        if self.script_watch.links.len() >= MAX_WATCHES {
            return Err("script_watch_limit");
        }
        let (asset, _) = self.watched_script_revision(target).ok_or("script_not_editable_lsl")?;
        if target.item.is_nil() || asset.is_nil() || self.world.agent_id.is_nil() || compile == CompileTarget::Luau {
            return Err("script_watch_unconfirmed");
        }
        let entry = Mapping::new(self.world.agent_id, asset, file, original, compile, preprocess);
        self.script_watch.links.insert(target, entry);
        Ok(())
    }

    fn watch_enabled(&self, entry: &Mapping) -> bool {
        entry.agent == self.world.agent_id
            && !self.world.rlva.has("showinv")
            && !self.world.rlva.has("viewscript")
            && !self.world.teleporting
            && match &entry.file {
                File::Mcp { root, .. } => self.mcp_watch_enabled(root),
                File::Local(_) => true,
            }
    }

    fn watch_can_save(&self, target: ScriptTarget, entry: &Mapping) -> bool {
        self.watch_enabled(entry)
            && self.world.rlva_can_save_script(target.object)
            && if target.object.is_nil() {
                self.demo || self.world.inventory_writable()
            } else {
                self.mcp_watch_editable(target.object)
                    && self
                        .world
                        .objects
                        .index_of_uuid(&target.object)
                        .is_some_and(|idx| self.build.contents_items_editable(&self.world, idx))
            }
            && self
                .script_editors
                .documents
                .iter()
                .filter(|e| e.target == target)
                .all(|e| e.accepts_file_update())
    }

    pub(super) fn script_watch_tick(&mut self) {
        if (self.script_watch.links.is_empty() && self.script_watch.pending.is_empty())
            || !matches!(self.screen, Screen::World)
            || self.exit_prompt.quitting()
        {
            return;
        }
        let now = Instant::now();
        if let Some((&target, &(request, _))) = self
            .script_watch
            .pending
            .iter()
            .find(|(_, (_, start))| start.elapsed() > SAVE_TIMEOUT)
        {
            self.script_saved(request, target, Err(tr!("script-save-unconfirmed").into()));
        }
        let processing = self
            .script_watch
            .links
            .iter()
            .filter_map(|(&target, e)| e.processing.is_some().then_some(target))
            .collect::<Vec<_>>();
        for target in processing {
            self.poll_watched_preprocessor(target);
        }
        if let Some(scan) = &self.script_watch.scan {
            let samples = match scan.try_recv() {
                Ok(samples) => samples,
                Err(crossbeam_channel::TryRecvError::Disconnected) => Vec::new(),
                Err(crossbeam_channel::TryRecvError::Empty) => return,
            };
            self.script_watch.scan = None;
            for (target, id, sample) in samples {
                if let Some(entry) = self.script_watch.links.get_mut(&target).filter(|entry| entry.id == id)
                    && let Some(source) = entry.changed(sample)
                {
                    let processed = entry.processed.take();
                    self.update_watched_script(target, source, processed);
                }
            }
        }
        if self.script_watch.next.is_some_and(|at| at > now) {
            return;
        }
        self.script_watch.next = Some(now + INTERVAL);
        let mut files = Vec::new();
        let mut paused = Vec::new();
        for (&target, entry) in &self.script_watch.links {
            if self.script_watch.saving(target) || entry.processing.is_some() {
                continue;
            }
            if self.watch_enabled(entry) {
                files.push((target, entry.id, entry.file.clone()));
            } else {
                paused.push(target);
            }
        }
        for target in paused {
            if let Some(entry) = self.script_watch.links.get_mut(&target) {
                entry.state = State::Waiting;
                entry.candidate = None;
                entry.processed = None;
            }
        }
        if files.is_empty() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.script_watch.scan = Some(rx);
        self.scene.jobs.execute(move || {
            let samples = files.into_iter().map(|(target, id, file)| (target, id, file.read())).collect();
            let _ = tx.send(samples);
        });
    }

    fn poll_watched_preprocessor(&mut self, target: ScriptTarget) {
        let Some(entry) = self.script_watch.links.get(&target) else {
            return;
        };
        let Some(job) = &entry.processing else { return };
        if !self.watch_can_save(target, entry) {
            if let Some(entry) = self.script_watch.links.get_mut(&target) {
                entry.processing = None;
                entry.state = State::Waiting;
                entry.candidate = None;
            }
            return;
        }
        let (actions, result) = self.script_editors.poll_import(entry.id, job);
        for action in actions {
            self.apply_script_action(action);
        }
        let Some(result) = result else { return };
        let Some(entry) = self.script_watch.links.get_mut(&target) else {
            return;
        };
        entry.processing = None;
        let Some(source) = entry.candidate.take() else { return };
        match result {
            Ok(output) => {
                // Includes can take a round trip. Re-read before dispatch so
                // edits made during preprocessing supersede the old output.
                entry.candidate = Some(source);
                entry.processed = Some(output);
            }
            Err(reason) => {
                entry.baseline = source;
                entry.state = State::Failed;
                entry.errors = vec![reason.clone()];
                self.world.system_notice(reason, Topic::Warning);
            }
        }
    }

    fn update_watched_script(&mut self, target: ScriptTarget, source: String, processed: Option<ImportOutput>) {
        let Some(entry) = self.script_watch.links.get(&target) else {
            return;
        };
        let revision = self.watched_script_revision(target);
        if !self.watch_can_save(target, entry) || revision.is_none() {
            if let Some(entry) = self.script_watch.links.get_mut(&target) {
                entry.state = State::Waiting;
                entry.candidate = Some(source);
            }
            return;
        }
        let Some((asset, name)) = revision else { return };
        // A save elsewhere supersedes this association. Do not automatically
        // overwrite an asset that was never loaded from this file.
        if asset != entry.asset {
            self.stop_changed_watch(target);
            return;
        }
        let Some(entry) = self.script_watch.links.get_mut(&target) else {
            return;
        };
        entry.errors.clear();
        if entry.preprocess && processed.is_none() {
            entry.processing = Some(
                self.script_editors
                    .prepare_import(source.clone(), name, self.settings.script_editor.clone()),
            );
            entry.candidate = Some(source);
            entry.state = State::Processing;
            return;
        }
        let mut compile = entry.compile;
        if let Some(output) = &processed {
            if let Some(mono) = output.mono()
                && compile != CompileTarget::LslLuau
            {
                compile = if mono { CompileTarget::Mono } else { CompileTarget::Lsl2 };
            }
            for warning in output.warnings() {
                self.world.system_notice(warning.clone(), Topic::Warning);
            }
        }
        let request = Uuid::new_v4();
        // Preserve a user's Stop. A failed compile itself stops the script,
        // so the next corrected save retains its previous running intent.
        let running = !target.object.is_nil()
            && (entry.resume_after_failure
                || self
                    .build
                    .contents
                    .running
                    .get(&(target.object, target.item))
                    .is_some_and(|&(running, _)| running));
        entry.resume_after_failure = running;
        let options = ScriptOptions {
            compile,
            running,
            experience: Uuid::nil(),
        };
        if let Some(editor) = self.script_editors.documents.iter_mut().find(|e| e.target == target) {
            editor.begin_file_update(request, &source, processed.as_ref(), options);
        }
        let upload = processed.as_ref().map_or(source.as_str(), ImportOutput::source).to_owned();
        entry.baseline = source;
        entry.processed = processed;
        entry.state = State::Saving;
        self.script_watch.pending.insert(target, (request, Instant::now()));
        // Register first: the offline viewer can reply synchronously.
        self.apply_script_action(Action::Save {
            request,
            target,
            options,
            source: upload,
        });
    }

    fn stop_changed_watch(&mut self, target: ScriptTarget) {
        self.script_watch.unmap(target);
        self.world.system_notice(tr!("script-watch-stopped"), Topic::Warning);
    }

    pub(super) fn script_watch_reply(
        &mut self,
        request: Uuid,
        target: ScriptTarget,
        result: &Result<ScriptSaved, String>,
        editor: bool,
    ) -> bool {
        if self.script_watch.pending.get(&target).is_none_or(|&(id, _)| id != request) {
            if editor && result.is_ok() && self.script_watch.links.contains_key(&target) {
                self.stop_changed_watch(target);
            }
            return false;
        }
        self.script_watch.pending.remove(&target);
        let Some(entry) = self.script_watch.links.get_mut(&target) else {
            return true;
        };
        let Ok(saved) = result else {
            self.stop_changed_watch(target);
            return true;
        };
        entry.asset = saved.asset;
        entry.resume_after_failure &= !saved.compiled;
        entry.state = if !saved.compiled {
            State::Failed
        } else if saved.checked {
            State::Saved
        } else {
            State::Unchecked
        };
        let processed = entry.processed.take();
        entry.errors = saved
            .errors
            .iter()
            .map(|e| processed.as_ref().map_or_else(|| e.clone(), |p| p.diagnostic(e)))
            .collect();
        let label = entry.state.label();
        if !self.world.rlva.has("showinv") && !self.world.rlva.has("viewscript") {
            let details = entry.errors.join("\n");
            if let Some((_, name)) = self.watched_script_revision(target) {
                let topic = if saved.compiled { Topic::Items } else { Topic::Warning };
                self.world
                    .system_notice(format!("{name} · {label}\n{details}").trim_end().to_owned(), topic);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(file: File) -> Mapping {
        Mapping::new(
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            file,
            "original".into(),
            CompileTarget::Mono,
            false,
        )
    }

    #[test]
    fn an_explicit_stop_cancels_resume_after_failed_compile_only_for_that_item() {
        let mut watches = Watches::default();
        let target = ScriptTarget {
            object: Uuid::new_v4(),
            item: Uuid::new_v4(),
        };
        let mut link = mapping(File::Local("Drive.lsl".into()));
        link.resume_after_failure = true;
        watches.links.insert(target, link);
        watches.stopped(ScriptTarget {
            item: Uuid::new_v4(),
            ..target
        });
        assert!(watches.links[&target].resume_after_failure);
        watches.stopped(target);
        assert!(!watches.links[&target].resume_after_failure);
    }

    #[test]
    fn only_two_matching_reads_after_a_real_change_trigger_an_update() {
        let mut entry = mapping(File::Local("sample.lsl".into()));
        assert_eq!(entry.changed(Ok("original".into())), None);
        assert_eq!(entry.changed(Ok("partial".into())), None);
        assert_eq!(entry.changed(Err("missing".into())), None);
        assert_eq!(entry.changed(Ok("partial".into())), None);
        assert_eq!(entry.changed(Ok("complete".into())), None);
        assert_eq!(entry.changed(Ok("original".into())), None);
        assert_eq!(entry.changed(Ok("complete".into())), None);
        assert_eq!(entry.changed(Ok("complete".into())), Some("complete".to_owned()));
    }

    #[test]
    fn local_reads_accept_bom_and_reject_incomplete_invalid_or_missing_scripts() {
        let path = std::env::temp_dir().join(format!("aurora-watch-{}.lsl", Uuid::new_v4()));
        std::fs::write(&path, "\u{feff}default {}").unwrap();
        let file = File::Local(path.canonicalize().unwrap());
        assert_eq!(file.read().unwrap(), "default {}");
        for invalid in [b" ".as_slice(), b"bad\0script", b"\xff"] {
            std::fs::write(&path, invalid).unwrap();
            assert!(file.read().is_err());
        }
        std::fs::write(&path, vec![b'x'; MAX_SOURCE + 1]).unwrap();
        assert!(file.read().is_err());
        std::fs::remove_file(path).unwrap();
        assert!(file.read().is_err());
    }

    #[test]
    fn mcp_cannot_see_or_cancel_a_manual_mapping_even_with_the_same_file_name() {
        let mut watches = Watches::default();
        let local = ScriptTarget {
            object: Uuid::nil(),
            item: Uuid::from_u128(1),
        };
        let task = ScriptTarget {
            object: Uuid::from_u128(3),
            item: local.item,
        };
        watches.links.insert(local, mapping(File::Local("private/test.lsl".into())));
        let mcp = || {
            mapping(File::Mcp {
                root: "folder".into(),
                relative: "test.lsl".into(),
            })
        };
        watches.links.insert(task, mcp());
        let report = watches.mcp_status();
        assert_eq!(
            report,
            json!([{"object":task.object, "item":task.item, "path":"test.lsl", "state":"watching", "errors":[] }])
        );
        assert!(!watches.unmap_mcp(local));
        assert!(watches.unmap_mcp(task));
        watches.links.insert(task, mcp());
        watches.pending.insert(task, (Uuid::new_v4(), Instant::now()));
        watches.stop_mcp();
        assert!(watches.mapped(local));
        assert_eq!(watches.mcp_status(), json!([]));
        assert!(watches.saving(task));
        assert!(watches.mapped(task));
    }
}
