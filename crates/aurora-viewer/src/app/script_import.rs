//! Desktop .lsl files create new inventory items. Never resolve the destination
//! by a script name: there may be several items with exactly the same name.
use super::{App, Screen};
use crate::{
    creation_permissions::Rights,
    theme::Palette,
    ui::{self, widgets},
    world::{
        inventory::{Inventory, actions},
        notice_topics::Topic,
    },
};
use aurora_i18n::tr;
use aurora_net::{
    NetCommand,
    inventory::InvItem,
    scripts::{CompileTarget, InventoryImport, ScriptSaved, ScriptTarget},
};
use egui::{RichText, vec2};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const LIMIT: usize = 16;
mod lint;
use crate::imports::ui::WINDOW;
use crate::ui::scripts::{ImportHighlighter, ImportOutput, ImportProcessor, editing, settings::ScriptSettings};

pub(crate) fn is_lsl(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lsl"))
}

pub(crate) struct Draft {
    pub(crate) id: Uuid,
    pub(crate) selected: bool,
    issues: Vec<lint::Issue>,
    result: Option<(String, Vec<String>)>,
    colors: ImportHighlighter,
    pub(crate) file: String,
    pub(crate) name: String,
    description: String,
    path: PathBuf,
    original: String,
    watch: bool,
    source: String,
}

impl Draft {
    fn valid(&self) -> bool {
        actions::clean_name(&self.name).is_ok_and(|name| name == self.name.trim() && name.len() <= 255)
            && self.description.len() <= 127
            && !self.description.chars().any(|c| c.is_control() || c == '|')
    }

    fn load(path: &Path) -> Result<Self, String> {
        let invalid = || tr!("lsl-import-invalid").to_owned();
        if !is_lsl(path) || !path.is_file() {
            return Err(invalid());
        }
        let file = path.file_name().and_then(|n| n.to_str()).ok_or_else(invalid)?.to_owned();
        let name = path.file_stem().and_then(|n| n.to_str()).ok_or_else(invalid)?.trim().to_owned();
        let path = path.canonicalize().map_err(|_| invalid())?;
        let source = super::script_watch::read_local(&path).map_err(|_| invalid())?;
        Ok(Self {
            id: Uuid::new_v4(),
            selected: true,
            issues: lint::check(&source),
            result: None,
            colors: Default::default(),
            file,
            name,
            description: String::new(),
            path,
            original: source.clone(),
            watch: false,
            source,
        })
    }
}

#[derive(Clone, Copy)]
struct Options {
    preprocess: bool,
    folder: Uuid,
    rights: Rights,
    compile: CompileTarget,
    edit: bool,
}

struct Pending {
    mapping: Option<(PathBuf, String)>,
    processed: Option<ImportOutput>,
    draft: Uuid,
    request: Uuid,
    started: Instant,
    name: String,
    options: Options,
}

type Loaded = Result<Vec<Draft>, String>;
#[derive(Default)]
pub(crate) struct Importer {
    processing: Option<ImportProcessor>,
    editor: ScriptSettings,
    picker: Option<crossbeam_channel::Receiver<Loaded>>,
    drops: VecDeque<crossbeam_channel::Receiver<Loaded>>,
    pub(crate) drafts: Vec<Draft>,
    pub(crate) active: usize,
    batch: usize,
    pub(crate) focused: bool,
    settings: Option<Options>,
    queue: VecDeque<(Uuid, Options)>,
    pending: Option<Pending>,
}

fn load(paths: &[PathBuf]) -> Loaded {
    if paths.len() > LIMIT {
        return Err(tr!("lsl-import-limit").into());
    }
    paths
        .iter()
        .map(|path| {
            Draft::load(path).map_err(|why| {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                format!("{file} · {why}")
            })
        })
        .collect()
}

fn worker(ctx: &egui::Context, paths: Option<Vec<PathBuf>>) -> crossbeam_channel::Receiver<Loaded> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new().name("lsl-file".into()).spawn(move || {
        let files = paths
            .or_else(|| rfd::FileDialog::new().add_filter("LSL", &["lsl"]).pick_files())
            .unwrap_or_default();
        let _ = tx.send(load(&files));
        ctx.request_repaint();
    });
    rx
}

