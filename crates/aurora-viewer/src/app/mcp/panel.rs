//! Session controls and package receipts stay usable while a job is running.
use super::{
    App, Panel, code,
    reports::{Report, Row},
    wire,
};
use crate::{
    theme::Palette,
    ui::widgets::{self, Floater},
};
use aurora_i18n::tr;
use egui::{Align, Frame, Layout, RichText, Stroke, Ui, vec2};

fn folder_field() -> egui::Id {
    egui::Id::unique("mcp-import-folder")
}

fn card(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.field)
        .corner_radius(8)
        .stroke(Stroke::new(1., p.muted_dim.gamma_multiply(0.42)))
        .inner_margin(13)
}
fn caption(ui: &mut Ui, p: &Palette, s: impl Into<String>) {
    ui.label(RichText::new(s).size(12.5).color(p.muted));
}
fn heading(ui: &mut Ui, s: impl Into<String>) {
    ui.label(RichText::new(s).strong().size(17.));
}
fn line(ui: &mut Ui, p: &Palette, key: impl Into<String>, value: impl Into<String>) {
    ui.horizontal(|ui| {
        caption(ui, p, key);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(value).strong()).truncate());
        });
    });
}
fn meter(ui: &mut Ui, p: &Palette, ratio: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.), egui::Sense::hover());
    ui.painter().rect_filled(rect, 3, p.raised);
    if ratio > 0. {
        let mut fill = rect;
        fill.set_width((rect.width() * ratio.min(1.)).max(3.));
        ui.painter().rect_filled(fill, 3, p.violet_light);
    }
}
// Draw the status symbol with strokes, independent of the user's fonts.
fn mark(ui: &mut Ui, p: &Palette, status: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    let c = rect.center();
    let painter = ui.painter();
    let color = match status {
        "complete" => p.success,
        "failed" => p.rose,
        "cancelled" => p.amber,
        "running" => p.violet_light,
        _ => p.muted_dim,
    };
    painter.circle_filled(c, size * 0.48, color);
    let pen = Stroke::new((size * 0.095).max(1.4), p.field);
    let at = |x, y| c + vec2(x, y) * size;
    match status {
        "complete" => {
            painter.line_segment([at(-0.2, 0.), at(-0.05, 0.15)], pen);
            painter.line_segment([at(-0.05, 0.15), at(0.21, -0.14)], pen);
        }
        "failed" | "cancelled" => {
            painter.line_segment([at(0., -0.23), at(0., 0.06)], pen);
            painter.circle_filled(at(0., 0.21), pen.width * 0.55, p.field);
        }
        _ => {
            painter.circle_filled(c, size * 0.2, p.field);
        }
    }
}
fn title(status: &str) -> String {
    match status {
        "complete" => tr!("mcp-done"),
        "failed" => tr!("mcp-failed"),
        "cancelled" => tr!("mcp-cancelled"),
        _ => tr!("mcp-running"),
    }
    .to_string()
}
fn package(ui: &mut Ui, p: &Palette, row: &Row, n: usize, state: &str) {
    let label = if row.done { "complete" } else { state };
    let (rect, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), egui::Sense::click());
    let id = ui.make_persistent_id(("mcp-row", n));
    let mut expanded = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if hit.clicked() {
        expanded = !expanded;
        ui.data_mut(|d| d.insert_temp(id, expanded));
    }
    if hit.hovered() || expanded {
        ui.painter().rect_filled(rect, 5, p.raised);
    }
    let y = rect.center().y;
    let x = rect.left();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(egui::pos2(x + 5., y - 7.), vec2(14., 14.))));
    mark(&mut child, p, label, 14.);
    let paint = ui.painter();
    let font = egui::FontId::proportional(13.);
    let clip = rect.intersect(egui::Rect::from_min_max(rect.min, egui::pos2(rect.right() - 78., rect.bottom())));
    paint.with_clip_rect(clip).text(
        egui::pos2(x + 27., y),
        egui::Align2::LEFT_CENTER,
        format!("{}   {}", n + 1, row.name),
        font.clone(),
        p.ink,
    );
    let li = row.land_impact.map(|v| format!("{v:.1}")).unwrap_or_default();
    paint.text(egui::pos2(rect.right() - 24., y), egui::Align2::RIGHT_CENTER, li, font, p.muted);
    let c = egui::pos2(rect.right() - 11., y);
    let d = if expanded { -1. } else { 1. };
    for x in [-3., 3.] {
        paint.line_segment([c + vec2(x, -1.5 * d), c + vec2(0., 1.5 * d)], Stroke::new(1.3, p.muted));
    }
    hit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&row.name);
    if expanded {
        ui.indent(id, |ui| {
            let [x, y, z] = row.position;
            ui.monospace(format!("X {x:.2}    Y {y:.2}    Z {z:.2}"));
            if let Some(object) = row.object
                && ui.link(tr!("mcp-copy-id")).clicked()
            {
                ui.ctx().copy_text(object.to_string())
            }
            if row.faces > 0 {
                line(ui, p, tr!("mcp-faces"), row.faces.to_string());
            }
            if !row.scripts.is_empty() {
                line(ui, p, tr!("mcp-scripts"), row.scripts.len().to_string());
            }
            if !row.removed.is_empty() {
                line(ui, p, tr!("mcp-removed"), row.removed.len().to_string());
            }
            if row.sorted > 0 {
                line(ui, p, tr!("mcp-sorted"), row.sorted.to_string());
            }
            if row.reserved > 0 {
                line(ui, p, tr!("mcp-spend"), format!("L$ {}", row.reserved));
            }
        });
    }
}

