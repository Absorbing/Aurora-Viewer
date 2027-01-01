//! Saved install plans live beside this account's reports. They contain
//! relative file references only. Reading one never runs it or reads assets.
use super::{App, Step, folder, install::Plan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use uuid::Uuid;

const MAX_BYTES: u64 = 2_097_152;
const UNAVAILABLE: &str = "manifest_archive_unavailable";
const INVALID: &str = "invalid_manifest";
const INVALID_PATH: &str = "invalid_manifest_import_path";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    id: Uuid,
    plan: Value,
}

// Check both slash conventions even when reading on Unix. A saved plan can
// be moved between machines. Actual files are resolved at install time.
fn relative(value: &Value) -> Result<(), String> {
    let path = value.as_str().ok_or(INVALID_PATH)?;
    if path.len() > 4096
        || path.contains([':', '\0'])
        || path
            .split(['/', '\\'])
            .any(|part| matches!(part, "" | "." | "..") || part.ends_with([' ', '.']))
    {
        return Err(INVALID_PATH.into());
    }
    Ok(())
}

fn asset(spec: &Value) -> Result<(), String> {
    relative(&spec["path"])?;
    for key in ["medium", "low", "lowest", "physics"] {
        if !spec[key].is_null() {
            relative(&spec[key])?;
        }
    }
    Ok(())
}

fn validate(value: &Value) -> Result<String, String> {
    // Require named fields, including for scripts. Serde also accepts
    // positional arrays for structs, which could hide an inline source.
    let packages = value["packages"].as_array().ok_or(INVALID)?;
    for package in packages {
        if !package.is_object() {
            return Err(INVALID.into());
        }
        if !package["mesh"].is_null() {
            asset(&package["mesh"])?;
        }
        for script in package["scripts"].as_array().into_iter().flatten() {
            // Plan::validate applies the same script path checks as an install.
            if !script["source"].is_null() || !script["path"].is_string() {
                return Err("manifest_requires_script_paths".into());
            }
        }
    }
    for shared in value["assets"].as_array().into_iter().flatten() {
        asset(&shared["spec"])?;
    }
    let plan = serde_json::from_value::<Plan>(value.clone()).map_err(|_| INVALID)?;
    plan.validate()?;
    Ok(plan.name)
}

fn directory(root: &Path, create: bool) -> Result<Option<PathBuf>, String> {
    let dir = root.join("manifests");
    // root is supplied only by the viewer's account archive. Check each
    // archive subdirectory before descending, including Windows junctions.
    for path in [root.parent().ok_or(UNAVAILABLE)?, root, &dir] {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                fs::create_dir_all(path).map_err(|_| UNAVAILABLE)?;
                path.symlink_metadata().map_err(|_| UNAVAILABLE)?
            }
            Err(_) => return Err(UNAVAILABLE.into()),
        };
        if !meta.is_dir() || folder::link(&meta) {
            return Err(UNAVAILABLE.into());
        }
    }
    Ok(Some(dir))
}

fn write(dir: &Path, record: &Saved) -> Result<(), String> {
    validate(&record.plan)?;
    let bytes = serde_json::to_vec(record).map_err(|_| INVALID)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("manifest_too_large".into());
    }
    let path = dir.join(format!("{}.json", record.id));
    let mut file = fs::File::create_new(&path).map_err(|_| "manifest_create_failed")?;
    if file.write_all(&bytes).and_then(|_| file.sync_all()).is_err() {
        drop(file);
        let _ = fs::remove_file(path);
        return Err("manifest_write_failed".into());
    }
    Ok(())
}

fn read(dir: &Path, id: Uuid) -> Result<(Saved, String), String> {
    let path = dir.join(format!("{id}.json"));
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| "manifest_not_found")?;
    let meta = file.metadata().map_err(|_| INVALID)?;
    if !meta.is_file() || folder::link(&meta) || meta.len() > MAX_BYTES {
        return Err(INVALID.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| INVALID)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(INVALID.into());
    }
    let record: Saved = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if record.id != id {
        return Err(INVALID.into());
    }
    let name = validate(&record.plan)?;
    Ok((record, name))
}

fn list(dir: &Path) -> Result<Vec<Value>, String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|_| UNAVAILABLE)?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "json" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.parse::<Uuid>().ok()?;
            let meta = entry.metadata().ok()?;
            (meta.is_file() && !folder::link(&meta)).then_some((meta.modified().ok()?, id))
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.cmp(a));
    Ok(entries
        .into_iter()
        .take(100)
        .filter_map(|(_, id)| {
            let (_, name) = read(dir, id).ok()?;
            Some(json!({"id":id,"name":name}))
        })
        .collect())
}

pub(super) enum Request {
    Save(Value),
    Read(Option<Uuid>),
    Pending(Receiver<Result<Value, String>>),
}

