//! The import directory is local to each avatar.
//! A paired status request lists one level on its socket worker.
use super::Panel;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path};
use uuid::Uuid;

impl Panel {
    pub(super) fn restore_folder(&mut self, account: Option<Uuid>, saved: &HashMap<Uuid, String>) {
        if self.folder_account == account {
            return;
        }
        self.folder_account = account;
        self.picker = None;
        self.root = account.and_then(|id| saved.get(&id)).cloned().unwrap_or_default();
    }

    pub(super) fn remember_folder(&self, saved: &mut HashMap<Uuid, String>) -> bool {
        let Some(id) = self.folder_account else { return false };
        let path = self.root.trim();
        if !Path::new(path).is_absolute() {
            return saved.remove(&id).is_some();
        }
        if saved.get(&id).is_some_and(|old| old == path) {
            return false;
        }
        saved.insert(id, path.to_owned());
        true
    }
}

const PAGE: usize = 100;
const UNAVAILABLE: &str = "import_folder_unavailable";
const INVALID: &str = "invalid_import_subfolder";

#[cfg(windows)]
pub(super) fn link(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // A Windows junction can redirect outside the selected folder too.
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}
#[cfg(not(windows))]
pub(super) fn link(meta: &fs::Metadata) -> bool {
    meta.is_symlink()
}

pub(super) fn valid_script_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains([':', '\0'])
        && path
            .split(['/', '\\'])
            .all(|part| !matches!(part, "" | "." | "..") && !part.ends_with(['.', ' ']))
        && Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lsl") || e.eq_ignore_ascii_case("txt"))
}

pub(in crate::app) fn script_text(root: &str, relative: &str) -> Result<String, String> {
    use aurora_net::scripts::MAX_SOURCE;
    use std::io::Read;
    let root = Path::new(root);
    if !root.is_absolute() || !root.is_dir() {
        return Err(UNAVAILABLE.into());
    }
    let base = root.canonicalize().map_err(|_| UNAVAILABLE)?;
    let mut file = base.clone();
    let invalid = "invalid_script_path";
    if !valid_script_path(relative) {
        return Err(invalid.into());
    }
    for part in relative.split(['/', '\\']) {
        file.push(part);
        if link(&fs::symlink_metadata(&file).map_err(|_| "script_file_missing")?) {
            return Err(invalid.into());
        }
    }
    if !file.is_file() || !file.canonicalize().is_ok_and(|p| p.starts_with(&base)) {
        return Err(invalid.into());
    }
    let mut text = String::new();
    fs::File::open(&file)
        .map_err(|_| "script_file_missing")?
        .take(MAX_SOURCE as u64 + 4)
        .read_to_string(&mut text)
        .map_err(|_| "script_utf8_required")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.len() > MAX_SOURCE || text.trim().is_empty() || text.contains('\0') {
        return Err("invalid_script_name_or_source".into());
    }
    Ok(text.to_owned())
}

struct Page {
    files: Vec<String>,
    folders: Vec<String>,
    next: Option<usize>,
}

fn page(root: &Path, directory: &str, offset: usize) -> Result<Page, &'static str> {
    if !root.is_absolute() {
        return Err("absolute_import_directory_required");
    }
    let root = root.canonicalize().map_err(|_| UNAVAILABLE)?;
    if !root.is_dir() {
        return Err(UNAVAILABLE);
    }
    let mut dir = root.clone();
    if !directory.is_empty() {
        if directory.len() > 4096 || directory.contains(['\\', ':', '\0']) {
            return Err(INVALID);
        }
        for name in directory.split('/') {
            if !matches!(Path::new(name).components().next(), Some(Component::Normal(_))) {
                return Err(INVALID);
            }
            dir.push(name);
            let meta = dir.symlink_metadata().map_err(|_| "import_subfolder_unavailable")?;
            if !meta.is_dir() || link(&meta) {
                return Err(INVALID);
            }
        }
        dir = dir.canonicalize().map_err(|_| INVALID)?;
        if !dir.starts_with(&root) {
            return Err(INVALID);
        }
    }
    let failed = if directory.is_empty() {
        UNAVAILABLE
    } else {
        "import_subfolder_unavailable"
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|_| failed)? {
        let entry = entry.map_err(|_| failed)?;
        let meta = entry.metadata().map_err(|_| failed)?;
        if link(&meta) || !(meta.is_file() || meta.is_dir()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else { continue };
        names.push((name, meta.is_dir()));
    }
    names.sort_unstable();
    let end = offset.saturating_add(PAGE);
    let mut page = Page {
        files: Vec::new(),
        folders: Vec::new(),
        next: (end < names.len()).then_some(end),
    };
    for (name, folder) in names.into_iter().skip(offset).take(PAGE) {
        let relative = if directory.is_empty() {
            name
        } else {
            format!("{directory}/{name}")
        };
        if folder {
            page.folders.push(relative);
        } else {
            page.files.push(relative);
        }
    }
    Ok(page)
}

