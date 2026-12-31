//! Local MCP control of a running viewer. The viewer alone decides which
//! calls may write, checks permissions at dispatch and owns the upload budget.
mod capture;
mod objects;
mod panel;
mod scripts;
mod uploads;
mod wire;

use super::{App, Screen};
use crate::imports::mcp::Spec;
use aurora_net::NetCommand;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Surface {
    Texture,
    Material,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Connect,
    Status,
    Contents {
        object: Uuid,
        offset: Option<usize>,
    },
    ScriptErrors {
        object: Uuid,
    },
    Nearby {
        radius: Option<f32>,
        offset: Option<usize>,
    },
    Inventory {
        query: Option<String>,
        kind: Option<String>,
        offset: Option<usize>,
    },
    Upload {
        spec: Spec,
        max_cost: Option<i32>,
    },
    Inspect {
        object: Uuid,
    },
    Apply {
        object: Uuid,
        item: Uuid,
        face: u8,
        kind: Surface,
    },
    Rez {
        item: Uuid,
        position: [f32; 3],
    },
    Transform {
        object: Uuid,
        position: Option<[f32; 3]>,
        rotation: Option<[f32; 4]>,
        scale: Option<[f32; 3]>,
    },
    Link {
        objects: Vec<Uuid>,
    },
    Script {
        object: Uuid,
        name: String,
        source: String,
        item: Option<Uuid>,
    },
    Screenshot {
        eye: [f32; 3],
        target: [f32; 3],
        width: Option<u32>,
        height: Option<u32>,
        fov_degrees: Option<f32>,
    },
}

impl Action {
    fn label(&self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Status => "status",
            Self::Contents { .. } => "contents",
            Self::ScriptErrors { .. } => "script_errors",
            Self::Nearby { .. } => "nearby",
            Self::Inventory { .. } => "inventory",
            Self::Upload { max_cost: None, .. } => "quote",
            Self::Upload { .. } => "upload",
            Self::Inspect { .. } => "inspect",
            Self::Apply { .. } => "apply",
            Self::Rez { .. } => "rez",
            Self::Transform { .. } => "transform",
            Self::Link { .. } => "link",
            Self::Script { .. } => "script",
            Self::Screenshot { .. } => "screenshot",
        }
    }
}

pub(super) struct Panel {
    server: Option<wire::Server>,
    port: u16,
    root: String,
    limit: i32,
    remaining: i32,
    failed: bool,
    started: std::time::SystemTime,
    agent: Uuid,
    clients: Vec<Uuid>,
    pairing: Option<(Uuid, Instant)>,
    job: Option<Box<Job>>,
    history: VecDeque<String>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            server: None,
            port: 48762,
            root: String::new(),
            limit: 0,
            remaining: 0,
            failed: false,
            started: std::time::SystemTime::now(),
            agent: Uuid::nil(),
            clients: Vec::new(),
            pairing: None,
            job: None,
            history: VecDeque::new(),
        }
    }
}

struct Job {
    reply: Sender<Value>,
    method: &'static str,
    session: Uuid,
    region: Option<(u32, u32)>,
    began: Instant,
    work: Work,
}

enum Work {
    Import(Box<uploads::Import>),
    Script(scripts::Script),
    Object(objects::Edit),
    Capture(capture::Photo),
}

enum Step {
    Wait,
    Send(Box<NetCommand>),
    Finish(Value),
}

impl Step {
    fn send(cmd: NetCommand) -> Self {
        Self::Send(Box::new(cmd))
    }
}

fn error(code: &str) -> Value {
    json!({"ok":false,"error":code})
}

fn code(session: Uuid) -> String {
    session.simple().to_string()[..8].to_owned()
}

impl Panel {
    fn record(&mut self, session: Uuid, method: &str, result: &Value) {
        let state = if result["ok"] == true { "ok" } else { "failed" };
        self.history.push_front(format!("{}   {method}   {state}", code(session)));
        self.history.truncate(30);
    }

    fn stop(&mut self) {
        self.server = None;
        self.clients.clear();
        self.pairing = None;
        self.agent = Uuid::nil();
        if let Some(job) = self.job.take() {
            let _ = job.reply.send(error("stopped_check_world_and_inventory"));
        }
    }

    fn authorize(&mut self, session: Uuid, connect: bool) -> Option<Value> {
        if self.clients.contains(&session) {
            return connect.then(|| json!({"ok":true,"paired":true}));
        }
        if !connect {
            return Some(error("pair_in_viewer_first"));
        }
        if self.clients.len() >= 8 || self.pairing.is_some_and(|(other, _)| other != session) {
            return Some(error("pairing_busy"));
        }
        self.pairing = Some((session, Instant::now()));
        Some(json!({"ok":true,"pending":true}))
    }
}

impl App {
    fn mcp_ready(&self) -> bool {
        matches!(self.screen, Screen::World)
            && self.camera.initialized()
            && !self.world.teleporting
            && self.tp_overlay.is_none()
            && !self.exit_prompt.quitting()
            && !self.world.rlva.second_camera_blocked()
            && !self.world.rlva.camera_view_held()
            && !self.world.rlva.has("showloc")
            && !self.world.rlva_has_locked_hud()
            && self.vr_camera.is_none()
    }