fn poll(rx: &crossbeam_channel::Receiver<Loaded>) -> Option<Loaded> {
    match rx.try_recv() {
        Ok(r) => Some(r),
        Err(crossbeam_channel::TryRecvError::Empty) => None,
        Err(_) => Some(Err(tr!("lsl-import-invalid").into())),
    }
}

impl App {
    fn lsl_defaults(&self) -> Option<Options> {
        let w = &self.world;
        if !matches!(self.screen, Screen::World)
            || w.agent_id.is_nil()
            || w.rlva.has("showinv")
            || w.rlva.has("viewscript")
            || w.teleporting
            || (!self.demo && !w.inventory_writable())
        {
            return None;
        }
        Some(Options {
            preprocess: self.settings.script_editor.preprocessor,
            folder: actions::system(&w.inventory, 10)?,
            rights: self.settings.inventory.creation_permissions.scripts,
            compile: CompileTarget::Mono,
            edit: false,
        })
    }

    pub(super) fn inventory_script_options(&self) -> Option<(Uuid, InventoryImport)> {
        let o = self.lsl_defaults()?;
        actions::destination(&self.world.inventory, o.folder).then(|| {
            (
                o.folder,
                InventoryImport {
                    compile: o.compile,
                    permissions: o.rights.permissions(),
                },
            )
        })
    }