pub(super) fn add_listing(answer: &mut Value, directory: &str, offset: u32) {
    answer["files"] = json!([]);
    answer["folders"] = json!([]);
    answer["next_offset"] = Value::Null;
    let Some(folder) = answer["import_folder"].as_str() else { return };
    match page(Path::new(folder), directory, offset as usize) {
        Ok(list) => {
            answer["files"] = json!(list.files);
            answer["folders"] = json!(list.folders);
            answer["next_offset"] = json!(list.next);
        }
        Err(reason) => {
            if matches!(reason, UNAVAILABLE | "absolute_import_directory_required") {
                answer["uploads"] = json!(false);
            }
            answer["import_error"] = json!(reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_utf8_scripts_inside_the_chosen_folder_only() {
        let dir = std::env::temp_dir().join(format!("mcp-script-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("cab")).unwrap();
        fs::write(dir.join("cab/Drive.lsl"), "\u{feff}default { }").unwrap();
        fs::write(dir.join("input.dat"), "other").unwrap();
        let root = dir.to_str().unwrap();
        assert_eq!(script_text(root, "cab/Drive.lsl").unwrap(), "default { }");
        for path in ["../Drive.lsl", "/cab/Drive.lsl", "cab\\..\\input.dat", "input.dat", "x:stream.lsl"] {
            assert!(script_text(root, path).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_chosen_account_recovers_the_folder_after_restart() {
        let id = Uuid::new_v4();
        let folder = std::env::temp_dir().join("SL Assets").to_str().unwrap().to_owned();
        let mut saved = HashMap::new();
        let mut panel = Panel::default();
        panel.restore_folder(Some(id), &saved);
        panel.root = folder.clone();
        assert!(panel.remember_folder(&mut saved));
        assert!(!panel.remember_folder(&mut saved));
        panel.stop();
        assert_eq!(panel.root, folder);
        let mut reopened = Panel::default();
        reopened.restore_folder(Some(id), &saved);
        assert_eq!(reopened.root, folder);
        assert!(reopened.server.is_none() && reopened.clients.is_empty() && reopened.limit == 0);
        reopened.restore_folder(Some(Uuid::new_v4()), &saved);
        assert!(reopened.root.is_empty());
        reopened.restore_folder(None, &saved);
        reopened.root = folder.clone();
        assert!(!reopened.remember_folder(&mut saved));
        reopened.restore_folder(Some(id), &saved);
        reopened.root.clear();
        assert!(reopened.remember_folder(&mut saved));
        assert!(saved.is_empty());
    }

    #[test]
    fn status_lists_fresh_relative_paths_one_page_at_a_time() {
        let root = std::env::temp_dir().join(format!("mcp-folder-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("LN64")).unwrap();
        let file = root.join("LN64/long nose.dae");
        fs::write(&file, "private bytes").unwrap();
        fs::write(root.join("package.zip"), "").unwrap();
        let mut answer = json!({"ok":true,"uploads":true,"import_folder":root});
        add_listing(&mut answer, "", 0);
        assert_eq!(answer["files"], json!(["package.zip"]));
        assert_eq!(answer["folders"], json!(["LN64"]));
        add_listing(&mut answer, "LN64", 0);
        assert_eq!(answer["files"], json!(["LN64/long nose.dae"]));
        assert!(!answer.to_string().contains("private bytes"));
        fs::remove_file(file).unwrap();
        for i in 0..=PAGE {
            fs::write(root.join(format!("LN64/{i:03}.png")), "").unwrap();
        }
        add_listing(&mut answer, "LN64", 0);
        assert_eq!(answer["files"].as_array().unwrap().len(), PAGE);
        assert_eq!(answer["next_offset"], PAGE);
        add_listing(&mut answer, "LN64", PAGE as u32);
        assert_eq!(answer["files"], json!(["LN64/100.png"]));
        assert!(answer["next_offset"].is_null());
        for invalid in ["/", "..", "LN64/..", r"C:\other", r"LN64\..", "LN64//x", "LN64/.", "package.zip"] {
            assert_eq!(page(&root, invalid, 0).err(), Some(INVALID));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.parent().unwrap(), root.join("outside")).unwrap();
            assert_eq!(page(&root, "outside", 0).err(), Some(INVALID));
            assert_eq!(page(&root, "", 0).unwrap().folders, vec!["LN64"]);
        }
        fs::remove_dir_all(&root).unwrap();
        add_listing(&mut answer, "", 0);
        assert_eq!(answer["import_error"], UNAVAILABLE);
        assert_eq!(answer["uploads"], false);
        assert_eq!(answer["files"], json!([]));
    }
}