    fn mcp_stop(&mut self) {
        if let Some(mut job) = self.mcp.job.take() {
            if let Work::Object(edit) = &mut job.work {
                edit.release(self);
            }
            self.mcp.job = Some(job);
        }
        self.mcp.stop();
    }

    pub(super) fn mcp_tick(&mut self) {
        let Some(server) = &self.mcp.server else { return };
        if self.world.agent_id != self.mcp.agent || self.exit_prompt.quitting() {
            self.mcp.stop();
            return;
        }
        if self.mcp.pairing.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(90)) {
            self.mcp.pairing = None;
        }
        match server.calls.try_recv() {
            Ok(call) => self.mcp_call(call),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.mcp_stop(),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        let Some(mut job) = self.mcp.job.take() else { return };
        let mut remaining = self.mcp.remaining;
        let step = if !self.mcp_ready() || job.region != self.world.main_origin() {
            Step::Finish(error("world_changed_or_restricted"))
        } else if job.began.elapsed() > Duration::from_secs(110) {
            Step::Finish(error("timed_out_check_inventory_and_world"))
        } else {
            match &mut job.work {
                Work::Import(task) => task.poll(self, &mut remaining),
                Work::Object(edit) => edit.poll(self),
                Work::Script(script) => script.poll(self),
                Work::Capture(photo) => photo.poll(self),
            }
            .unwrap_or_else(|reason| Step::Finish(error(&reason)))
        };
        self.mcp.remaining = remaining;
        match step {
            Step::Finish(mut result) => {
                if let Work::Import(task) = &job.work {
                    task.finish(self, &mut result);
                }
                if let Work::Object(edit) = &mut job.work {
                    edit.release(self);
                }
                result["demo"] = json!(self.demo);
                result["remaining"] = json!(remaining);
                self.mcp.record(job.session, job.method, &result);
                let _ = job.reply.send(result);
            }
            Step::Wait => {
                self.mcp.job = Some(job);
                self.mcp_flush_link();
            }
            Step::Send(cmd) => {
                // Demo can deliver the matching reply before send returns.
                self.mcp.job = Some(job);
                self.send(*cmd);
            }
        }
    }

    fn mcp_call(&mut self, call: wire::Call) {
        let wire::Call {
            received,
            session,
            action,
            reply,
        } = call;
        if received.elapsed() > Duration::from_secs(10) {
            let _ = reply.send(error("stale_call"));
            return;
        }
        if let Some(answer) = self.mcp.authorize(session, matches!(action, Action::Connect)) {
            let _ = reply.send(answer);
            return;
        }
        let method = action.label();
        let ready = self.mcp_ready();
        if matches!(action, Action::Status) {
            let _ = reply.send(json!({
                "ok":true, "demo":self.demo, "ready":ready, "busy":self.mcp.job.is_some(),
                "limit":self.mcp.limit, "remaining":self.mcp.remaining, "uploads":!self.mcp.root.is_empty(),
                "position":ready.then(|| self.world.agent.position.to_array())
            }));
            return;
        }
        if !ready || self.mcp.job.is_some() {
            let _ = reply.send(error(if ready { "busy" } else { "not_ready_or_restricted" }));
            return;
        }
        let work = match action {
            Action::Upload { spec, max_cost } => {
                if self.mcp.root.trim().is_empty() || max_cost.is_some_and(|n| n < 0) {
                    let _ = reply.send(error("set_import_folder_and_nonnegative_limit"));
                    return;
                }
                Work::Import(Box::new(uploads::Import::new(self, spec, max_cost)))
            }
            Action::Contents { object, offset } => Work::Script(scripts::Script::list(object, offset.unwrap_or(0))),
            Action::Script {
                object,
                name,
                source,
                item,
            } => Work::Script(scripts::Script::new(object, name, source, item)),
            Action::Screenshot {
                eye,
                target,
                width,
                height,
                fov_degrees,
            } => Work::Capture(capture::Photo::new(eye, target, width, height, fov_degrees)),
            other => Work::Object(objects::Edit::new(other)),
        };
        self.mcp.job = Some(Box::new(Job {
            reply,
            method,
            session,
            work,
            region: self.world.main_origin(),
            began: Instant::now(),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_connection_cannot_approve_itself_or_replace_the_pending_code() {
        let mut panel = Panel::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(panel.authorize(a, false).is_some());
        assert_eq!(panel.authorize(a, true).unwrap()["pending"], true);
        assert_eq!(panel.authorize(b, true).unwrap()["ok"], false);
        assert_eq!(panel.pairing.unwrap().0, a);
        panel.clients.push(a);
        assert!(panel.authorize(a, false).is_none());
        assert!(panel.authorize(b, false).is_some());
        panel.stop();
        assert!(panel.authorize(a, false).is_some());
    }

    #[test]
    fn no_unknown_actions_or_arguments() {
        assert!(serde_json::from_str::<Action>(r#"{"type":"delete"}"#).is_err());
        assert!(serde_json::from_str::<Action>(r#"{"type":"nearby","extra":1}"#).is_err());
    }
}