    pub(super) fn pick_lsl(&mut self) {
        if self.lsl_defaults().is_none() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
        } else if self.imports.scripts.picker.is_none() {
            self.imports.scripts.picker = Some(worker(&self.egui_ctx, None));
        }
    }

    pub(super) fn drop_lsl(&mut self, path: PathBuf) {
        if self.lsl_defaults().is_none() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
        } else if self.imports.scripts.drops.len() + self.imports.scripts.drafts.len() >= LIMIT {
            self.world.system_notice(tr!("lsl-import-limit"), Topic::Warning);
        } else {
            self.imports.scripts.drops.push_back(worker(&self.egui_ctx, Some(vec![path])));
        }
    }

    pub(super) fn script_import_tick(&mut self) {
        let state = &self.imports.scripts;
        if state.pending.is_none() && state.drops.is_empty() && state.picker.is_none() && state.queue.is_empty() {
            return;
        }
        if let Some(pending) = &state.pending
            && pending.started.elapsed() > Duration::from_secs(120)
        {
            self.script_import_failed(pending.request, Uuid::nil(), tr!("script-save-unconfirmed"));
        }
        let Some(defaults) = self.lsl_defaults() else {
            let s = &mut self.imports.scripts;
            if !s.drops.is_empty() || s.picker.is_some() || !s.queue.is_empty() {
                s.drops.clear();
                s.picker = None;
                s.queue.clear();
                s.processing = None;
                self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
            }
            return;
        };
        // Files arriving after confirmation belong to the next batch.
        if self.imports.confirm || self.imports.asset_busy() {
            return;
        }
        let before = self.imports.scripts.drafts.len();
        let s = &mut self.imports.scripts;
        s.editor.clone_from(&self.settings.script_editor);
        if let Some(result) = s.picker.as_ref().and_then(poll) {
            s.picker = None;
            match result {
                Err(reason) => self.world.system_notice(reason, Topic::Warning),
                Ok(files) if files.len() + s.drafts.len() > LIMIT => self.world.system_notice(tr!("lsl-import-limit"), Topic::Warning),
                Ok(files) if !files.is_empty() => {
                    s.settings.get_or_insert(defaults);
                    s.active = s.drafts.len();
                    s.drafts.extend(files);
                    s.focused = true;
                    widgets::open_floater(&self.egui_ctx, WINDOW, &mut self.imports.open);
                }
                _ => {}
            }
        }
        while let Some(result) = s.drops.front().and_then(poll) {
            s.drops.pop_front();
            match result {
                Err(reason) => self.world.system_notice(reason, Topic::Warning),
                Ok(drafts) => {
                    if s.drafts.len() + drafts.len() > LIMIT {
                        self.world.system_notice(tr!("lsl-import-limit"), Topic::Warning);
                        continue;
                    }
                    s.settings.get_or_insert(defaults);
                    s.active = s.drafts.len();
                    s.drafts.extend(drafts);
                    s.focused = true;
                    widgets::open_floater(&self.egui_ctx, WINDOW, &mut self.imports.open);
                }
            }
        }
        if s.drafts.len() != before {
            self.imports.active = None;
            self.imports.tab = crate::imports::ui::Tab::Batch;
            self.imports.choice = crate::imports::Choice::Bulk;
            if self.imports.type_filters != [false; 5] {
                self.imports.type_filters = [true; 5];
            }
        }
        if s.pending.is_some() {
            return;
        }
        let Some(&(id, mut options)) = s.queue.front() else { return };
        let Some(draft) = s.drafts.iter().find(|d| d.id == id && d.ready()) else {
            s.queue.pop_front();
            return;
        };
        let mut processed = None;
        if options.preprocess {
            let job = s.processing.get_or_insert_with(|| {
                self.script_editors
                    .prepare_import(draft.source.clone(), draft.name.clone(), s.editor.clone())
            });
            let (actions, result) = self.script_editors.poll_import(id, job);
            if result.is_none() {
                for action in actions {
                    self.apply_script_action(action);
                }
                return;
            }
            s.processing = None;
            match result {
                Some(Ok(output)) => {
                    if let Some(mono) = output.mono()
                        && options.compile != CompileTarget::LslLuau
                    {
                        options.compile = if mono { CompileTarget::Mono } else { CompileTarget::Lsl2 };
                    }
                    for warning in output.warnings() {
                        self.world.system_notice(warning.clone(), Topic::Warning);
                    }
                    processed = Some(output);
                }
                Some(Err(reason)) => {
                    s.queue.pop_front();
                    s.result(id, tr!("script-preproc-failed"), vec![reason]);
                    return;
                }
                None => return,
            }
        }
        s.queue.pop_front();
        if !actions::destination(&self.world.inventory, options.folder) || !draft.valid() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
            return;
        }
        let request = Uuid::new_v4();
        let name = draft.name.trim().to_owned();
        let source = processed.as_ref().map_or(draft.source.as_str(), ImportOutput::source).to_owned();
        s.pending = Some(Pending {
            mapping: draft.watch.then(|| (draft.path.clone(), draft.original.clone())),
            processed,
            draft: id,
            request,
            started: Instant::now(),
            name: name.clone(),
            options,
        });
        let description = draft.description.clone();
        self.send(NetCommand::CreateScriptItem {
            request,
            parent: options.folder,
            name,
            description,
            source,
            import: Some(InventoryImport {
                compile: options.compile,
                permissions: options.rights.permissions(),
            }),
        });
    }

    pub(super) fn script_import_failed(&mut self, request: Uuid, item: Uuid, reason: &str) -> bool {
        let Some(pending) = self.imports.scripts.pending.take_if(|p| p.request == request) else {
            return false;
        };
        self.imports
            .scripts
            .result(pending.draft, tr!("script-save-unconfirmed"), vec![reason.to_owned()]);
        let warning = if item.is_nil() { "" } else { tr!("lsl-import-placeholder") };
        self.world
            .system_notice(format!("{} · {reason} {warning}", pending.name), Topic::Warning);
        true
    }

    pub(super) fn script_import_done(&mut self, request: Uuid, item: InvItem, saved: ScriptSaved) {
        let Some(pending) = self.imports.scripts.pending.take_if(|p| p.request == request) else {
            return;
        };
        if item.owner != self.world.agent_id || item.parent != pending.options.folder || item.asset_type != 10 || item.id.is_nil() {
            self.imports.scripts.result(
                pending.draft,
                tr!("script-save-unconfirmed"),
                vec![tr!("script-save-unconfirmed").to_owned()],
            );
            self.world.system_notice(tr!("script-save-unconfirmed"), Topic::Warning);
            return;
        }
        let status = if !saved.compiled {
            tr!("lsl-import-failed")
        } else if saved.checked {
            tr!("script-saved")
        } else {
            tr!("script-saved-not-compiled")
        };
        let errors = saved
            .errors
            .iter()
            .map(|e| pending.processed.as_ref().map_or_else(|| e.clone(), |p| p.diagnostic(e)))
            .collect();
        self.imports.scripts.result(pending.draft, status, errors);
        let id = item.id;
        let name = item.name.clone();
        if self.demo {
            let target = ScriptTarget {
                object: Uuid::nil(),
                item: id,
            };
            log::info!(
                "LSL import demo: Scripts={} source_bytes={} name_match={} next_owner={}",
                actions::system(&self.world.inventory, 10) == Some(item.parent),
                self.demo_script_sources.get(&target).map_or(0, String::len),
                name == pending.name,
                item.next_owner_mask
            );
        }
        let mut item = item;
        if !saved.asset.is_nil() {
            item.asset_id = saved.asset;
        }
        self.world.inventory.add_items(vec![item]);
        if saved.compiled
            && saved.errors.is_empty()
            && !saved.asset.is_nil()
            && let Some((path, original)) = pending.mapping
        {
            self.watch_imported_script(
                ScriptTarget {
                    object: Uuid::nil(),
                    item: id,
                },
                path,
                original,
                pending.options.compile,
                pending.options.preprocess,
            );
        }
        if self.world.rlva.has("showinv") || self.world.rlva.has("viewscript") {
            return;
        }
        self.show_uploaded(id, 0);
        if saved.compiled {
            let status = if saved.checked {
                tr!("script-saved")
            } else {
                tr!("script-saved-not-compiled")
            };
            self.world.system_notice(format!("{name} · {status}"), Topic::Items);
        } else {
            let status = tr!("lsl-import-failed");
            self.world
                .system_notice(format!("{name} · {status}\n{}", saved.errors.join("\n")), Topic::Warning);
        }
        if pending.options.edit {
            self.open_script(ScriptTarget {
                object: Uuid::nil(),
                item: id,
            });
        }
    }

    pub(super) fn demo_script_import(&mut self) {
        if self.frame_count != 300 || !self.demo {
            return;
        }
        let Some(path) = std::env::var_os("AURORA_DEMO_LSL_IMPORT").map(PathBuf::from) else {
            return;
        };
        if std::env::var_os("AURORA_DEMO_LSL_REVIEW").is_some() {
            self.imports.scripts.picker = Some(worker(&self.egui_ctx, Some(vec![path])));
        } else {
            self.drop_lsl(path);
        }
    }
}

