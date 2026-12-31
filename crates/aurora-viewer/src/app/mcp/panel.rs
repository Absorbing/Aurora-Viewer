//! Pairing and spending controls belong to the person in the viewer.
use super::{App, code, wire};
use crate::ui::widgets::{self, Floater};
use aurora_i18n::tr;

impl App {
    pub(in crate::app) fn mcp_window(&mut self, ctx: &egui::Context, p: &crate::theme::Palette) {
        if !self.panels.mcp {
            return;
        }
        let agent = self.world.agent_id;
        let ready = self.mcp_ready();
        let mut stopping = false;
        let panel = &mut self.mcp;
        let work = crate::ui::layout::work_area(ctx);
        let pos = egui::pos2(work.left() + 60.0, work.top() + 70.0);
        Floater::new("mcp", tr!("mcp-title"), pos, egui::vec2(440.0, 470.0)).show(ctx, p, &mut self.panels.mcp, |ui| {
            if panel.server.is_none() {
                ui.label(tr!("mcp-summary"));
                ui.horizontal(|ui| {
                    ui.label(tr!("mcp-port"));
                    ui.add(egui::DragValue::new(&mut panel.port).range(1024..=65535));
                });
                ui.horizontal(|ui| {
                    ui.label(tr!("mcp-limit"));
                    ui.add(egui::DragValue::new(&mut panel.limit).range(0..=i32::MAX));
                });
                ui.label(tr!("mcp-folder"));
                ui.add(egui::TextEdit::singleline(&mut panel.root).desired_width(f32::INFINITY));
                if panel.failed {
                    ui.label(tr!("mcp-bind-failed"));
                }
                ui.add_enabled_ui(ready, |ui| {
                    if widgets::primary_button_sized(ui, p, tr!("mcp-start"), egui::vec2(180.0, 32.0)).clicked() {
                        match wire::Server::start(panel.port, ctx.clone()) {
                            Ok(server) => {
                                panel.history.clear();
                                panel.started = std::time::SystemTime::now();
                                panel.remaining = panel.limit;
                                panel.agent = agent;
                                panel.server = Some(server);
                                panel.failed = false;
                            }
                            Err(_) => panel.failed = true,
                        }
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                ui.strong(format!("127.0.0.1:{}", panel.port));
                if ui.button(tr!("mcp-stop")).clicked() {
                    stopping = true;
                }
            });
            if stopping {
                return;
            }
            ui.label(tr!(
                "mcp-remaining",
                left = panel.remaining.to_string(),
                limit = panel.limit.to_string()
            ));
            ui.label(tr!("mcp-warning"));
            widgets::divider(ui, p);
            if let Some((session, _)) = panel.pairing {
                ui.label(tr!("mcp-match"));
                ui.horizontal(|ui| {
                    ui.monospace(code(session));
                    if ui.button(tr!("mcp-allow")).clicked() {
                        panel.clients.push(session);
                        panel.pairing = None;
                    }
                    if ui.button(tr!("mcp-deny")).clicked() {
                        panel.pairing = None;
                    }
                });
            } else if panel.clients.is_empty() {
                ui.label(tr!("mcp-wait"));
            }
            for client in &panel.clients {
                ui.monospace(format!("{}   {}", tr!("mcp-paired"), code(*client)));
            }
            widgets::divider(ui, p);
            ui.strong(tr!("mcp-activity"));
            if let Some(job) = &panel.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.monospace(format!("{}   {}", code(job.session), job.method));
                });
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                for line in &panel.history {
                    ui.monospace(line);
                }
            });
        });
        if stopping {
            self.mcp_stop();
        }
    }
}