fn receipt(ui: &mut Ui, p: &Palette, r: &Report) {
    let done = r.packages.iter().filter(|v| v.done).count();
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 4.;
        ui.add_space(4.);
        mark(ui, p, &r.status, 35.);
        ui.add_space(4.);
        heading(ui, title(&r.status));
        caption(
            ui,
            p,
            format!(
                "{}  ·  {}",
                r.name,
                tr!("mcp-progress", done = done.to_string(), total = r.packages.len().to_string())
            ),
        );
        if r.demo {
            ui.label(RichText::new(tr!("mcp-demo")).color(p.amber).size(12.));
        }
    });
    if r.status == "running" {
        meter(ui, p, done as f32 / r.packages.len() as f32);
        line(ui, p, tr!("mcp-stage"), format!("{}  /  {}", r.packages[r.index].name, r.phase));
    }
    if let Some(error) = &r.error {
        let reason = match error.as_str() {
            "transform_denied" | "transform_refused" => tr!("mcp-transform-error").to_owned(),
            "cancelled" => tr!("mcp-cancelled").to_owned(),
            "user_editing_linkset" => tr!("mcp-edit-error").to_owned(),
            "rez_identity_unconfirmed_check_world" | "ambiguous_rez_check_world" | "rez_properties_unavailable" => {
                tr!("mcp-rez-error").to_owned()
            }
            "budget_exceeded" => tr!("mcp-cost-error").to_owned(),
            "land_impact_missing" | "land_impact_unavailable" | "land_impact_timeout" => tr!("mcp-cost-unknown").to_owned(),
            "placement_readback_unavailable" => tr!("mcp-position-error").to_owned(),
            "placement_mismatch" => tr!("mcp-position-mismatch").to_owned(),
            _ => error.replace('_', " "),
        };
        ui.colored_label(p.rose, format!("{}  /  {}", r.packages[r.index].name, reason))
            .on_hover_text(error);
        if let Some(errors) = r.detail.as_ref().and_then(|d| d["errors"].as_array()) {
            for e in errors.iter().take(4) {
                ui.monospace(e.as_str().unwrap_or_default());
            }
        }
    }
    ui.add_space(5.);
    card(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        line(
            ui,
            p,
            tr!("mcp-li"),
            r.land_impact.map(|n| format!("{n:.1}")).unwrap_or_else(|| "–".into()),
        );
        widgets::divider(ui, p);
        ui.spacing_mut().item_spacing.y = 1.;
        for (n, row) in r.packages.iter().enumerate() {
            package(
                ui,
                p,
                row,
                n,
                if r.index == n && r.status != "complete" {
                    &r.status
                } else {
                    "pending"
                },
            );
        }
    });
    ui.spacing_mut().item_spacing.y = 3.;
    caption(ui, p, tr!("mcp-inspect"));
    ui.add_space(4.);
    let total_removed: usize = r.packages.iter().map(|s| s.removed.len()).sum();
    let total_sorted: usize = r.packages.iter().map(|s| s.sorted).sum();
    if total_removed > 0 {
        line(ui, p, tr!("mcp-removed"), total_removed.to_string());
    }
    if total_sorted > 0 {
        line(
            ui,
            p,
            tr!("mcp-sorted"),
            format!("{}  ·  {total_sorted}", r.folder.as_deref().unwrap_or_default()),
        );
    }
    if r.status != "running" {
        ui.add_space(3.);
        ui.horizontal(|ui| {
            let (color, label) = match r.saved {
                Some(true) => (p.success, tr!("mcp-saved")),
                Some(false) => (p.amber, tr!("mcp-save-failed")),
                None => (p.muted, tr!("mcp-saving")),
            };
            ui.colored_label(color, label);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.monospace(code(r.job));
            });
        });
    }
}
fn build_title(status: &str) -> String {
    match status {
        "complete" => tr!("mcp-build-complete"),
        "failed" => tr!("mcp-failed"),
        "cancelled" => tr!("mcp-build-stopped"),
        _ => tr!("mcp-build-active"),
    }
    .to_string()
}