impl Draft {
    pub(crate) fn can_select(&self) -> bool {
        self.result.is_none()
    }

    fn ready(&self) -> bool {
        self.result.is_none() && self.valid() && !self.issues.iter().any(|i| i.error)
    }
    pub(crate) fn status(&self, p: &Palette) -> (&str, egui::Color32) {
        if let Some((label, errors)) = &self.result {
            (label, if errors.is_empty() { p.teal } else { p.danger })
        } else if !self.ready() {
            (tr!("lsl-lint-errors"), p.danger)
        } else if self.issues.is_empty() {
            (tr!("lsl-lint-ok"), p.teal)
        } else {
            (tr!("lsl-lint-warn"), p.amber)
        }
    }
}

impl Importer {
    #[cfg(test)]
    pub(crate) fn add_test_draft(&mut self, path: &Path) -> Uuid {
        let draft = Draft::load(path).unwrap();
        let id = draft.id;
        self.drafts.push(draft);
        id
    }

    fn result(&mut self, id: Uuid, label: &str, errors: Vec<String>) {
        if let Some(d) = self.drafts.iter_mut().find(|d| d.id == id) {
            d.selected = false;
            d.result = Some((label.to_string(), errors));
        }
    }

    pub(crate) fn stage(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.drops.len() + self.drafts.len() <= LIMIT {
            self.drops.push_back(worker(ctx, Some(vec![path])));
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some() || !self.queue.is_empty()
    }

    pub(crate) fn loading(&self) -> bool {
        self.picker.is_some() || !self.drops.is_empty()
    }

    pub(crate) fn selected(&self) -> impl Iterator<Item = &Draft> {
        self.drafts.iter().filter(|d| d.selected)
    }

    pub(crate) fn valid_batch(&self, inv: &Inventory) -> bool {
        !self.loading() && self.selection_valid(inv)
    }

    pub(crate) fn selection_valid(&self, inv: &Inventory) -> bool {
        self.selected().next().is_none()
            || (self.settings.is_some_and(|o| actions::destination(inv, o.folder)) && self.selected().all(Draft::ready))
    }

    pub(crate) fn start(&mut self) {
        if let Some(options) = self.settings {
            self.queue
                .extend(self.drafts.iter().filter(|d| d.selected && d.ready()).map(|d| (d.id, options)));
        }
        self.batch = self.queue.len();
    }

    pub(crate) fn cancel_remaining(&mut self) {
        self.batch = self.batch.saturating_sub(self.queue.len());
        self.queue.clear();
        self.processing = None;
    }

    pub(crate) fn progress(&self) -> (usize, usize) {
        let left = self.queue.len() + usize::from(self.pending.is_some());
        (self.batch.saturating_sub(left), self.batch)
    }

    pub(crate) fn current_name(&self) -> Option<String> {
        let id = self.pending.as_ref().map(|p| p.draft).or_else(|| self.queue.front().map(|t| t.0))?;
        self.drafts.iter().find(|d| d.id == id).map(|d| d.name.clone())
    }

    pub(crate) fn remove(&mut self, id: Uuid) -> bool {
        let Some(i) = self.drafts.iter().position(|d| d.id == id) else {
            return false;
        };
        if !self.busy() {
            self.drafts.remove(i);
            self.active = self
                .active
                .saturating_sub(usize::from(i < self.active))
                .min(self.drafts.len().saturating_sub(1));
            self.focused &= !self.drafts.is_empty();
        }
        true
    }

    pub(crate) fn settings(&mut self, ui: &mut egui::Ui, p: &Palette, inv: &Inventory) {
        let s = self;
        let busy = s.busy();
        let Some(folder) = actions::system(inv, 10) else { return };
        let Some(options) = s.settings.as_mut() else { return };
        let Some(draft) = s.drafts.get_mut(s.active) else { return };
        ui.add_enabled_ui(!busy, |ui| {
            ui.push_id(draft.id, |ui| {
                ui.label(RichText::new(&draft.file).size(16.).strong());
                ui.label(tr!("common-name"));
                field(ui, &mut draft.name, 63, tr!("import-name-help"));
                ui.label(tr!("common-description"));
                field(ui, &mut draft.description, 127, tr!("import-description-hint"));
                widgets::checkbox(ui, p, &mut draft.watch, tr!("lsl-import-watch")).on_hover_text(draft.path.display().to_string());
            });
            ui.add_space(10.);
            ui.label(RichText::new(tr!("lsl-import-options")).size(15.).strong());
            ui.add_space(4.);
            destination(ui, p, inv, &mut options.folder, folder);
            ui.horizontal_wrapped(|ui| {
                for (target, label) in [
                    (CompileTarget::Mono, tr!("script-target-mono")),
                    (CompileTarget::Lsl2, tr!("script-target-lsl2")),
                    (CompileTarget::LslLuau, tr!("script-target-lsl-luau")),
                ] {
                    widgets::radio_value(ui, p, &mut options.compile, target, label).on_hover_text(tr!("script-target-hint"));
                }
            });
            ui.add_space(5.);
            ui.label(RichText::new(tr!("import-next-owner")).color(p.muted));
            let rights = &mut options.rights;
            ui.horizontal_wrapped(|ui| {
                widgets::checkbox(ui, p, &mut rights.modify, tr!("common-modify"));
                widgets::checkbox(ui, p, &mut rights.copy, tr!("common-copy"));
                if !rights.copy {
                    rights.transfer = true;
                }
                ui.add_enabled_ui(rights.copy, |ui| {
                    widgets::checkbox(ui, p, &mut rights.transfer, tr!("common-transfer"));
                });
            });
            ui.horizontal_wrapped(|ui| {
                widgets::checkbox(ui, p, &mut rights.share_group, tr!("import-share-group"));
                widgets::checkbox(ui, p, &mut rights.everyone_copy, tr!("import-everyone-copy"));
            });
            ui.add_space(6.);
            widgets::checkbox(ui, p, &mut options.preprocess, tr!("script-preferences-preprocessor"));
            widgets::checkbox(ui, p, &mut options.edit, tr!("lsl-import-edit"));
        });
        ui.add_space(12.);
        ui.label(RichText::new(tr!("lsl-import-policy")).color(p.muted));
        if !draft.valid() {
            ui.colored_label(p.amber, tr!("lsl-import-metadata"));
        }
        if !actions::destination(inv, options.folder) {
            ui.colored_label(p.amber, tr!("common-folder-not-found"));
        }
    }

    pub(crate) fn preview(&mut self, ui: &mut egui::Ui, p: &Palette, expanded: &mut bool) {
        let busy = self.busy();
        let Some(d) = self.drafts.get_mut(self.active) else { return };
        let id = ui.scope_id().with(d.id);
        let mut jump = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr!("lsl-import-preview")).strong());
            ui.label(
                RichText::new(tr!("lsl-import-lines", lines = d.source.lines().count(), bytes = d.source.len()))
                    .small()
                    .color(p.muted),
            );
            if ui.button(if *expanded { tr!("lsl-contract") } else { tr!("lsl-expand") }).clicked() {
                *expanded = !*expanded;
            }
        });
        let (label, color) = d.status(p);
        ui.colored_label(color, label);
        if !d.issues.is_empty() || d.result.as_ref().is_some_and(|(_, errors)| !errors.is_empty()) {
            crate::ui::scroll_area::ScrollArea::vertical()
                .id_salt((id, "issues"))
                .max_height(95.)
                .show(ui, |ui| {
                    for item in &d.issues {
                        let label =
                            RichText::new(format!("{}  {}", item.line, item.message)).color(if item.error { p.danger } else { p.amber });
                        if ui.selectable_label(false, label).clicked() {
                            jump = Some((item.line - 1, 0));
                        }
                    }
                    if let Some((_, errors)) = &d.result {
                        for e in errors {
                            if ui.selectable_label(false, RichText::new(e).color(p.danger)).clicked() {
                                jump = editing::error_location(e);
                            }
                        }
                    }
                });
        }
        if let Some((line, col)) = jump {
            let at = editing::line_cursor(&d.source, line, col);
            editing::select(ui.ctx(), id, at..at, true);
        }
        let settings = &self.editor;
        let font = egui::FontId::monospace(settings.font_size.clamp(8., 32.));
        crate::ui::scroll_area::ScrollArea::both()
            .id_salt((id, "code"))
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                ui.horizontal_top(|ui| {
                    let (gutter, _) = ui.allocate_exact_size(vec2(44., 1.), egui::Sense::hover());
                    let mut layout = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _: f32| {
                        let mut job = d.colors.custom(text.as_str(), p, font.clone(), settings, "", false, false, false);
                        job.wrap.max_width = f32::INFINITY;
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let out = egui::TextEdit::multiline(&mut d.source)
                        .id(id)
                        .code_editor()
                        .interactive(!busy)
                        .layouter(&mut layout)
                        .desired_width(f32::INFINITY)
                        .min_size(vec2(0., viewport.height()))
                        .frame(egui::Frame::NONE)
                        .show(ui);
                    if out.response.changed() {
                        if d.result.take().is_some() {
                            d.selected = true;
                        }
                        d.issues = lint::check(&d.source);
                    }
                    if jump.is_some() {
                        let rect = out
                            .galley
                            .pos_from_cursor(editing::cursor(ui.ctx(), id).primary)
                            .translate(out.galley_pos.to_vec2());
                        ui.scroll_to_rect(rect, Some(egui::Align::Center));
                    }
                    for (i, row) in out.galley.rows.iter().enumerate() {
                        let y = out.galley_pos.y + row.pos.y;
                        if y > ui.clip_rect().bottom() {
                            break;
                        }
                        if y + row.height() >= ui.clip_rect().top() {
                            ui.painter().text(
                                egui::pos2(gutter.right() - 4., y),
                                egui::Align2::RIGHT_TOP,
                                (i + 1).to_string(),
                                font.clone(),
                                p.muted,
                            );
                        }
                    }
                });
            });
    }
}