impl Request {
    pub(super) fn save(plan: Value) -> Self {
        Self::Save(plan)
    }

    pub(super) fn read(id: Option<Uuid>) -> Self {
        Self::Read(id)
    }

    fn run(self, root: &Path) -> Result<Value, String> {
        let dir = directory(root, matches!(self, Self::Save(_)))?;
        match self {
            Self::Save(plan) => {
                let id = Uuid::new_v4();
                write(&dir.ok_or(UNAVAILABLE)?, &Saved { id, plan })?;
                Ok(json!({"ok":true,"id":id}))
            }
            Self::Read(Some(id)) => {
                let (record, _) = read(&dir.ok_or("manifest_not_found")?, id)?;
                Ok(json!({"ok":true,"id":id,"plan":record.plan}))
            }
            Self::Read(None) => {
                let rows = dir.as_deref().map(list).transpose()?.unwrap_or_default();
                Ok(json!({"ok":true,"manifests":rows}))
            }
            Self::Pending(_) => Err(UNAVAILABLE.into()),
        }
    }

    pub(super) fn poll(&mut self, app: &App) -> Result<Step, String> {
        if app.world.rlva.has("showinv") {
            return Err("restricted".into());
        }
        if let Self::Pending(rx) = self {
            return match rx.try_recv() {
                Ok(result) => result.map(Step::Finish),
                Err(TryRecvError::Empty) => Ok(Step::Wait),
                Err(TryRecvError::Disconnected) => Err(UNAVAILABLE.into()),
            };
        }
        let root = app.mcp.archive.root.clone().ok_or(UNAVAILABLE)?;
        let (tx, rx) = mpsc::channel();
        let request = std::mem::replace(self, Self::Pending(rx));
        app.scene.jobs.execute(move || {
            let _ = tx.send(request.run(&root));
        });
        Ok(Step::Wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({"name":"Garage","packages":[{
            "name":"Car","item":Uuid::new_v4(),"position":[10,20,30],
            "scripts":[{"name":"Drive","path":"src/drive.lsl"}]
        }]})
    }

    #[test]
    fn manifests_round_trip_without_overwriting_or_executing() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let plan = plan();
        assert_eq!(Request::read(None).run(&root).unwrap()["manifests"], json!([]));
        assert!(!root.exists());
        let saved = Request::save(plan.clone()).run(&root).unwrap();
        let id = serde_json::from_value::<Uuid>(saved["id"].clone()).unwrap();
        assert_eq!(
            Request::read(None).run(&root).unwrap()["manifests"],
            json!([{"id":id,"name":"Garage"}])
        );
        let dir = root.join("manifests");
        let mut changed = plan.clone();
        changed["name"] = json!("Different");
        assert!(write(&dir, &Saved { id, plan: changed }).is_err());
        assert_eq!(Request::read(Some(id)).run(&root).unwrap()["plan"], plan);
        let other = Uuid::new_v4();
        fs::copy(dir.join(format!("{id}.json")), dir.join(format!("{other}.json"))).unwrap();
        assert!(Request::read(Some(other)).run(&root).is_err());
        assert_eq!(list(&dir).unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifests_require_validated_paths_and_no_inline_scripts() {
        let mut invalid = plan();
        invalid["max_cost"] = json!(-1);
        assert!(validate(&invalid).is_err());
        for script in [
            json!({"name":"Drive","source":"some script"}),
            json!({"name":"Drive","path":"drive.lsl","source":"some script"}),
            json!(["Drive", "some script", null, null]),
        ] {
            invalid = plan();
            invalid["packages"][0]["scripts"][0] = script;
            assert!(validate(&invalid).is_err());
        }
        for path in [
            "../x.lsl",
            r"src\..\x.lsl",
            r"C:\x.lsl",
            "/x.lsl",
            "x:stream.lsl",
            "x.exe",
            "x\0.lsl",
        ] {
            invalid = plan();
            invalid["packages"][0]["scripts"][0]["path"] = json!(path);
            assert!(validate(&invalid).is_err());
        }
        assert!(asset(&json!({"path":"car.glb","physics":"../physics.dae"})).is_err());
        assert!(asset(&json!({"path":"../texture.png"})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn manifests_ignore_linked_files_and_refuse_linked_directories() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = directory(&root, true).unwrap().unwrap();
        let id = Uuid::new_v4();
        write(&root, &Saved { id, plan: plan() }).unwrap();
        let filename = format!("{id}.json");
        symlink(root.join(&filename), dir.join(&filename)).unwrap();
        assert!(read(&dir, id).is_err());
        assert!(list(&dir).unwrap().is_empty());
        fs::remove_file(dir.join(&filename)).unwrap();
        fs::remove_dir(&dir).unwrap();
        symlink(&root, &dir).unwrap();
        assert!(Request::save(plan()).run(&root).is_err());
        assert!(Request::read(Some(id)).run(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
