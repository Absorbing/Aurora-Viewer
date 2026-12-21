//! One request at a time. Poll jobs on the frame thread and correlate every
//! quote and receipt with the queue that submitted it, including in demo.
mod objects;

use super::{App, Reply, error};
use crate::imports::{Choice, Entry, Imports, Source, agent::Spec, land_impact::Weights};
use aurora_net::NetCommand;
use aurora_net::inventory::upload::{Error, Kind, Receipt, Request};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Surface {
    Texture,
    Material,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Upload { spec: Spec, max_cost: Option<i32> },
    Inspect { object: Uuid },
    Apply { object: Uuid, item: Uuid, face: u8, kind: Surface },
    Rez { item: Uuid, position: [f32; 3] },
    Transform {
        object: Uuid,
        position: Option<[f32; 3]>,
        rotation: Option<[f32; 4]>,
        scale: Option<[f32; 3]>,
    },
    Link { objects: Vec<Uuid> },
}

pub(super) struct Job {
    reply: Sender<Reply>,
    agent: Uuid,
    region: Option<(u32, u32)>,
    began: Instant,
    work: Work,
}

enum Work {
    Import(Box<Import>),
    Object(objects::Edit),
}

struct Import {
    loading: Option<Receiver<Result<Entry, String>>>,
    queue: Imports,
    cap: Option<i32>,
    started: bool,
    reserved: i32,
    waiting: Option<Uuid>,
    failure: Option<String>,
    items: Vec<Uuid>,
    done: Option<Uuid>,
    weights: Option<Value>,
}

enum Step {
    Wait,
    Send(NetCommand),
    Finish(Value),
}

fn reserve(remaining: &mut i32, reserved: &mut i32, cap: i32, cost: i32) -> Result<(), String> {
    let next = reserved.checked_add(cost).ok_or("budget_exceeded")?;
    if cost < 0 || cost > *remaining || next > cap {
        return Err("budget_exceeded".into());
    }
    *reserved = next;
    *remaining -= cost;
    Ok(())
}

impl Import {
    fn new(app: &App, spec: Spec, cap: Option<i32>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut prefs = app.settings.imports.clone();
        prefs.use_default_folders = true;
        let mut queue = Imports::default();
        queue.load_preferences = prefs.clone();
        let wake = app.egui_ctx.clone();
        app.scene.jobs.execute(move || {
            let _ = tx.send(spec.load(prefs));
            wake.request_repaint();
        });
        Self {
            loading: Some(rx),
            queue,
            cap,
            started: false,
            reserved: 0,
            waiting: None,
            failure: None,
            items: Vec::new(),
            done: None,
            weights: None,
        }
    }

    fn quote(&self) -> Option<&aurora_net::inventory::mesh_upload::Quote> {
        match self.queue.entries.first()?.source.as_ref()? {
            Source::Mesh(draft) => draft.quote.as_ref(),
            _ => None,
        }
    }

    fn poll(&mut self, app: &App, remaining: &mut i32) -> Result<Step, String> {
        if let Some(reason) = self.failure.take() {
            return Err(reason);
        }
        if let Some(id) = self.done {
            return Ok(Step::Finish(json!({"ok":true,"item":id,"cost":self.queue.spent})));
        }
        if self.waiting.is_some() {
            return Ok(Step::Wait);
        }
        if let Some(rx) = &self.loading {
            let mut entry = match rx.try_recv() {
                Err(TryRecvError::Empty) => return Ok(Step::Wait),
                Err(TryRecvError::Disconnected) => return Err("import_worker_stopped".into()),
                Ok(result) => result?,
            };
            self.loading = None;
            let id = entry.id;
            let kind = entry.source.as_ref().ok_or("missing_asset")?.kind();
            entry.folder = Imports::default_folder(&app.world, &app.settings.inventory, kind);
            self.queue.choice = Choice::of(&entry).ok_or("invalid_asset")?;
            self.queue.entries.push(entry);
            if self.queue.choice == Choice::Mesh {
                self.queue.quote_mesh(
                    id,
                    &app.egui_ctx,
                    &app.scene.jobs,
                    &app.world,
                    &app.settings.inventory,
                    app.settings.imports.permissions_for(Kind::Mesh),
                );
            }
        }
        let mut commands = self.queue.poll(&app.egui_ctx, &app.scene.jobs, &app.world, &app.settings.inventory);
        if commands.len() > 1 {
            return Err("unexpected_import_batch".into());
        }
        if let Some(cmd) = commands.pop() {
            let (id, cost) = match &cmd {
                NetCommand::QuoteMesh { request, .. } if !self.started => {
                    self.waiting = Some(*request);
                    return Ok(Step::Send(cmd));
                }
                NetCommand::UploadAsset { request, upload } => (*request, upload.expected_cost),
                NetCommand::UploadMesh { request, token } => {
                    let quote = self.quote().filter(|q| q.token == *token).ok_or("missing_quote")?;
                    (*request, quote.cost)
                }
                _ => return Err("unexpected_import_command".into()),
            };
            // Reserve before dispatch. No refund or retry on an uncertain receipt.
            if !self.started {
                return Err("unexpected_payment".into());
            }
            reserve(remaining, &mut self.reserved, self.cap.ok_or("quote_only")?, cost)?;
            self.waiting = Some(id);
            return Ok(Step::Send(cmd));
        }
        if self.started {
            return if self.queue.busy() { Ok(Step::Wait) } else { Err(self.problem()) };
        }
        if let Some(Source::Mesh(draft)) = self.queue.entries.first().and_then(|entry| entry.source.as_ref()) {
            if draft.pending.is_some() {
                return Ok(Step::Wait);
            }
            let Some(quote) = &draft.quote else {
                return Err(draft.quote_error.clone().unwrap_or_else(|| self.problem()));
            };
            self.weights = Weights::from_quote(&quote.data).map(|w| {
                json!({"land_impact":w.rounded(),"download":w.download,"physics":w.physics,"server":w.server})
            });
        }
        let prices = app.import_prices();
        let cost = self.queue.total(&prices).filter(|n| *n >= 0).ok_or("price_unavailable")?;
        let Some(cap) = self.cap else {
            return Ok(Step::Finish(json!({"ok":true,"quote":true,"cost":cost})));
        };
        if cost > cap || cost > *remaining {
            return Ok(Step::Finish(json!({"ok":false,"error":"budget_exceeded","cost":cost})));
        }
        let prefs = self.queue.load_preferences.clone();
        self.queue.start(&app.world, &app.settings.inventory, &prefs, &prices);
        if !self.queue.busy() {
            return Err(self.problem());
        }
        self.started = true;
        Ok(Step::Wait)
    }

