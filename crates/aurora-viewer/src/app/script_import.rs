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
    scripts::{CompileTarget, InventoryImport, MAX_SOURCE, ScriptSaved, ScriptTarget},
};
use egui::{RichText, vec2};
use std::{
    collections::VecDeque,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const LIMIT: usize = 16;
const WINDOW: &str = "script_import";

pub(super) fn is_lsl(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lsl"))
}

struct Draft {
    file: String,
    name: String,
    description: String,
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
        Ok(Self {
            file,
            name,
            description: String::new(),
            source,
        })
    }
}

#[derive(Clone, Copy)]
struct Options {
    folder: Uuid,
    rights: Rights,
    compile: CompileTarget,
    edit: bool,
}

struct Pending {
    request: Uuid,
    started: Instant,
    name: String,
    options: Options,
}

type Loaded = Result<Vec<Draft>, String>;
#[derive(Default)]
pub(super) struct Importer {
    picker: Option<crossbeam_channel::Receiver<Loaded>>,
    drops: VecDeque<crossbeam_channel::Receiver<Loaded>>,
    drafts: Vec<Draft>,
    active: usize,
    open: bool,
    settings: Option<Options>,
    queue: VecDeque<(Draft, Options)>,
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
            folder: actions::system(&w.inventory, 10)?,
            rights: self.settings.inventory.creation_permissions.scripts,
            compile: CompileTarget::Mono,
            edit: false,
        })
    }

    pub(super) fn pick_lsl(&mut self) {
        if self.lsl_defaults().is_none() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
        } else if self.script_import.picker.is_none() {
            self.script_import.picker = Some(worker(&self.egui_ctx, None));
        }
    }

    pub(super) fn drop_lsl(&mut self, path: PathBuf) {
        if self.lsl_defaults().is_none() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
        } else if self.script_import.drops.len() + self.script_import.queue.len() >= LIMIT {
            self.world.system_notice(tr!("lsl-import-limit"), Topic::Warning);
        } else {
            self.script_import.drops.push_back(worker(&self.egui_ctx, Some(vec![path])));
        }
    }

    pub(super) fn script_import_tick(&mut self) {
        let state = &self.script_import;
        if state.pending.is_none() && state.drops.is_empty() && state.picker.is_none() && state.queue.is_empty() {
            return;
        }
        if let Some(pending) = &state.pending
            && pending.started.elapsed() > Duration::from_secs(120)
        {
            self.script_import_failed(pending.request, Uuid::nil(), tr!("script-save-unconfirmed"));
        }
        let Some(defaults) = self.lsl_defaults() else {
            let s = &mut self.script_import;
            if !s.drops.is_empty() || s.picker.is_some() || !s.queue.is_empty() {
                s.drops.clear();
                s.picker = None;
                s.queue.clear();
                self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
            }
            return;
        };
        let s = &mut self.script_import;
        if let Some(result) = s.picker.as_ref().and_then(poll) {
            s.picker = None;
            match result {
                Err(reason) => self.world.system_notice(reason, Topic::Warning),
                Ok(files) if files.len() + s.drafts.len() > LIMIT => self.world.system_notice(tr!("lsl-import-limit"), Topic::Warning),
                Ok(files) if !files.is_empty() => {
                    s.settings.get_or_insert(defaults);
                    s.active = s.drafts.len();
                    s.drafts.extend(files);
                    widgets::open_floater(&self.egui_ctx, WINDOW, &mut s.open);
                }
                _ => {}
            }
        }
        while let Some(result) = s.drops.front().and_then(poll) {
            s.drops.pop_front();
            match result {
                Err(reason) => self.world.system_notice(reason, Topic::Warning),
                Ok(drafts) => {
                    for draft in drafts {
                        if draft.valid() {
                            s.queue.push_back((draft, defaults));
                        } else {
                            self.world.system_notice(tr!("lsl-import-metadata"), Topic::Warning);
                        }
                    }
                }
            }
        }
        if s.pending.is_some() {
            return;
        }
        let Some((draft, options)) = s.queue.pop_front() else { return };
        if !actions::destination(&self.world.inventory, options.folder) || !draft.valid() {
            self.world.system_notice(tr!("lsl-import-unavailable"), Topic::Warning);
            return;
        }
        let request = Uuid::new_v4();
        let name = draft.name.trim().to_owned();
        s.pending = Some(Pending {
            request,
            started: Instant::now(),
            name: name.clone(),
            options,
        });
        self.send(NetCommand::CreateScriptItem {
            request,
            parent: options.folder,
            name,
            description: draft.description,
            source: draft.source,
            import: Some(InventoryImport {
                compile: options.compile,
                permissions: options.rights.permissions(),
            }),
        });
    }

    pub(super) fn script_import_failed(&mut self, request: Uuid, item: Uuid, reason: &str) -> bool {
        let Some(pending) = self.script_import.pending.take_if(|p| p.request == request) else {
            return false;
        };
        let warning = if item.is_nil() { "" } else { tr!("lsl-import-placeholder") };
        self.world
            .system_notice(format!("{} · {reason} {warning}", pending.name), Topic::Warning);
        true
    }

    pub(super) fn script_import_done(&mut self, request: Uuid, item: InvItem, saved: ScriptSaved) {
        let Some(pending) = self.script_import.pending.take_if(|p| p.request == request) else {
            return;
        };
        if item.owner != self.world.agent_id || item.parent != pending.options.folder || item.asset_type != 10 || item.id.is_nil() {
            self.world.system_notice(tr!("script-save-unconfirmed"), Topic::Warning);
            return;
        }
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
        self.world.inventory.add_items(vec![item]);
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
        if pending.options.edit || !saved.compiled {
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
            self.script_import.picker = Some(worker(&self.egui_ctx, Some(vec![path])));
        } else {
            self.drop_lsl(path);
        }
    }

    pub(super) fn show_script_import(&mut self, ctx: &egui::Context, p: &Palette) {
        if !self.script_import.open {
            return;
        }
        let Some(defaults) = self.lsl_defaults() else { return };
        let s = &mut self.script_import;
        let Some(options) = &mut s.settings else { return };
        let mut window = widgets::Floater::new(WINDOW, tr!("lsl-import-title"), egui::pos2(68., 90.), vec2(500., 569.))
            .framed_header("code")
            .title_state(p.teal, tr!("import-free"))
            .width_only();
        window.min_size = vec2(410., 290.);
        let mut add = false;
        let mut upload = false;
        let mut cancel = false;
        window.show(ctx, p, &mut s.open, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 5.;
                let inv = &self.world.inventory;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr!("import-files")).size(15.).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        add = ui
                            .add_enabled(
                                s.picker.is_none() && s.drafts.len() < LIMIT,
                                egui::Button::new(tr!("import-choose-files")),
                            )
                            .clicked();
                    });
                });
                let mut remove = None;
                egui::ScrollArea::vertical().id_salt("lsl_files").max_height(95.).show(ui, |ui| {
                    for (i, draft) in s.drafts.iter().enumerate() {
                        ui.push_id(i, |ui| {
                            ui.horizontal(|ui| {
                                let color = if i == s.active {
                                    p.on_accent
                                } else if draft.valid() {
                                    p.ink
                                } else {
                                    p.amber
                                };
                                let label = egui::Button::selectable(i == s.active, RichText::new(&draft.file).color(color)).truncate();
                                if ui
                                    .add_sized([ui.available_width() - 100., 26.], label)
                                    .on_hover_text(&draft.file)
                                    .clicked()
                                {
                                    s.active = i;
                                }
                                if ui
                                    .add_sized([ui.available_width(), 26.], egui::Button::new(tr!("common-remove")))
                                    .clicked()
                                {
                                    remove = Some(i);
                                }
                            });
                        });
                    }
                });
                if let Some(i) = remove {
                    s.drafts.remove(i);
                    s.active = s
                        .active
                        .saturating_sub(usize::from(i < s.active))
                        .min(s.drafts.len().saturating_sub(1));
                }
                let Some(draft) = s.drafts.get_mut(s.active) else {
                    cancel = true;
                    return;
                };
                ui.push_id(s.active, |ui| {
                    ui.add_space(5.);
                    ui.label(tr!("common-name"));
                    field(ui, &mut draft.name, 63, tr!("import-name-help"));
                    ui.add_space(3.);
                    ui.label(tr!("common-description"));
                    field(ui, &mut draft.description, 127, tr!("import-description-hint"));
                    ui.add_space(5.);
                    ui.horizontal(|ui| {
                        let response = ui.button(tr!("lsl-import-preview"));
                        ui.label(
                            RichText::new(tr!(
                                "lsl-import-lines",
                                lines = draft.source.lines().count(),
                                bytes = draft.source.len()
                            ))
                            .size(12.)
                            .color(p.muted),
                        );
                        egui::Popup::menu(&response).show(|ui| {
                            ui.set_width(450.);
                            egui::ScrollArea::both().max_height(260.).show(ui, |ui| {
                                let preview: String = draft.source.chars().take(4096).collect();
                                ui.monospace(preview);
                            });
                        });
                    });
                });
                ui.add_space(10.);
                ui.label(RichText::new(tr!("lsl-import-options")).size(15.).strong());
                ui.add_space(4.);
                destination(ui, p, inv, &mut options.folder, defaults.folder);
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
                widgets::checkbox(ui, p, &mut options.edit, tr!("lsl-import-edit"));
                let valid = s.drafts.iter().all(Draft::valid);
                let folder_ok = actions::destination(inv, options.folder);
                if !valid {
                    ui.colored_label(p.amber, tr!("lsl-import-metadata"));
                } else if !folder_ok {
                    ui.colored_label(p.amber, tr!("common-folder-not-found"));
                } else {
                    ui.label(RichText::new(tr!("lsl-import-policy")).size(12.).color(p.muted));
                }
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = tr!("lsl-import-count", count = s.drafts.len());
                        ui.add_enabled_ui(
                            valid && folder_ok && s.picker.is_none() && s.queue.is_empty() && s.pending.is_none(),
                            |ui| {
                                upload = widgets::primary_button_sized(ui, p, &label, vec2(150., 30.)).clicked();
                            },
                        );
                        cancel = ui.add_sized([92., 30.], egui::Button::new(tr!("common-cancel"))).clicked();
                    });
                });
            });
        });
        if upload {
            s.queue.extend(s.drafts.drain(..).map(|draft| (draft, *options)));
            ctx.request_repaint();
        }
        if upload || cancel || !s.open {
            s.open = false;
            s.settings = None;
            s.drafts.clear();
            s.picker = None;
        } else if add {
            self.pick_lsl();
        }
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
            egui::ScrollArea::vertical().max_height(220.).show(ui, |ui| {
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
        for data in [vec![0xff], vec![0], vec![], vec![b'a'; MAX_SOURCE + 1]] {
            std::fs::write(&path, data).unwrap();
            assert!(Draft::load(&path).is_err());
        }
        assert!(!is_lsl(Path::new("Drive.lsl.txt")));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
