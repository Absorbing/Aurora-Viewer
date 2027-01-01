//! Script-specific controls use the same cards, destination and rights preview
//! as other assets. The folder and rights belong to the script batch only.
use super::*;
use crate::app::script_import::{Draft, Importer, Options};
use crate::world::inventory::{Inventory, actions};
use aurora_i18n::tr;
use aurora_net::scripts::CompileTarget;

pub(super) fn settings(ui: &mut egui::Ui, p: &Palette, scripts: &mut Importer, inv: &Inventory, actions: &mut Vec<Action>) {
    let Some(draft) = scripts.drafts.get_mut(scripts.active) else {
        return;
    };
    let (status, color) = draft.status(p);
    let mark = if color == p.danger || color == p.amber {
        ("alert-triangle-filled", color)
    } else {
        ("circle-check-filled", p.success)
    };
    mesh_panel::card_marked(ui, p, Some(mark), tr!("import-checks"), status, |ui| {
        if let Some(item) = draft.uploaded {
            if flat_button(ui, p, tr!("import-open-inventory")).clicked() {
                actions.push(Action::Open(item));
            }
        } else if !draft.valid() {
            ui.colored_label(p.danger, tr!("lsl-import-metadata"));
        } else if !draft.can_select() || color == p.danger || color == p.amber {
            ui.label(RichText::new(tr!("lsl-import-review")).color(p.muted));
        } else {
            ui.label(RichText::new(tr!("lsl-import-policy")).color(p.muted));
        }
    });

    let Some(options) = scripts.settings.as_mut() else { return };
    ui.push_id(draft.id, |ui| {
        ui.add_enabled_ui(draft.can_select(), |ui| {
            type_cards::header_card(ui, p, tr!("lsl-watch-title"), &draft.file, |ui| {
                widgets::switch(ui, p, &mut draft.watch).on_hover_text(tr!("lsl-import-watch"));
            });
        })
        .response
        .on_hover_text(draft.path.display().to_string());
    });

    type_cards::card(ui, p, tr!("lsl-import-options"), tr!("lsl-import-scope"), |ui| {
        type_cards::row(ui, p, tr!("lsl-runtime"), "", |ui| {
            let targets = [
                (CompileTarget::Mono, tr!("script-target-mono")),
                (CompileTarget::Lsl2, tr!("script-target-lsl2")),
                (CompileTarget::LslLuau, tr!("script-target-lsl-luau")),
            ];
            let current = targets.iter().find(|t| t.0 == options.compile).map_or(targets[0].1, |t| t.1);
            let response = type_cards::menu_button(ui, p, Some("code"), current).on_hover_text(tr!("script-target-hint"));
            crate::ui::menu::dropdown(&response, p, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                for (target, label) in targets {
                    if crate::ui::menu::check(ui, p, "", label, options.compile == target, true) {
                        options.compile = target;
                    }
                }
            });
        });
        type_cards::row(ui, p, tr!("script-preferences-preprocessor"), "", |ui| {
            widgets::switch(ui, p, &mut options.preprocess);
        });
        type_cards::row(ui, p, tr!("lsl-import-edit"), "", |ui| {
            widgets::switch(ui, p, &mut options.edit);
        });
    });

    inventory(ui, p, inv, draft, options);
}

fn inventory(ui: &mut egui::Ui, p: &Palette, inv: &Inventory, draft: &mut Draft, options: &mut Options) {
    let crumbs = inventory_crumbs(inv, options.folder);
    let path = crumbs.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(" › ");
    type_cards::fold_frame(ui, p, "script_inventory", tr!("import-in-inventory"), &path, true, |ui, open| {
        ui.add_space(6.0);
        ui.push_id(draft.id, |ui| {
            ui.add_enabled_ui(draft.can_select(), |ui| name_field(ui, p, "code", &mut draft.name));
        });
        type_cards::reveal(ui, ui.make_persistent_id("script_inventory_body"), open, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("import-dest-folder")).size(12.0).color(p.muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(folder) = actions::system(inv, 10) {
                        if folder == options.folder {
                            ui.label(RichText::new(tr!("import-dest-default")).small().color(p.violet_light));
                        } else if action_button_if(
                            ui,
                            p,
                            "arrow-back-up",
                            tr!("lsl-import-open-folder"),
                            ActionKind::Flat,
                            Vec2::new(0.0, 22.0),
                            true,
                        )
                        .clicked()
                        {
                            options.folder = folder;
                        }
                    }
                });
            });
            if let Some(id) = folder_choices(ui, p, inv, &crumbs, None, false, false).chosen {
                options.folder = id;
            }
            if !actions::destination(inv, options.folder) {
                ui.colored_label(p.amber, tr!("common-folder-not-found"));
            }
            ui.add_space(12.0);
            ui.push_id(draft.id, |ui| {
                let editable = draft.can_select();
                description(ui, p, &mut draft.description, draft.id, editable);
            });
            ui.add_space(14.0);
            let rights = &mut options.rights;
            let next = permissions::NextOwner {
                modify: rights.modify,
                copy: rights.copy,
                transfer: rights.transfer,
                share_group: Some(rights.share_group),
                everyone_copy: Some(rights.everyone_copy),
            };
            let row = owner_tiles(ui, p, next, tr!("lsl-import-scope"), "code", &draft.name);
            rights.modify = row.modify;
            rights.copy = row.copy;
            rights.transfer = row.transfer;
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                widgets::checkbox(ui, p, &mut rights.share_group, tr!("import-share-group"));
                widgets::checkbox(ui, p, &mut rights.everyone_copy, tr!("import-everyone-copy"));
            });
        });
    });
}
