//! Private import queue. Only this job's request IDs may satisfy it.
use super::{App, Step, Work};
use crate::imports::{Choice, Entry, Imports, Source, land_impact::Weights, mcp::Spec};
use aurora_net::NetCommand;
use aurora_net::inventory::upload::{Error, Kind, Receipt, Request};
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use uuid::Uuid;

pub(super) struct Import {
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
    pub(super) fn new(app: &App, spec: Spec, cap: Option<i32>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut prefs = app.settings.imports.clone();
        prefs.use_default_folders = true;
        let mut queue = Imports::default();
        queue.load_preferences = prefs.clone();
        let sound_limit = app.imports.sound_limit;
        queue.sound_limit = sound_limit;
        let wake = app.egui_ctx.clone();
        let root = std::path::PathBuf::from(app.mcp.root.trim());
        app.scene.jobs.execute(move || {
            let _ = tx.send(spec.load_in(&root, prefs, sound_limit));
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

    pub(super) fn poll(&mut self, app: &App, remaining: &mut i32) -> Result<Step, String> {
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
                    return Ok(Step::send(cmd));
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
            return Ok(Step::send(cmd));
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
            self.weights = Weights::from_quote(&quote.data)
                .map(|w| json!({"land_impact":w.rounded(),"download":w.download,"physics":w.physics,"server":w.server}));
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

impl Import {
    pub(super) fn totals(&self, result: &mut Value) {
        result["spent"] = json!(self.queue.spent);
        result["reserved"] = json!(self.reserved);
    }
    pub(super) fn finish(&self, app: &mut App, result: &mut Value) {
        self.totals(result);
        result["items"] = json!(self.items);
        result["weights"] = json!(self.weights);
        if !self.started
            && let Some(quote) = self.quote()
        {
            app.send(NetCommand::DiscardMeshQuote(quote.token));
        }
    }
}

impl App {
    fn mcp_transfer(&mut self, request: Uuid) -> Option<&mut Import> {
        let job = self.mcp.job.as_mut()?;
        match &mut job.work {
            Work::Import(task) if task.waiting == Some(request) => Some(task),
            _ => None,
        }
    }

    pub(in crate::app) fn mcp_demo_mesh(&mut self, request: Uuid) -> Option<Request> {
        self.mcp_transfer(request)?.queue.demo_mesh_request()
    }

    pub(in crate::app) fn mcp_imports(&mut self, request: Uuid) -> Option<&mut Imports> {
        let task = self.mcp_transfer(request)?;
        if !task.started {
            task.waiting = None;
        }
        Some(&mut task.queue)
    }

    pub(in crate::app) fn mcp_receipt(&mut self, request: Uuid, result: Result<Receipt, Error>) {
        let Some(task) = self.mcp_transfer(request) else { return };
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