fn build_image(ui: &mut Ui, texture: &egui::TextureHandle, max_height: f32) {
    let size = texture.size_vec2();
    let factor = (ui.available_width() / size.x).min(max_height / size.y).min(1.);
    ui.image((texture.id(), size * factor));
}

fn interactive_receipt(ui: &mut Ui, p: &Palette, s: &Panel, r: &Report, b: &super::interactive::Build) {
    ui.horizontal_wrapped(|ui| {
        mark(ui, p, &r.status, 22.);
        heading(ui, &r.name);
        if r.demo {
            ui.label(RichText::new(tr!("mcp-demo")).color(p.amber).size(12.));
        }
    });
    line(
        ui,
        p,
        build_title(&r.status),
        b.progress.map(|v| format!("{v}%")).unwrap_or_else(|| code(r.job)),
    );
    if let Some(percent) = b.progress {
        meter(ui, p, f32::from(percent) / 100.);
    }
    if !b.summary.is_empty() {
        ui.label(RichText::new(&b.summary).strong());
    } else if !r.phase.is_empty() {
        ui.label(RichText::new(&r.phase).color(p.violet_pale));
    }
    if let Some(job) = s
        .job
        .as_ref()
        .filter(|job| s.live.get(&job.session).is_some_and(|v| v.job == r.job))
    {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!("{}  {}", job.activity.title(), job.activity.subject));
        });
    }
    let preview = s.pictures.iter().find(|(id, _, _)| b.steps.iter().any(|e| e.id == *id));
    card(p).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().interact_size.y = 17.;
        ui.spacing_mut().item_spacing = vec2(22., 3.);
        ui.columns(2, |col| {
            let suffix = if b.objects_truncated { "+" } else { "" };
            line(&mut col[0], p, tr!("mcp-build-actions"), b.actions.to_string());
            line(&mut col[0], p, tr!("mcp-act-objects"), format!("{}{suffix}", b.objects.len()));
            let stats = if preview.is_some() { 0 } else { 1 };
            line(&mut col[stats], p, tr!("mcp-build-spent"), format!("L$ {}", b.spent));
            line(&mut col[stats], p, tr!("mcp-act-errors"), b.failed.to_string());
            if b.screenshots > 0 {
                line(&mut col[0], p, tr!("mcp-build-images"), b.screenshots.to_string());
            }
            if let Some((_, _, texture)) = preview {
                col[1].vertical_centered(|ui| build_image(ui, texture, 98.));
            }
        });
        if b.reserved > b.spent {
            line(ui, p, tr!("mcp-build-unconfirmed"), format!("L$ {}", b.reserved - b.spent));
        }
    });
    if r.status != "running" {
        caption(
            ui,
            p,
            match r.saved {
                Some(true) => tr!("mcp-saved"),
                Some(false) => tr!("mcp-save-failed"),
                None => tr!("mcp-saving"),
            },
        );
    }
    if !b.objects.is_empty() {
        egui::CollapsingHeader::new(tr!("mcp-build-targets")).show(ui, |ui| {
            for id in &b.objects {
                if ui.link(id.to_string()).on_hover_text(tr!("mcp-copy-id")).clicked() {
                    ui.ctx().copy_text(id.to_string());
                }
            }
        });
    }
    let key = ui.make_persistent_id("visible-steps");
    let count = ui.data(|d| d.get_temp::<usize>(key)).unwrap_or(30);
    for step in b.steps.iter().take(count) {
        ui.push_id(step.id, |ui| {
            widgets::divider(ui, p);
            let update = step.action == "update_build";
            let title = if update {
                tr!("mcp-build-update").to_string()
            } else {
                super::activity::title(&step.action)
            };
            let when = chrono::DateTime::from_timestamp_millis(step.at)
                .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                .unwrap_or_default();
            ui.horizontal(|ui| {
                mark(
                    ui,
                    p,
                    if step.error.is_some() {
                        "failed"
                    } else if update {
                        "running"
                    } else {
                        "complete"
                    },
                    14.,
                );
                ui.strong(title);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| caption(ui, p, when));
            });
            if !step.subject.is_empty() {
                ui.label(RichText::new(&step.subject).color(p.violet_pale));
            }
            if !step.description.is_empty() {
                if update {
                    ui.label(&step.description);
                } else {
                    caption(ui, p, &step.description);
                }
            }
            if let Some(error) = &step.error {
                ui.colored_label(p.rose, error.replace('_', " "));
            }
            if !step.objects.is_empty() || step.screenshot.is_some() || step.screenshot_error.is_some() {
                egui::CollapsingHeader::new(tr!("mcp-act-details")).show(ui, |ui| {
                    for id in &step.objects {
                        if ui.link(id.to_string()).on_hover_text(tr!("mcp-copy-id")).clicked() {
                            ui.ctx().copy_text(id.to_string());
                        }
                    }
                    if let Some([w, h]) = step.screenshot {
                        caption(ui, p, format!("{}   {w} × {h}", tr!("mcp-act-screenshot")));
                        if let Some((_, _, texture)) = s.pictures.iter().find(|(id, _, _)| *id == step.id) {
                            build_image(ui, texture, 280.);
                        }
                    }
                    if let Some(reason) = &step.screenshot_error {
                        caption(ui, p, format!("{}   {}", tr!("mcp-act-screenshot"), reason.replace('_', " ")));
                    }
                });
            }
        });
    }
    if b.steps.len() > count && ui.button(tr!("mcp-build-more")).clicked() {
        ui.data_mut(|d| d.insert_temp(key, count + 30));
    } else if b.steps.len() <= count && b.omitted > 0 {
        caption(ui, p, tr!("mcp-build-truncated"));
    }
}

