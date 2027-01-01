//! Persist the last confirmed state and the next intent, never client keys,
//! script source, screenshots or arbitrary tool arguments. Do not replay a
//! possibly paid or destructive request after a disconnect.
use super::{App, Step};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use uuid::Uuid;

fn directory(app: &App) -> Result<PathBuf, String> {
    app.mcp
        .archive
        .root
        .as_ref()
        .map(|r| r.join("recovery"))
        .ok_or_else(|| "recovery_unavailable".into())
}
fn write(dir: &Path, job: Uuid, record: &Value) -> std::io::Result<()> {
    // Cancellation can enqueue the final report while a previous worker is
    // still writing its intent. Never let that intent replace a final record.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if record["status"] == "pending_check_world"
        && read(dir, job).is_some_and(|prior| matches!(prior["status"].as_str(), Some("cancelled" | "failed" | "complete")))
    {
        return Err(std::io::Error::other("job already closed"));
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::File::create_new(&tmp)?;
        serde_json::to_writer(&mut file, record)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, dir.join(format!("{job}.json")))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub(super) struct Save(Receiver<bool>);
impl Save {
    pub fn start(app: &App, job: Uuid, mut record: Value) -> Result<Self, String> {
        let dir = directory(app)?;
        record["job"] = json!(job);
        record["updated_ms"] = json!(chrono::Utc::now().timestamp_millis());
        record["region_origin"] = json!(app.world.main_origin());
        let (tx, rx) = mpsc::channel();
        app.scene.jobs.execute(move || {
            let _ = tx.send(write(&dir, job, &record).is_ok());
        });
        Ok(Self(rx))
    }
    pub fn ready(&self) -> Result<bool, String> {
        match self.0.try_recv() {
            Ok(true) => Ok(true),
            Err(TryRecvError::Empty) => Ok(false),
            _ => Err("recovery_write_failed".into()),
        }
    }
}
fn read(dir: &Path, id: Uuid) -> Option<Value> {
    let file = dir.join(format!("{id}.json"));
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 4_194_304 {
        return None;
    }
    let v: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    (v["job"] == json!(id)).then_some(v)
}
fn list(dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut rows: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "json" {
                return None;
            }
            Some((
                e.metadata().ok()?.modified().ok()?,
                path.file_stem()?.to_str()?.parse::<Uuid>().ok()?,
            ))
        })
        .collect();
    rows.sort_unstable_by(|a, b| b.cmp(a));
    rows.into_iter()
        .take(100)
        .filter_map(|(_, id)| {
            let v = read(dir, id)?;
            Some(json!({"job":id,"kind":v["kind"],"status":v["status"],"phase":v["phase"],"updated_ms":v["updated_ms"]}))
        })
        .collect()
}
#[derive(Default)]
pub(super) struct Query(Option<Receiver<Value>>);
impl Query {
    pub fn poll(&mut self, app: &App, id: Option<Uuid>) -> Result<Step, String> {
        if app.world.rlva.has("showinv") {
            return Err("restricted".into());
        }
        if let Some(rx) = &self.0 {
            return match rx.try_recv() {
                Ok(answer) => Ok(Step::Finish(answer)),
                Err(TryRecvError::Empty) => Ok(Step::Wait),
                _ => Err("recovery_unavailable".into()),
            };
        }
        let dir = directory(app)?;
        let (tx, rx) = mpsc::channel();
        self.0 = Some(rx);
        app.scene.jobs.execute(move || {
            let answer = match id {
                Some(job) => match read(&dir, job) {
                    Some(record) => json!({"ok":true,"record":record}),
                    None => super::error("recovery_not_found"),
                },
                None => json!({"ok":true,"records":list(&dir)}),
            };
            let _ = tx.send(answer);
        });
        Ok(Step::Wait)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_recovery_replaces_only_the_requested_record() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let id = Uuid::new_v4();
        for phase in ["before_rez", "confirmed"] {
            write(&dir, id, &json!({"job":id,"phase":phase})).unwrap();
            assert_eq!(read(&dir, id).unwrap()["phase"], phase);
        }
        assert_eq!(list(&dir).len(), 1);
        write(&dir, id, &json!({"job":id,"status":"cancelled"})).unwrap();
        assert!(write(&dir, id, &json!({"job":id,"status":"pending_check_world"})).is_err());
        assert_eq!(read(&dir, id).unwrap()["status"], "cancelled");
        assert!(read(&dir, Uuid::new_v4()).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