    fn problem(&self) -> String {
        if self.queue.message.is_empty() {
            "import_failed".into()
        } else {
            self.queue.message.clone()
        }
    }
}

impl App {
    pub(super) fn begin_creator(&mut self, action: Action, reply: Sender<Reply>) {
        let Some(session) = self.agent_cli.as_ref() else { return };
        if !session.edits && !matches!(action, Action::Inspect { .. } | Action::Upload { max_cost: None, .. }) {
            let _ = reply.send(Reply::json(error("edits_disabled")));
            return;
        }
        if matches!(action, Action::Upload { max_cost: Some(n), .. } if n < 0) {
            let _ = reply.send(Reply::json(error("negative_limit")));
            return;
        }
        let work = match action {
            Action::Upload { spec, max_cost } => Work::Import(Box::new(Import::new(self, spec, max_cost))),
            other => Work::Object(objects::Edit::new(other)),
        };
        if let Some(session) = &mut self.agent_cli {
            session.creator = Some(Box::new(Job {
                reply,
                work,
                agent: self.world.agent_id,
                region: self.world.main_origin(),
                began: Instant::now(),
            }));
        }
    }

    pub(super) fn tick_creator(&mut self) -> bool {
        let Some(session) = self.agent_cli.as_mut() else { return false };
        let Some(mut job) = session.creator.take() else { return false };
        let mut remaining = session.budget;
        let step = if !self.agent_ready() || self.agent_blocked()
            || job.agent != self.world.agent_id || job.region != self.world.main_origin()
        {
            Step::Finish(error("world_changed_or_restricted"))
        } else if job.began.elapsed() > Duration::from_secs(100) {
            Step::Finish(error("timed_out_check_inventory_and_world"))
        } else {
            match &mut job.work {
                Work::Import(task) => task.poll(self, &mut remaining),
                Work::Object(edit) => edit.poll(self),
            }
            .unwrap_or_else(|reason| Step::Finish(error(&reason)))
        };
        let Some(session) = self.agent_cli.as_mut() else { return true };
        session.budget = remaining;
        match step {
            Step::Finish(mut result) => {
                if let Work::Import(task) = &job.work {
                    result["spent"] = json!(task.queue.spent);
                    result["reserved"] = json!(task.reserved);
                    result["items"] = json!(task.items);
                    result["weights"] = json!(task.weights);
                    if !task.started && let Some(quote) = task.quote() {
                        self.send(NetCommand::DiscardMeshQuote(quote.token));
                    }
                }
                result["demo"] = json!(self.demo);
                result["remaining"] = json!(remaining);
                let _ = job.reply.send(Reply::json(result));
            }
            Step::Wait => session.creator = Some(job),
            Step::Send(cmd) => {
                // Demo sends the reply synchronously.
                session.creator = Some(job);
                self.send(cmd);
            }
        }
        true
    }

    fn agent_transfer(&mut self, request: Uuid) -> Option<&mut Import> {
        let job = self.agent_cli.as_mut()?.creator.as_mut()?;
        match &mut job.work {
            Work::Import(task) if task.waiting == Some(request) => Some(task),
            _ => None,
        }
    }

    pub(in crate::app) fn agent_demo_mesh(&mut self, request: Uuid) -> Option<Request> {
        self.agent_transfer(request)?.queue.demo_mesh_request()
    }

    pub(in crate::app) fn agent_imports(&mut self, request: Uuid) -> Option<&mut Imports> {
        let task = self.agent_transfer(request)?;
        if !task.started {
            task.waiting = None;
        }
        Some(&mut task.queue)
    }

    pub(in crate::app) fn agent_receipt(&mut self, request: Uuid, result: Result<Receipt, Error>) {
        let Some(task) = self.agent_transfer(request) else { return };
        task.waiting = None;
        let last = task.queue.uploading_entry(request).is_some();
        if let Some(item) = task.queue.uploaded(request, result) {
            task.items.push(item.id);
            if last {
                task.done = Some(item.id);
            }
            self.world.inventory.add_items(vec![item]);
        } else {
            task.failure = Some(task.problem());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reserve;

    #[test]
    fn payments_respect_both_limits_including_maps() {
        let (mut budget, mut held) = (25, 0);
        reserve(&mut budget, &mut held, 20, 10).unwrap();
        assert!(reserve(&mut budget, &mut held, 20, 11).is_err());
        assert!(reserve(&mut budget, &mut held, 20, -1).is_err());
        reserve(&mut budget, &mut held, 20, 10).unwrap();
        reserve(&mut budget, &mut held, 20, 0).unwrap();
        assert_eq!((budget, held), (5, 20));
        held = 0;
        assert!(reserve(&mut budget, &mut held, 30, 6).is_err());
        assert_eq!((budget, held), (5, 0));
    }
}