fn builds(ui: &mut Ui, p: &Palette, s: &mut Panel) {
    let mut active: Vec<_> = s.live.values().chain(s.run.iter().map(|v| &v.report)).collect();
    active.sort_by_key(|r| std::cmp::Reverse(r.started));
    if let Some(id) = s.selected {
        if let Some(r) = active.iter().copied().chain(&s.archive.rows).find(|r| r.job == id) {
            ui.push_id(id, |ui| match &r.interactive {
                Some(b) => interactive_receipt(ui, p, s, r, b),
                None => receipt(ui, p, r),
            });
            return;
        }
        s.selected = None;
    }
    if active.is_empty() && s.archive.rows.is_empty() {
        ui.add_space(38.);
        ui.vertical_centered(|ui| {
            heading(ui, tr!("mcp-no-builds"));
            caption(ui, p, tr!("mcp-no-builds-note"));
        });
        return;
    }
    heading(ui, tr!("mcp-receipts"));
    for r in active.into_iter().chain(&s.archive.rows) {
        let when = chrono::DateTime::from_timestamp_millis(r.started)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%d %b  %H:%M").to_string())
            .unwrap_or_default();
        let rect = card(p)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    mark(ui, p, &r.status, 20.);
                    ui.strong(&r.name);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| caption(ui, p, when));
                });
                if let Some(b) = &r.interactive {
                    line(
                        ui,
                        p,
                        build_title(&r.status),
                        format!("{}  {}   ·   L$ {}", tr!("mcp-build-actions"), b.actions, b.spent),
                    );
                    if let Some(percent) = b.progress {
                        meter(ui, p, f32::from(percent) / 100.);
                    }
                    let note = if b.summary.is_empty() { &r.phase } else { &b.summary };
                    if !note.is_empty() {
                        ui.add(egui::Label::new(RichText::new(note).color(p.muted)).truncate())
                            .on_hover_text(note);
                    }
                } else {
                    line(
                        ui,
                        p,
                        title(&r.status),
                        r.land_impact.map(|v| format!("{v:.1} LI")).unwrap_or_else(|| code(r.job)),
                    );
                }
            })
            .response
            .rect;
        if ui
            .interact(rect, ui.scope_id().with(r.job), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            s.selected = Some(r.job);
        }
    }
}
fn session(ui: &mut Ui, p: &Palette, s: &mut Panel) {
    let online = s.server.is_some();
    if let Some((id, _)) = s.pairing {
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                heading(ui, tr!("mcp-pending"));
                ui.label(RichText::new(code(id)).monospace().size(27.).color(p.violet_pale));
                caption(ui, p, tr!("mcp-match"));
            });
            caption(ui, p, tr!("mcp-act-notice"));
            caption(ui, p, tr!("mcp-preview-notice"));
            if !s.root.trim().is_empty() {
                caption(ui, p, tr!("mcp-folder-access"));
            }
            if s.journal.can_remember() {
                ui.checkbox(&mut s.journal.remember, tr!("mcp-remember"));
                caption(ui, p, tr!("mcp-output-policy"));
            }
            ui.add_space(6.);
            ui.horizontal(|ui| {
                let size = vec2((ui.available_width() - ui.spacing().item_spacing.x) * 0.5, 32.);
                if widgets::flat_button_sized(ui, p, tr!("mcp-deny").as_ref(), size).clicked() {
                    s.pairing = None;
                }
                if widgets::primary_button_sized(ui, p, tr!("mcp-allow").as_ref(), size).clicked() {
                    s.journal.approve(id);
                    s.clients.push(id);
                    s.pairing = None;
                }
            });
        });
    }
    if online && s.clients.is_empty() && s.pairing.is_none() {
        heading(ui, tr!("mcp-pair"));
        caption(ui, p, tr!("mcp-wait"));
    }
    if !s.clients.is_empty() {
        line(
            ui,
            p,
            tr!("mcp-paired"),
            s.clients.iter().map(|id| code(*id)).collect::<Vec<_>>().join("   "),
        );
    }
    if !online {
        caption(ui, p, tr!("mcp-summary"));
        caption(ui, p, tr!("mcp-act-notice"));
    }
    ui.checkbox(&mut s.control_access, tr!("mcp-control-access"));
    ui.checkbox(&mut s.outfit_access, tr!("mcp-outfit-access"));
    ui.checkbox(&mut s.shape_access, tr!("mcp-shape-access"));
    if s.shape_access {
        caption(ui, p, tr!("mcp-shape-notice"));
    }
    ui.checkbox(&mut s.hud_access, tr!("mcp-hud-access"));
    if s.hud_access {
        caption(ui, p, tr!("mcp-hud-notice"));
    }
    if s.journal.has_keys() {
        if online {
            if ui.button(tr!("mcp-pause")).clicked() {
                s.pause = true;
            }
        } else if ui.button(tr!("mcp-forget")).clicked() {
            s.journal.revoke();
        }
    }
    if s.journal.failed {
        ui.colored_label(p.rose, tr!("mcp-trust-failed"));
    }
    ui.add_space(6.);
    card(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let available = if online { s.remaining } else { s.limit };
        ui.horizontal(|ui| {
            ui.strong(tr!("mcp-spend"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if online {
                    ui.label(RichText::new(format!("L$ {available}  /  {}", s.limit)).strong().color(p.teal));
                } else {
                    ui.add(egui::DragValue::new(&mut s.limit).prefix("L$ ").range(0..=i32::MAX));
                }
            });
        });
        if online && s.limit > 0 {
            meter(ui, p, available as f32 / s.limit as f32);
            caption(
                ui,
                p,
                tr!("mcp-remaining", left = available.to_string(), limit = s.limit.to_string()),
            );
        } else if s.limit == 0 {
            caption(ui, p, tr!("mcp-no-spend"));
        } else {
            caption(ui, p, tr!("mcp-limit"));
        }
        widgets::divider(ui, p);
        ui.horizontal(|ui| {
            ui.label(tr!("mcp-background"));
            ui.add(egui::DragValue::new(&mut s.fps_target).range(0..=120).suffix(" FPS"));
        });
        caption(ui, p, tr!("mcp-background-note"));
        widgets::divider(ui, p);
        ui.strong(tr!("mcp-assets"));
        if online {
            if s.root.trim().is_empty() {
                caption(ui, p, tr!("mcp-no-folder"));
            } else {
                ui.add(egui::Label::new(&s.root).truncate()).on_hover_text(&s.root);
            }
        } else {
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 102.).max(80.);
                ui.add(
                    egui::TextEdit::singleline(&mut s.root)
                        .id(folder_field())
                        .desired_width(w)
                        .hint_text(tr!("mcp-no-folder")),
                )
                .on_hover_text(tr!("mcp-folder"));
                if ui.add_enabled(s.picker.is_none(), egui::Button::new(tr!("mcp-browse"))).clicked() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    s.picker = Some(rx);
                    let ctx = ui.ctx().clone();
                    let title = tr!("mcp-assets").to_string();
                    let _ = std::thread::Builder::new().name("mcp-choose-folder".into()).spawn(move || {
                        let _ = tx.send(rfd::FileDialog::new().set_title(title).pick_folder());
                        ctx.request_repaint();
                    });
                }
            });
            caption(ui, p, tr!("mcp-folder-access"));
        }
        widgets::divider(ui, p);
        ui.horizontal(|ui| {
            ui.strong(tr!("mcp-port"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if online {
                    ui.monospace(format!("127.0.0.1:{}", s.port));
                } else {
                    ui.add(egui::DragValue::new(&mut s.port).range(1024..=65535));
                    ui.monospace("127.0.0.1");
                }
            });
        });
    });
    ui.add_space(5.);
    caption(ui, p, tr!("mcp-allow-note"));
    if !online {
        ui.add_space(6.);
        widgets::divider(ui, p);
        ui.strong(tr!("mcp-pair"));
        caption(ui, p, tr!("mcp-connect-help"));
    }
    if online {
        caption(ui, p, tr!("mcp-warning"));
    }
    if s.failed {
        ui.colored_label(p.rose, tr!("mcp-bind-failed"));
    }
}

