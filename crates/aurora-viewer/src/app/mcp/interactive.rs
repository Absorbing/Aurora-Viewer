//! A paired process can group ordinary calls without scheduling an installation.
//! Session keys stay in memory. Reports contain receipts, never raw requests or responses.
use super::{Action, App, Panel, Work, activity, capture::Photo, error, reports::Report};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Instant,
};
use uuid::Uuid;

const KEEP: usize = 500;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Complete,
    Failed,
    Cancelled,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Build {
    pub progress: Option<u8>,
    pub summary: String,
    pub actions: usize,
    pub failed: usize,
    pub spent: i64,
    pub reserved: i64,
    pub screenshots: usize,
    pub objects: BTreeSet<Uuid>,
    pub objects_truncated: bool,
    pub steps: VecDeque<Event>,
    pub omitted: usize,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Event {
    pub id: Uuid,
    pub at: i64,
    pub action: String,
    pub subject: String,
    pub description: String,
    pub objects: Vec<Uuid>,
    pub error: Option<String>,
    pub spent: i64,
    pub reserved: i64,
    pub screenshot: Option<[u32; 2]>,
    pub screenshot_error: Option<String>,
}

fn valid(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

fn clip(s: &str, n: usize) -> String {
    s[..s.floor_char_boundary(n.min(s.len()))].to_owned()
}

impl Event {
    fn new(action: &str, subject: &str) -> Self {
        Self {
            id: Uuid::new_v4(),
            at: chrono::Utc::now().timestamp_millis(),
            action: action.to_owned(),
            subject: clip(subject, 192),
            description: String::new(),
            objects: Vec::new(),
            error: None,
            spent: 0,
            reserved: 0,
            screenshot: None,
            screenshot_error: None,
        }
    }
}

impl Build {
    fn push(&mut self, mut event: Event) {
        if event.action != "update_build" {
            self.actions += 1;
            self.failed += usize::from(event.error.is_some());
            self.spent += event.spent;
            self.reserved += event.reserved;
            // Keep even a long-lived build within the report reader's size limit.
            for &id in &event.objects {
                if self.objects.len() < 8192 {
                    self.objects.insert(id);
                } else if !self.objects.contains(&id) {
                    self.objects_truncated = true;
                    break;
                }
            }
            event.objects.truncate(8);
        }
        self.steps.push_front(event);
        if self.steps.len() > KEEP {
            self.steps.pop_back();
            self.omitted += 1;
        }
    }
}

impl Panel {
    fn open_build(&mut self, session: Uuid, name: String, demo: bool) -> Value {
        if let Some(existing) = self.live.get(&session) {
            return json!({"ok":false, "error":"build_already_active", "job":existing.job});
        }
        if !valid(&name, 128) {
            return error("invalid_build_name");
        }
        let mut report = Report::new(name.trim().to_owned(), demo);
        report.interactive = Some(Build::default());
        report.phase.clear();
        let id = report.job;
        self.live.insert(session, report);
        self.selected = Some(id);
        if self.pairing.is_none() {
            self.tab = 1;
        }
        json!({"ok":true,"job":id,"status":"running"})
    }

    fn update_build(&mut self, session: Uuid, job: Uuid, message: String, progress: Option<u8>) -> Value {
        let Some(report) = self.live.get_mut(&session).filter(|r| r.job == job) else {
            return error("unknown_job_or_wrong_session");
        };
        if !valid(&message, 512) || progress.is_some_and(|p| p > 100) {
            return error("invalid_build_update");
        }
        let build = report.interactive.as_mut().expect("interactive build");
        build.progress = progress.or(build.progress);
        report.phase = message.trim().to_owned();
        let mut event = Event::new("update_build", "");
        event.description.clone_from(&report.phase);
        let step = event.id;
        build.push(event);
        json!({"ok":true,"job":job,"build":job,"build_step":step,"progress":build.progress,"status":"running"})
    }

    fn close_build(&mut self, session: Uuid, job: Uuid, status: Outcome, summary: String) -> Result<Report, &'static str> {
        if self.live.get(&session).is_none_or(|r| r.job != job) {
            return Err("unknown_job_or_wrong_session");
        }
        if self.job.as_ref().is_some_and(|j| j.session == session) || self.run.as_ref().is_some_and(|r| r.session == session) {
            return Err("build_still_busy");
        }
        let mut report = self.live.remove(&session).expect("checked session");
        let build = report.interactive.as_mut().expect("interactive build");
        build.summary = summary;
        report.status = match status {
            Outcome::Complete => {
                build.progress = Some(100);
                "complete"
            }
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
        }
        .into();
        Ok(report)
    }

    pub(super) fn record(&mut self, session: Uuid, row: &activity::Entry, result: &mut Value) {
        let Some(report) = self.live.get_mut(&session) else { return };
        let build = report.interactive.as_mut().expect("interactive build");
        let mut event = Event::new(row.method, &row.subject);
        event.id = row.id;
        event.objects.clone_from(&row.targets);
        if let Some(id) = result["object"].as_str().and_then(|s| s.parse::<Uuid>().ok())
            && !event.objects.contains(&id)
        {
            event.objects.push(id);
        }
        if row.method == "upload" {
            event.spent = result["spent"].as_i64().unwrap_or_default();
            event.reserved = result["reserved"].as_i64().unwrap_or_default();
        }
        if result["ok"] == true {
            event.description = clip(&row.info.join("  ·  "), 384);
        } else {
            // Asset loader messages may include local paths. Keep only machine-readable error codes.
            let reason = result["error"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 100 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
                .unwrap_or("operation_failed");
            event.error = Some(reason.to_owned());
        }
        result["build"] = json!(report.job);
        result["build_step"] = json!(event.id);
        build.push(event);
    }

    pub(super) fn picture(&mut self, answer: &Value, image: &Value, photo: &mut Photo) {
        let Some(id) = answer["build_step"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else {
            return;
        };
        for report in self.live.values_mut() {
            let Some(build) = report.interactive.as_mut() else { continue };
            let Some(step) = build.steps.iter_mut().find(|e| e.id == id) else {
                continue;
            };
            if image["png"].is_string() {
                step.screenshot = Some([
                    image["width"].as_u64().unwrap_or_default() as u32,
                    image["height"].as_u64().unwrap_or_default() as u32,
                ]);
                build.screenshots += 1;
                if let Some(texture) = photo.thumbnail.take() {
                    self.pictures.push_front((id, Instant::now(), texture));
                    self.pictures.truncate(50);
                }
            } else {
                step.screenshot_error = image["error"].as_str().map(str::to_owned);
            }
            break;
        }
    }
}

impl App {
    pub(super) fn mcp_build_action(&mut self, session: Uuid, action: Action) -> Value {
        match action {
            Action::BeginBuild { name } => {
                if self.mcp.job.as_ref().is_some_and(|j| j.session == session)
                    || self.mcp.run.as_ref().is_some_and(|r| r.session == session)
                {
                    return error("build_still_busy");
                }
                self.mcp.open_build(session, name, self.demo)
            }
            Action::UpdateBuild { job, message, progress } => self.mcp.update_build(session, job, message, progress),
            Action::FinishBuild { job, summary, status } => {
                if !valid(&summary, 1024) {
                    return error("invalid_build_summary");
                }
                self.mcp_close_build(session, job, status.unwrap_or(Outcome::Complete), summary)
            }
            _ => error("invalid_build_action"),
        }
    }

    pub(super) fn mcp_close_build(&mut self, session: Uuid, job: Uuid, status: Outcome, summary: String) -> Value {
        match self.mcp.close_build(session, job, status, summary) {
            Ok(report) => {
                let mut result = report.brief();
                result["ok"] = json!(true);
                self.mcp_store(report);
                result
            }
            Err(reason) => error(reason),
        }
    }

    pub(in crate::app) fn mcp_interrupt_builds(&mut self) {
        if self.mcp.live.is_empty() {
            return;
        }
        if let Some(job) = self.mcp.job.take() {
            let mut result = error("interrupted_check_world");
            if let Work::Import(task) = &job.work {
                task.totals(&mut result);
            }
            self.mcp.record(job.session, &job.activity, &mut result);
            self.mcp.job = Some(job);
        }
        for mut report in std::mem::take(&mut self.mcp.live).into_values() {
            report.status = "cancelled".into();
            self.mcp_store(report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_protocol_accepts_optional_progress_and_rejects_invented_outcomes() {
        let job = Uuid::new_v4();
        let parse = |request| serde_json::from_value::<Action>(request);
        let begin = parse(json!({"type":"begin_build","name":"LN64"})).unwrap();
        assert_eq!(begin.label(), "begin_build");
        let note = parse(json!({"type":"update_build","job":job,"message":"Checking doors"})).unwrap();
        assert!(matches!(note, Action::UpdateBuild { progress: None, .. }));
        let mut finish = json!({"type":"finish_build","job":job,"summary":"Fitted"});
        assert!(matches!(parse(finish.clone()), Ok(Action::FinishBuild { status: None, .. })));
        finish["status"] = json!("cancelled");
        assert!(matches!(
            parse(finish.clone()),
            Ok(Action::FinishBuild {
                status: Some(Outcome::Cancelled),
                ..
            })
        ));
        finish["status"] = json!("running");
        assert!(parse(finish).is_err());
    }

    #[test]
    fn clients_only_control_their_own_build() {
        let mut panel = Panel::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(panel.open_build(a, " ".into(), true)["ok"], false);
        let opened = panel.open_build(a, "LN64".into(), true);
        let job = panel.live[&a].job;
        assert_eq!(opened["job"], json!(job));
        assert_eq!(panel.open_build(a, "Second".into(), true)["error"], "build_already_active");
        panel.open_build(b, "Other".into(), true);
        assert_eq!(panel.update_build(b, job, "Wrong".into(), None)["ok"], false);
        assert!(panel.close_build(b, job, Outcome::Complete, "Wrong".into()).is_err());
        assert_eq!(panel.update_build(a, job, "Out of range".into(), Some(101))["ok"], false);
        assert_eq!(panel.update_build(a, job, "Measuring".into(), Some(0))["progress"], 0);
        panel.update_build(a, job, "Texturing".into(), Some(50));
        let note = panel.update_build(a, job, "Checking".into(), None);
        assert_eq!(note["progress"], 50);
        assert_eq!(panel.report(Some(job))["report"]["interactive"]["progress"], 50);
        let report = panel.close_build(a, job, Outcome::Complete, "Finished".into()).unwrap();
        assert_eq!(panel.update_build(a, job, "Too late".into(), None)["ok"], false);
        assert_eq!(report.brief()["progress"], 100);
        assert_eq!(report.brief()["actions"], 0);
        assert_eq!(report.interactive.unwrap().steps.len(), 3);
        assert_eq!(panel.live.len(), 1);
        assert!(panel.live.contains_key(&b));
    }

    #[test]
    fn receipts_track_distinct_targets_real_spend_and_images_without_payloads() {
        let mut panel = Panel::default();
        let session = Uuid::new_v4();
        panel.open_build(session, "Cab".into(), true);
        let job = panel.live[&session].job;
        let object = Uuid::new_v4();
        let mut row = activity::Entry {
            id: Uuid::new_v4(),
            method: "quote",
            when: String::new(),
            client: String::new(),
            status: "ok",
            subject: "Paint".into(),
            info: vec![],
            details: vec!["private".into()],
            object: Some(object),
            targets: vec![object],
        };
        panel.record(session, &row, &mut json!({"ok":true,"spent":25}));
        row.method = "upload";
        row.id = Uuid::new_v4();
        let mut answer = json!({"ok":true,"spent":10,"object":object,"source":"private"});
        panel.record(session, &row, &mut answer);
        assert_eq!(answer["build"], json!(job));
        let mut photo = Photo::new([0.; 3], [1.; 3], None, None, None, false, None);
        panel.picture(&answer, &json!({"width":960,"height":540,"png":"private"}), &mut photo);
        row.id = Uuid::new_v4();
        panel.record(session, &row, &mut json!({"ok":false,"reserved":5,"error":"private/path"}));
        let report = panel.close_build(session, job, Outcome::Failed, "Missing file".into()).unwrap();
        assert!(!serde_json::to_string(&report).unwrap().contains("private"));
        let build = report.interactive.unwrap();
        assert_eq!((build.actions, build.failed, build.spent, build.reserved), (3, 1, 10, 5));
        assert_eq!(build.objects.len(), 1);
        assert_eq!(build.screenshots, 1);
        assert_eq!(build.steps[1].screenshot, Some([960, 540]));
    }

    #[test]
    fn trimming_history_keeps_totals() {
        let mut build = Build::default();
        for _ in 0..=KEEP {
            build.push(Event::new("inspect", "Wheel"));
        }
        assert_eq!((build.steps.len(), build.omitted, build.actions), (KEEP, 1, KEEP + 1));
    }
}
