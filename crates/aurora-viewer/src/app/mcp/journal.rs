//! Local trust is scoped to a single account and inventory root. Only digests
//! survive on the viewer side. Starting the listener always requires a click.
use super::{App, Panel, Step, objects};
use crate::{
    build,
    world::{ChatKind, Origin, World},
};
use aurora_net::ChatType;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

const KEEP: usize = 1000;

#[derive(Serialize, Deserialize, Clone)]
struct Line {
    time_ms: u64,
    object: Uuid,
    root: Uuid,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct Saved {
    keys: Vec<String>,
    lines: VecDeque<Line>,
}

#[derive(Default)]
pub(super) struct Journal {
    saved: Saved,
    path: Option<PathBuf>,
    pending: Option<(Uuid, String)>,
    pub remember: bool,
    sessions: HashSet<Uuid>,
    cursor: Option<SystemTime>,
    dirty: bool,
    writer: Option<mpsc::Receiver<bool>>,
    last_write: Option<Instant>,
    pub failed: bool,
}

fn digest(key: Uuid) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(Sha256::digest(key.as_bytes()))
}

fn save(path: &Path, data: &Saved) -> std::io::Result<()> {
    use std::{fs, io::Write};
    fs::create_dir_all(path.parent().expect("account directory"))?;
    if data.keys.is_empty() {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        };
    }
    let staging = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&staging)?;
    f.write_all(&serde_json::to_vec(data)?)?;
    f.sync_all()?;
    drop(f);
    fs::rename(staging, path)
}

fn kind(k: ChatKind) -> Option<&'static str> {
    Some(match k {
        ChatKind::Object(ChatType::Whisper) => "whisper",
        ChatKind::Object(ChatType::Normal) => "say",
        ChatKind::Object(ChatType::Shout) => "shout",
        ChatKind::Object(ChatType::Region) => "region",
        ChatKind::Object(ChatType::Other(9)) => "region_say_to",
        ChatKind::Object(ChatType::OwnerSay) => "owner_say",
        ChatKind::ObjectIm => "object_im",
        _ => return None,
    })
}

fn owned(w: &World, idx: usize) -> bool {
    w.objects.get(idx).is_some_and(|o| {
        !o.is_avatar()
            && !o.is_client_preview()
            && (o.owner_id == w.agent_id || (o.owner_id.is_nil() && o.update_flags & crate::ui::context::flags::OBJECT_YOU_OWNER != 0))
    })
}

fn restricted(w: &World) -> bool {
    w.rlva.has("shownames") || w.rlva.has("recvchat") || w.rlva.has("recvim")
}

impl Journal {
    pub(super) fn open(&mut self, account: Uuid, root: Uuid) {
        if account.is_nil() || root.is_nil() || self.path.is_some() {
            return;
        }
        let path = crate::settings::account_dir(&account)
            .join("mcp-local")
            .join(format!("{root}.json"));
        self.load_path(path);
    }
    fn load_path(&mut self, path: PathBuf) {
        if path.metadata().is_ok_and(|m| m.len() <= 8 * 1024 * 1024) {
            match std::fs::read(&path)
                .ok()
                .and_then(|data| serde_json::from_slice::<Saved>(&data).ok())
            {
                Some(saved) if saved.keys.len() <= 8 && saved.lines.len() <= KEEP => self.saved = saved,
                _ => self.failed = true,
            }
        }
        self.path = Some(path);
    }
    pub(super) fn pending(&mut self, session: Uuid, key: Option<Uuid>) {
        if self.pending.as_ref().is_none_or(|(id, _)| *id != session) {
            self.remember = false;
        }
        self.pending = key.filter(|v| !v.is_nil()).map(|key| (session, digest(key)));
    }
    pub(super) fn can_remember(&self) -> bool {
        self.path.is_some() && self.pending.is_some() && self.saved.keys.len() < 8
    }
    pub(super) fn has_keys(&self) -> bool {
        !self.saved.keys.is_empty()
    }
    pub(super) fn approve(&mut self, session: Uuid) {
        if self.remember
            && self.can_remember()
            && let Some((id, hash)) = self.pending.take()
            && id == session
        {
            if !self.saved.keys.contains(&hash) {
                self.saved.keys.push(hash);
            }
            self.sessions.insert(session);
            self.dirty = true;
            self.flush();
        }
        self.remember = false;
        self.pending = None;
    }
    pub(super) fn resume(&mut self, session: Uuid, key: Option<Uuid>) -> bool {
        if key.is_some_and(|key| !key.is_nil() && self.saved.keys.contains(&digest(key))) {
            self.sessions.insert(session);
            true
        } else {
            false
        }
    }
    pub(super) fn trusted(&self, session: Uuid) -> bool {
        self.sessions.contains(&session)
    }