impl App {
    pub(in crate::app) fn mcp_window(&mut self, ctx: &egui::Context, p: &Palette) {
        if !self.panels.mcp {
            return;
        }
        let agent = self.world.agent_id;
        let account = (!self.demo && !agent.is_nil()).then_some(agent);
        if let Some(account) = account {
            self.mcp.journal.open(account, self.world.inventory.root);
        }
        let previous_root = self.mcp.root.clone();
        self.mcp.restore_folder(account, &self.settings.mcp_import_folders);
        let ready = self.mcp_ready();
        let restricted = !ready || self.world.rlva.has("showinv");
        let (stop, cancel) = self.mcp.show(ctx, p, &mut self.panels.mcp, agent, ready, restricted);
        if self.mcp.root != previous_root {
            self.script_watch.stop_mcp();
        }
        // Commit a typed path on blur, close or Start, and a picked path when the chooser returns.
        if (self.mcp.server.is_some() || !self.panels.mcp || !ctx.memory(|m| m.has_focus(folder_field())))
            && self.mcp.remember_folder(&mut self.settings.mcp_import_folders)
        {
            self.settings.save();
        }
        if cancel {
            let active = self
                .mcp
                .live
                .iter()
                .find(|(_, r)| Some(r.job) == self.mcp.selected)
                .map(|(id, r)| (*id, r.job));
            if let Some((id, job)) = active {
                self.mcp_close_build(id, job, super::interactive::Outcome::Cancelled, String::new());
            } else {
                self.mcp_cancel()
            }
        }
        if stop || std::mem::take(&mut self.mcp.pause) {
            if stop {
                self.mcp.journal.revoke();
            }
            self.mcp_stop()
        }
    }
}