fn field(ui: &mut egui::Ui, text: &mut String, limit: usize, hint: &str) {
    widgets::restricted_text_field(ui, true, text, widgets::TextPolicy::PrintableNoPipe, |b, ui| {
        egui::TextEdit::singleline(b)
            .margin(egui::Margin::symmetric(8, 6))
            .desired_width(ui.available_width())
            .hint_text(hint)
            .char_limit(limit)
    });
}

fn destination(ui: &mut egui::Ui, p: &Palette, inv: &Inventory, selected: &mut Uuid, scripts: Uuid) {
    let current = *selected;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(tr!("import-dest-folder")).color(p.muted));
        let label = ui::inventory::folder_name(inv, current);
        let response = ui.add(egui::Button::new(label).truncate());
        ui::menu::dropdown(&response, p, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.set_min_width(230.);
            if current != scripts && ui::menu::item(ui, p, "code", tr!("lsl-import-open-folder")) {
                *selected = scripts;
            }
            if let Some(parent) = inv.folders.get(&current).map(|f| f.info.parent)
                && actions::destination(inv, parent)
                && ui::menu::item(ui, p, "arrow-back-up", &ui::inventory::folder_name(inv, parent))
            {
                *selected = parent;
            }
            let order = ui::inventory::view::picker_order(ui.ctx(), inv);
            crate::ui::scroll_area::ScrollArea::vertical().max_height(220.).show(ui, |ui| {
                for &id in order.children(current) {
                    if actions::destination(inv, id) && ui::menu::item(ui, p, "folder-filled", &ui::inventory::folder_name(inv, id)) {
                        *selected = id;
                    }
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_import_rechecks_the_draft_and_leaves_the_file_alone() {
        let path = std::env::temp_dir().join(format!("{}.lsl", Uuid::new_v4()));
        let source = "default { state_entry() {}";
        std::fs::write(&path, source).unwrap();
        let draft = Draft::load(&path).unwrap();
        assert!(!draft.ready());
        let mut importer = Importer {
            drafts: vec![draft],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let theme = crate::theme::Theme::default();
        theme.apply(&ctx, 1.);
        let mut expanded = false;
        for events in [Vec::new(), vec![egui::Event::Text("}".to_string())]] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(510., 480.))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let id = ui.scope_id().with(importer.drafts[0].id);
                    let end = source.chars().count();
                    editing::select(ui.ctx(), id, end..end, true);
                    importer.preview(ui, &theme.palette(), &mut expanded);
                },
            );
            output.textures_delta.clear();
        }
        let saved = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(saved, source);
        assert_eq!(importer.drafts[0].source, format!("{source}}}"));
        assert!(importer.drafts[0].ready());
    }

    #[test]
    fn lsl_script_import_preserves_name_utf8_and_source() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("Sky_Fire.v2.LSL");
        let source = format!("// café\r\n{}", "a".repeat(11000));
        std::fs::write(&path, format!("\u{feff}{source}")).unwrap();
        let rows = load(&[path.clone(), path.clone()]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "Sky_Fire.v2");
        assert_eq!(rows[1].source, source);
        assert!(rows[0].valid());
        assert!(load(&vec![path.clone(); LIMIT + 1]).is_err());
        for data in [vec![0xff], vec![0], vec![], vec![b'a'; aurora_net::scripts::MAX_SOURCE + 1]] {
            std::fs::write(&path, data).unwrap();
            assert!(Draft::load(&path).is_err());
        }
        assert!(!is_lsl(Path::new("Drive.lsl.txt")));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
