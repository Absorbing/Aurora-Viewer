//! Per-account package reports. No script source, pairing tokens or asset paths.
use super::{App, Panel, error, operations::Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use uuid::Uuid;

const KEEP: usize = 30;
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Row {
    pub name: String,
    pub object: Option<Uuid>,
    pub item: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub assets: std::collections::BTreeMap<String, Uuid>,
    pub position: [f32; 3],
    pub rotation: Option<[f32; 4]>,
    pub scale: Option<[f32; 3]>,
    pub items: Vec<Uuid>,
    pub scripts: Vec<Uuid>,
    pub removed: Vec<Uuid>,
    pub sorted: usize,
    pub folder: Option<Uuid>,
    pub reserved: i32,
    pub faces: usize,
    pub land_impact: Option<f64>,
    pub observed: Option<Value>,
    pub done: bool,
}
impl Row {
    pub fn target(&self) -> Result<Target, String> {
        Ok(Target {
            object: self.object.ok_or("missing_object")?,
            position: Some(self.position),
            rotation: self.rotation,
            scale: self.scale,
        })
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Report {
    pub job: Uuid,
    pub name: String,
    pub started: i64,
    pub demo: bool,
    pub index: usize,
    pub phase: String,
    pub status: String,
    pub error: Option<String>,
    pub detail: Option<Value>,
    pub packages: Vec<Row>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rez_path: Option<super::objects::RezPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_mm: Option<super::operations::Tolerance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<super::interactive::Build>,
    pub folder: Option<String>,
    pub land_impact: Option<f64>,
    #[serde(skip)]
    pub saved: Option<bool>,
}
impl Report {
    pub fn new(name: String, demo: bool) -> Self {
        Self {
            job: Uuid::new_v4(),
            name,
            demo,
            started: chrono::Utc::now().timestamp_millis(),
            index: 0,
            phase: "start".into(),
            status: "running".into(),
            error: None,
            detail: None,
            packages: Vec::new(),
            rez_path: None,
            tolerance_mm: None,
            interactive: None,
            folder: None,
            land_impact: None,
            saved: None,
        }
    }
    pub(super) fn brief(&self) -> Value {
        if let Some(b) = &self.interactive {
            return json!({"job":self.job, "name":self.name, "status":self.status, "phase":self.phase, "started":self.started,
                "interactive":true, "progress":b.progress, "actions":b.actions, "failed":b.failed, "spent":b.spent,
                "reserved":b.reserved, "objects":b.objects.len(), "screenshots":b.screenshots, "saved":self.saved});
        }
        json!({"job":self.job,"name":self.name,"status":self.status,"phase":self.phase,"started":self.started,"done":self.packages.iter().filter(|p|p.done).count(),"total":self.packages.len(),"land_impact":self.land_impact,"saved":self.saved})
    }
}
enum Update {
    Read(Vec<Report>),
    Written(Uuid, bool),
}
#[derive(Default)]
pub(super) struct Archive {
    pub rows: VecDeque<Report>,
    pub(super) root: Option<PathBuf>,
    pending: Vec<Receiver<Update>>,
}
fn load(root: &Path) -> Vec<Report> {
    let Ok(files) = std::fs::read_dir(root) else { return Vec::new() };
    let mut files: Vec<_> = files
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "json") && f.file_type().is_ok_and(|t| t.is_file()))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.file_name()));
    files
        .into_iter()
        .take(KEEP)
        .filter_map(|f| {
            if f.metadata().ok()?.len() > 2_097_152 {
                return None;
            }
            let mut r: Report = serde_json::from_slice(&std::fs::read(f.path()).ok()?).ok()?;
            if r.interactive.is_none() && (r.packages.is_empty() || r.packages.len() > 64 || r.index >= r.packages.len()) {
                return None;
            }
            r.saved = Some(true);
            Some(r)
        })
        .collect()
}
fn save(root: &Path, r: &Report) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let file = root.join(format!("{}-{}.json", r.started, r.job));
    let mut out = std::fs::File::create_new(file)?;
    serde_json::to_writer_pretty(&mut out, r)?;
    out.sync_all()
}
impl Archive {
    fn poll(&mut self) {
        self.pending.retain(|rx| {
            match rx.try_recv() {
                Ok(Update::Read(rows)) => {
                    for r in rows {
                        if !self.rows.iter().any(|v| v.job == r.job) {
                            self.rows.push_back(r);
                        }
                    }
                }
                Ok(Update::Written(id, success)) => {
                    if let Some(r) = self.rows.iter_mut().find(|r| r.job == id) {
                        r.saved = Some(success)
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
            false
        });
        self.rows.truncate(KEEP);
    }
}
impl Panel {
    pub fn report(&self, id: Option<Uuid>) -> Value {
        let reports = self
            .live
            .values()
            .chain(self.run.iter().map(|r| &r.report))
            .chain(&self.archive.rows);
        if let Some(id) = id {
            let Some(r) = reports.into_iter().find(|r| r.job == id) else {
                return error("unknown_job");
            };
            json!({"ok":true,"report":r,"saved":r.saved})
        } else {
            json!({"ok":true,"reports":reports.map(Report::brief).collect::<Vec<_>>()})
        }
    }
}
impl App {
    pub(super) fn mcp_archive(&mut self) {
        self.mcp.pictures.retain(|(_, at, _)| at.elapsed().as_secs() < 3600);
        let a = &mut self.mcp.archive;
        a.poll();
        if a.root.is_none()
            && (self.panels.mcp || self.mcp.run.is_some() || self.mcp.server.is_some() || !self.mcp.live.is_empty())
            && !self.world.agent_id.is_nil()
            && !self.world.inventory.root.is_nil()
        {
            let account = crate::settings::account_dir(&self.world.agent_id);
            let dir = if self.demo {
                std::env::var_os("AURORA_DEMO_MCP_REPORTS")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| account.join("mcp-demo"))
            } else {
                account.join("mcp")
            };
            let root = dir.join(self.world.inventory.root.to_string());
            a.root = Some(root.clone());
            let (tx, rx) = mpsc::channel();
            a.pending.push(rx);
            self.scene.jobs.execute(move || {
                let _ = tx.send(Update::Read(load(&root)));
            });
        }
    }
    pub(in crate::app) fn mcp_finish_run(&mut self, reason: Option<String>) {
        let Some(run) = self.mcp.run.take() else { return };
        let mut report = run.report;
        report.status = if reason.is_none() {
            "complete"
        } else if reason.as_deref() == Some("cancelled") {
            "cancelled"
        } else {
            "failed"
        }
        .into();
        report.error = reason;
        log::info!(
            "MCP install {} {} at {}: {:?}, LI {:?}",
            report.job,
            report.status,
            report.phase,
            report.error,
            report.land_impact
        );
        let complete = report.status == "complete";
        if !self.demo {
            let _ = super::recovery::Save::start(
                self,
                report.job,
                serde_json::json!({
                    "kind":"install","phase":report.phase,"status":report.status,"packages":report.packages,"error":report.error
                }),
            );
        }
        self.mcp_store(report);
        if self.demo
            && self.mcp.server.is_none()
            && matches!(std::env::var("AURORA_DEMO_MCP").as_deref(), Ok("build" | "creator"))
            && let Some(job) = self.mcp.live.get(&run.session).map(|r| r.job)
        {
            self.mcp_build_action(
                run.session,
                super::Action::FinishBuild {
                    job,
                    summary: if complete {
                        "Placed three displays, renamed the welcome board script and checked land impact."
                    } else {
                        "Placement stopped. Check the installation report."
                    }
                    .into(),
                    status: (!complete).then_some(super::interactive::Outcome::Failed),
                },
            );
        }
    }

    pub(super) fn mcp_store(&mut self, mut report: Report) {
        let a = &mut self.mcp.archive;
        if let Some(root) = a.root.clone() {
            let r = report.clone();
            let (tx, rx) = mpsc::channel();
            a.pending.push(rx);
            self.scene.jobs.execute(move || {
                let _ = tx.send(Update::Written(r.job, save(&root, &r).is_ok()));
            });
        } else {
            report.saved = Some(false)
        }
        a.rows.push_front(report);
        a.rows.truncate(KEEP);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_survive_reopen_and_ignore_incomplete_writes() {
        let mut r = Report::new("Warehouse".into(), true);
        r.packages.push(Row {
            name: "Floor".into(),
            ..Default::default()
        });
        let dir = std::env::temp_dir().join(format!("mcp-report-{}", r.job));
        save(&dir, &r).unwrap();
        std::fs::write(dir.join("bad.json"), b"{").unwrap();
        let rows = load(&dir);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job, r.job);
        assert_eq!(rows[0].packages[0].name, "Floor");
        assert!(rows[0].interactive.is_none());
        let mut live = Report::new("Cab".into(), true);
        live.interactive = Some(Default::default());
        live.status = "complete".into();
        save(&dir, &live).unwrap();
        assert!(load(&dir).iter().any(|r| r.job == live.job && r.interactive.is_some()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