fn activity(ui: &mut Ui, p: &Palette, s: &Panel) {
    let entries = s.job.iter().map(|job| &job.activity).chain(s.history.iter());
    if s.job.is_none() && s.history.is_empty() {
        caption(ui, p, tr!("mcp-no-events"));
    }
    for entry in entries {
        ui.push_id(entry.id, |ui| {
            card(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    mark(ui, p, entry.status, 16.);
                    ui.strong(entry.title());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        caption(ui, p, &entry.when);
                    });
                });
                if !entry.subject.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&entry.subject).strong().color(p.violet_pale)).wrap());
                }
                if !entry.info.is_empty() {
                    let color = if entry.status == "failed" { p.rose } else { p.muted };
                    ui.add(egui::Label::new(RichText::new(entry.info.join("  ·  ")).color(color).size(12.5)).wrap());
                }
                egui::CollapsingHeader::new(tr!("mcp-act-details")).show(ui, |ui| {
                    ui.monospace(format!("{}   aurora_{}", entry.client, entry.method));
                    for detail in &entry.details {
                        ui.add(egui::Label::new(detail).wrap());
                    }
                });
            });
        });
    }
}

impl Panel {
    fn show(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        open: &mut bool,
        agent: uuid::Uuid,
        ready: bool,
        restricted: bool,
    ) -> (bool, bool) {
        let s = self;
        if let Some(rx) = &s.picker {
            match rx.try_recv() {
                Ok(path) => {
                    if let Some(path) = path {
                        s.root = path.to_string_lossy().to_string()
                    }
                    s.picker = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => s.picker = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let work = crate::ui::layout::work_area(ctx);
        let pos = egui::pos2(work.left() + 60., work.top() + 56.);
        let mut window = Floater::new("mcp", tr!("mcp-title"), pos, vec2(464., 632.))
            .margin(egui::Margin::same(16))
            .steady_size();
        window.min_size = vec2(370., 340.);
        let (mut stop, mut cancel) = (false, false);
        window.show(ctx, p, open, |ui| {
            let online = s.server.is_some();
            let (color, label) = if !online {
                (p.muted, tr!("mcp-offline"))
            } else if s.clients.is_empty() {
                (p.amber, tr!("mcp-listening"))
            } else {
                (p.success, tr!("mcp-connected"))
            };
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(14., 20.), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 4.5, color);
                ui.label(RichText::new(label).strong().size(15.));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if online && s.tab != 0 {
                        if ui.small_button(tr!("mcp-stop")).clicked() {
                            stop = true;
                        }
                    } else {
                        caption(ui, p, tr!("mcp-local"));
                    }
                });
            });
            ui.add_space(8.);
            widgets::stretched_tabs(
                ui,
                p,
                &mut s.tab,
                &[(tr!("mcp-session"), true), (tr!("mcp-builds"), true), (tr!("mcp-activity"), true)],
            );
            ui.add_space(8.);
            let detail = s.tab == 1 && s.selected.is_some();
            // The body can scroll all the way down to the actual footer even
            // at large text sizes. It cannot force the window to grow.
            let (mut body, footer) = widgets::above_footer(ui);
            egui::ScrollArea::vertical()
                .id_salt(("mcp-body", s.tab, s.selected))
                .max_height(body.available_height())
                .auto_shrink([false, false])
                .show(&mut body, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.;
                    match s.tab {
                        0 => session(ui, p, s),
                        1 if restricted => caption(ui, p, tr!("mcp-locked")),
                        1 => builds(ui, p, s),
                        _ if restricted => caption(ui, p, tr!("mcp-locked")),
                        _ => activity(ui, p, s),
                    }
                });
            footer.show(ui, |ui| {
                if detail || s.tab == 0 {
                    ui.add_space(9.);
                    let size = vec2(ui.available_width(), 35.);
                    if s.tab == 0 {
                        if online {
                            stop = widgets::danger_button_sized(ui, p, tr!("mcp-stop").as_ref(), size).clicked();
                        } else {
                            ui.add_enabled_ui(ready && s.picker.is_none() && s.run.is_none(), |ui| {
                                if widgets::primary_button_sized(ui, p, tr!("mcp-start").as_ref(), size).clicked() {
                                    match wire::Server::start(s.port, ctx.clone()) {
                                        Ok(server) => {
                                            s.history.clear();
                                            s.started = std::time::SystemTime::now();
                                            s.remaining = s.limit;
                                            s.agent = agent;
                                            s.server = Some(server);
                                            s.failed = false;
                                        }
                                        Err(_) => s.failed = true,
                                    }
                                }
                            });
                        }
                    } else if detail {
                        ui.horizontal(|ui| {
                            let running = s.run.as_ref().is_some_and(|r| Some(r.report.job) == s.selected);
                            let tracking = s.live.iter().any(|(id, r)| {
                                Some(r.job) == s.selected
                                    && s.job.as_ref().is_none_or(|j| j.session != *id)
                                    && s.run.as_ref().is_none_or(|j| j.session != *id)
                            });
                            let width = if running || tracking {
                                (size.x - ui.spacing().item_spacing.x) * 0.5
                            } else {
                                size.x
                            };
                            if running && widgets::danger_button_sized(ui, p, tr!("mcp-cancel").as_ref(), vec2(width, size.y)).clicked() {
                                cancel = true;
                            }
                            if tracking
                                && widgets::flat_button_sized(ui, p, tr!("mcp-build-end").as_ref(), vec2(width, size.y))
                                    .on_hover_text(tr!("mcp-build-end-note"))
                                    .clicked()
                            {
                                cancel = true;
                            }
                            if widgets::primary_button_sized(ui, p, tr!("mcp-back").as_ref(), vec2(width, size.y)).clicked() {
                                s.selected = None;
                            }
                        });
                    }
                }
            });
        });
        (stop, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widgets::elide_tests::Frames;
    use egui::{Event, PointerButton};

    #[test]
    fn mcp_can_grow_and_shrink_and_keeps_the_footer_on_screen() {
        for scale in [1.0, 1.4] {
            let mut frames = Frames::new();
            let theme = crate::theme::Theme::default();
            theme.apply(&frames.ctx, scale);
            crate::ui::fonts::apply(&frames.ctx, crate::ui::fonts::DEFAULT);
            let p = theme.palette();
            let mut panel = Panel::default();
            let mut open = true;
            let mut frame = |tab, events| {
                panel.tab = tab;
                let texts = frames.run(events, |ui| {
                    panel.show(ui.ctx(), &p, &mut open, uuid::Uuid::nil(), true, false);
                });
                let rect = frames.ctx.memory(|m| m.area_rect(egui::Id::unique("mcp")).unwrap());
                (rect, texts)
            };
            let press = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            for tab in [0, 1, 2] {
                for _ in 0..10 {
                    frame(tab, vec![]);
                }
                for goal in [vec2(610., 700.), vec2(390., 360.)] {
                    let rect = frame(tab, vec![]).0;
                    let from = rect.right_bottom() - vec2(6., 6.);
                    let to = from + (goal - rect.size());
                    frame(tab, vec![Event::PointerMoved(from)]);
                    frame(tab, vec![press(from, true)]);
                    frame(tab, vec![Event::PointerMoved(to)]);
                    frame(tab, vec![press(to, false)]);
                    for _ in 0..15 {
                        frame(tab, vec![]);
                    }
                    let (size, texts) = frame(tab, vec![]);
                    assert!(
                        (size.size() - goal).length() < 3.0,
                        "tab {tab}, scale {scale}: {size:?} wanted {goal:?}"
                    );
                    if tab == 0 {
                        assert!(
                            texts
                                .iter()
                                .any(|t| t.source == tr!("mcp-start") && t.rect.bottom() <= size.bottom())
                        );
                    }
                }
            }
        }
    }
}