    pub(super) fn observe(&mut self, w: &World, start: SystemTime) {
        let from = self.cursor.unwrap_or(start);
        let new = w.chat.iter().rev().take_while(|line| line.time > from);
        let mut lines = Vec::new();
        for line in new {
            self.cursor = Some(self.cursor.unwrap_or(from).max(line.time));
            if line.blocked || line.origin != Origin::Live || restricted(w) {
                continue;
            }
            let Some(ty) = kind(line.kind) else { continue };
            let Some(idx) = w.objects.index_of_uuid(&line.source) else {
                continue;
            };
            let root = build::root_of(w, idx);
            if !owned(w, root) {
                continue;
            }
            let Some(o) = w.objects.get(root) else { continue };
            let Ok(time) = line.time.duration_since(SystemTime::UNIX_EPOCH) else {
                continue;
            };
            lines.push(Line {
                time_ms: time.as_millis() as u64,
                object: line.source,
                root: o.full_id,
                name: line.from.clone(),
                kind: ty.to_owned(),
                text: line.text.clone(),
            });
        }
        if !lines.is_empty() {
            self.saved.lines.extend(lines.into_iter().rev());
            while self.saved.lines.len() > KEEP {
                self.saved.lines.pop_front();
            }
            self.dirty = self.has_keys();
        }
        if let Some(rx) = &self.writer {
            match rx.try_recv() {
                Ok(ok) => {
                    self.failed = !ok;
                    self.writer = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed = true;
                    self.writer = None;
                }
                _ => {}
            }
        }
        if self.dirty
            && self.writer.is_none()
            && self.last_write.is_none_or(|t| t.elapsed() > Duration::from_secs(1))
            && let Some(path) = self.path.clone()
        {
            let data = self.saved.clone();
            let (tx, rx) = mpsc::channel();
            self.last_write = Some(Instant::now());
            self.writer = Some(rx);
            self.dirty = false;
            if std::thread::Builder::new()
                .name("mcp-output".into())
                .spawn(move || {
                    let _ = tx.send(save(&path, &data).is_ok());
                })
                .is_err()
            {
                self.writer = None;
                self.failed = true;
            }
        }
    }

    pub(super) fn output(&self, app: &App, session: Uuid, object: Uuid, after: Option<u64>) -> Result<Step, String> {
        let w = &app.world;
        let idx = objects::readable(app, object)?;
        let root = build::root_of(w, idx);
        if !owned(w, root) || restricted(w) {
            return Err("owner_output_denied".into());
        }
        let root = w.objects.get(root).ok_or("unknown_object")?.full_id;
        let start = app
            .mcp
            .started
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let matched = self.saved.lines.iter().filter(|line| {
            line.root == root && (self.trusted(session) || line.time_ms >= start) && after.is_none_or(|cursor| line.time_ms > cursor)
        });
        let mut lines: Vec<_> = if after.is_some() {
            matched.collect()
        } else {
            matched.rev().take(50).collect()
        };
        if after.is_none() {
            lines.reverse();
        }
        // Include ties at a page boundary so an exclusive millisecond cursor is lossless.
        let total = lines.len();
        if let Some(boundary) = lines.get(49).map(|l| l.time_ms) {
            lines.retain(|l| l.time_ms <= boundary);
        }
        Ok(Step::Finish(json!({"ok":true,"object":object,"root":root,"untrusted":true,
            "next_after_ms":lines.last().map(|l|l.time_ms).or(after),"more":lines.len()<total,"lines":lines})))
    }

    fn flush(&mut self) {
        if let Some(rx) = self.writer.take() {
            self.failed = rx.recv() != Ok(true);
        }
        if self.dirty
            && let Some(path) = &self.path
        {
            self.failed = save(path, &self.saved).is_err();
            self.dirty = self.failed;
        }
    }
    pub(super) fn disconnect(&mut self) {
        self.flush();
        self.sessions.clear();
        self.pending = None;
        self.remember = false;
        self.cursor = None;
        if !self.has_keys() {
            self.saved.lines.clear();
        }
    }
    pub(super) fn revoke(&mut self) {
        self.saved = Saved::default();
        self.dirty = true;
        self.disconnect();
    }
}
impl Drop for Journal {
    fn drop(&mut self) {
        self.flush();
    }
}

impl Panel {
    pub(in crate::app) fn background_cap(&self, cap: f32, settings: &crate::settings::Settings, cli: Option<u32>) -> f32 {
        if cap == 0.0 || self.server.is_none() || self.clients.is_empty() || self.fps_target == 0 {
            return cap;
        }
        let target = super::super::under_user_cap(self.fps_target.min(120) as f32, settings);
        cap.max(target.min(cli.unwrap_or(120) as f32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_object_message_types_are_collected() {
        for ty in [
            ChatType::Normal,
            ChatType::Whisper,
            ChatType::Shout,
            ChatType::Region,
            ChatType::OwnerSay,
            ChatType::Other(9),
        ] {
            assert!(kind(ChatKind::Object(ty)).is_some());
            assert!(kind(ChatKind::Local(ty)).is_none());
        }
        assert_eq!(kind(ChatKind::ObjectIm), Some("object_im"));
        assert!(kind(ChatKind::Im).is_none());
        assert!(kind(ChatKind::Object(ChatType::Debug)).is_none());
    }
    #[test]
    fn trusted_key_survives_restart_but_revoke_forgets_it_and_lines() {
        let dir = std::env::temp_dir().join(format!("mcp-trust-{}", Uuid::new_v4()));
        let path = dir.join("test.json");
        let mut j = Journal::default();
        j.load_path(path.clone());
        let session = Uuid::new_v4();
        let key = Uuid::new_v4();
        j.pending(session, Some(key));
        j.remember = true;
        j.approve(session);
        j.saved.lines.push_back(Line {
            time_ms: 45,
            object: Uuid::new_v4(),
            root: Uuid::new_v4(),
            kind: "say".into(),
            name: "Cab".into(),
            text: "Ready".into(),
        });
        j.dirty = true;
        j.disconnect();
        let data = std::fs::read_to_string(&path).unwrap();
        assert!(!data.contains(&key.to_string()));
        let mut again = Journal::default();
        again.load_path(path.clone());
        assert_eq!(again.saved.lines.len(), 1);
        assert!(!again.resume(session, Some(Uuid::new_v4())));
        assert!(again.resume(Uuid::new_v4(), Some(key)));
        again.revoke();
        assert!(!path.exists());
        assert!(!again.resume(session, Some(key)));
        std::fs::remove_dir(dir).unwrap();
    }
}
