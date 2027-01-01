//! Keep a small, display-only receipt for each call. Never retain script source,
//! owner messages, PNGs, paths or the body of chat commands in the activity feed.
use super::{Action, App, code, objects};
use aurora_i18n::tr;
use serde_json::Value;
use uuid::Uuid;

pub(super) struct Entry {
    pub id: Uuid,
    pub method: &'static str,
    pub when: String,
    pub client: String,
    pub status: &'static str,
    pub subject: String,
    pub info: Vec<String>,
    pub details: Vec<String>,
    pub(super) object: Option<Uuid>,
    pub targets: Vec<Uuid>,
}
pub(super) fn title(method: &str) -> String {
    match method {
        "nearby" => tr!("mcp-act-nearby").to_string(),
        "inspect" => tr!("mcp-act-inspect").to_string(),
        "put_content" => tr!("mcp-act-put").to_string(),
        "read_notecard" => tr!("mcp-act-note-read").to_string(),
        "write_notecard" => tr!("mcp-act-note-write").to_string(),
        "get_next_owner" => tr!("mcp-act-perm-read").to_string(),
        "set_next_owner" => tr!("mcp-act-perm-write").to_string(),
        "rename_object" => tr!("mcp-act-rename-object").to_string(),
        "take_copy" => tr!("mcp-act-take-copy").to_string(),
        "burst" => tr!("mcp-act-burst").to_string(),
        "verify" => tr!("mcp-act-verify").to_string(),
        "contents" => tr!("mcp-act-contents").to_string(),
        "script" => tr!("mcp-act-script").to_string(),
        "script_source" => tr!("mcp-act-script-source").to_string(),
        "find_scripts" => tr!("mcp-act-find-scripts").to_string(),
        "script_output" => tr!("mcp-act-script-output").to_string(),
        "script_errors" => tr!("mcp-act-script-errors").to_string(),
        "rename_content" => tr!("mcp-act-rename-content").to_string(),
        "remove_script" => tr!("mcp-act-remove-script").to_string(),
        "screenshot" => tr!("mcp-act-screenshot").to_string(),
        "worn" => tr!("mcp-act-worn").to_string(),
        "attachment_points" => tr!("mcp-act-attachment-points").to_string(),
        "wear" => tr!("mcp-act-wear").to_string(),
        "unwear" => tr!("mcp-act-unwear").to_string(),
        "move_layer" => tr!("mcp-act-move-layer").to_string(),
        "shape" => tr!("mcp-act-shape").to_string(),
        "adjust_shape" => tr!("mcp-act-adjust-shape").to_string(),
        "restore_shape" => tr!("mcp-act-restore-shape").to_string(),
        "inventory" => tr!("mcp-act-inventory").to_string(),
        "folders" => tr!("mcp-act-folders").to_string(),
        "organize" => tr!("mcp-act-organize").to_string(),
        "quote" => tr!("mcp-act-quote").to_string(),
        "upload" => tr!("mcp-act-upload").to_string(),
        "apply" => tr!("mcp-act-apply").to_string(),
        "rez" => tr!("mcp-act-rez").to_string(),
        "confirm_rez" => tr!("mcp-act-confirm-rez").to_string(),
        "transform" => tr!("mcp-act-transform").to_string(),
        "link" => tr!("mcp-act-link").to_string(),
        "touch" => tr!("mcp-act-touch").to_string(),
        "sit" => tr!("mcp-act-sit").to_string(),
        "stand" => tr!("mcp-act-stand").to_string(),
        "chat" => tr!("mcp-act-chat").to_string(),
        "dialogs" => tr!("mcp-act-dialogs").to_string(),
        "dialog_reply" => tr!("mcp-act-dialog-reply").to_string(),
        _ => method.replace('_', " "),
    }
}
fn xyz([x, y, z]: [f32; 3]) -> String {
    format!("({x:.2}, {y:.2}, {z:.2})")
}
fn number(label: impl std::fmt::Display, count: impl std::fmt::Display) -> String {
    format!("{label}  {count}")
}
fn item(app: &App, id: &Uuid) -> String {
    app.world
        .inventory
        .items
        .get(id)
        .map(|it| it.name.clone())
        .unwrap_or_else(|| code(*id))
}
fn subject(app: &App, id: Uuid) -> String {
    objects::name(app, id).map(str::to_owned).unwrap_or_else(|| code(id))
}
impl Entry {
    pub fn title(&self) -> String {
        title(self.method)
    }
    pub fn begin(app: &App, action: &Action, session: Uuid) -> Self {
        use Action::*;
        let mut row = Self {
            id: Uuid::new_v4(),
            method: action.label(),
            client: code(session),
            when: chrono::Local::now().format("%H:%M:%S").to_string(),
            status: "running",
            object: None,
            targets: Vec::new(),
            subject: String::new(),
            info: Vec::new(),
            details: Vec::new(),
        };
        row.object = match action {
            GetNextOwner { object, .. } | SetNextOwner { object, .. } => *object,
            PutContent { object, .. }
            | WriteNotecard { object, .. }
            | ReadNotecard { object, .. }
            | RenameObject { object, .. }
            | TakeCopy { object, .. } => Some(*object),
            TakeObject { object, .. }
            | HudGesture { object, .. }
            | VerifyTransform { object, .. }
            | ObjectDetails { object }
            | EditObject { object, .. }
            | Duplicate { object, .. }
            | Unlink { object, .. }
            | ScriptControl { object, .. }
            | Wait { object, .. }
            | TextReply { object, .. }
            | Views { object: Some(object), .. }
            | Inspect { object }
            | ScriptOutput { object, .. }
            | ScriptErrors { object }
            | ScriptSource { object, .. }
            | FindScripts { object, .. }
            | Touch { object }
            | Sit { object }
            | Stand { object }
            | Dialogs { object, .. }
            | DialogReply { object, .. }
            | Contents { object, .. }
            | ReplaceMesh { object, .. }
            | VerifyMaterial { object, .. }
            | Apply { object, .. }
            | Script { object, .. }
            | Transform { object, .. }
            | RenameContent { object, .. }
            | RemoveScript { object, .. }
            | ConfirmRez { object, .. } => Some(*object),
            Verify { targets, .. } if targets.len() == 1 => Some(targets[0].object),
            Link { objects } => objects.first().copied(),
            _ => None,
        };
        if let Some(id) = row.object {
            row.subject = subject(app, id);
            row.details.push(id.to_string());
        }
        row.targets = match action {
            ReplaceMesh { object, replacement, .. } => vec![*object, *replacement],
            Link { objects } => objects.clone(),
            Verify { targets, .. } => targets.iter().map(|t| t.object).collect(),
            _ => row.object.into_iter().collect(),
        };
        match action {
            Drive { steps, shots_ms, .. } => row.info.push(format!("{} inputs, {} photos", steps.len(), shots_ms.len())),
            Views { angles, .. } => row.info.push(format!("{} views", if angles.is_empty() { 4 } else { angles.len() })),
            ScriptControl { item: id, operation, .. } => row.info.push(format!("{operation:?} {id}")),
            Wait { event, .. } => row.info.push(format!("{event:?}")),
            EditObject {
                faces,
                physics,
                description,
                dry_run,
                ..
            } => {
                if *dry_run {
                    row.info.push("Preview".into());
                }
                if let Some(faces) = faces {
                    row.info.push(format!("{} faces", faces.len()));
                }
                if physics.is_some() {
                    row.info.push("Physics".into());
                }
                if description.is_some() {
                    row.info.push("Description".into());
                }
            }
            Wear { item: id, dry_run, .. }
            | Unwear { item: id, dry_run }
            | MoveLayer { item: id, dry_run, .. }
            | AdjustShape { item: id, dry_run, .. }
            | RestoreShape { item: id, dry_run, .. } => {
                row.subject = item(app, id);
                row.details.push(id.to_string());
                if *dry_run {
                    row.info.push(tr!("mcp-swap-preview").to_owned());
                }
                match action {
                    Wear { point: Some(p), .. } if *p != 0 => row.info.push(number(tr!("mcp-act-point"), p)),
                    MoveLayer { index, .. } => row.info.push(number(tr!("mcp-act-layer"), index.saturating_add(1))),
                    AdjustShape { changes, name, .. } => {
                        row.info.push(format!("→ {name}"));
                        row.info.push(number(tr!("mcp-act-sliders"), changes.len()));
                        row.details
                            .extend(changes.iter().take(100).map(|v| format!("#{}   {:.2}%", v.id, v.value)));
                    }
                    RestoreShape { backup_item, .. } => row.info.push(format!("→ {}", item(app, backup_item))),
                    _ => {}
                }
            }
            Script { name, .. } | RemoveScript { name, .. } => row.info.push(name.clone()),
            RenameContent { name, new_name, .. } => row.info.push(format!("{name} → {new_name}")),
            PutContent { item: id, .. } => row.info.push(item(app, id)),
            RenameObject { name, .. } | WriteNotecard { name, .. } => row.info.push(name.clone()),
            SetNextOwner {
                copy, modify, transfer, ..
            } => row.info.push(format!(
                "C {}   M {}   T {}",
                u8::from(*copy),
                u8::from(*modify),
                u8::from(*transfer)
            )),
            ScriptSource { item, .. } => row.details.push(item.to_string()),
            Transform {
                position, rotation, scale, ..
            } => {
                if let Some(v) = position {
                    row.info.push(xyz(*v))
                }
                if let Some(v) = scale {
                    row.info.push(format!("↔ {} m", xyz(*v)))
                }
                if let Some(q) = rotation {
                    row.info.push(format!("↻ {q:.3?}"))
                }
            }
            Screenshot {
                eye,
                target,
                width,
                height,
                midday,
                lod_factor,
                ..
            } => {
                row.subject = format!("{} × {}", width.unwrap_or(1280), height.unwrap_or(720));
                row.info.push(format!("{} → {}", xyz(*eye), xyz(*target)));
                if *midday == Some(true) {
                    row.info.push(tr!("mcp-act-midday").to_string())
                }
                if let Some(v) = lod_factor {
                    row.info.push(format!("LOD {v:.1}"))
                }
            }
            Chat { channel, .. } => row.subject = format!("/{channel}"),
            Burst { count, interval_ms, .. } => row.subject = format!("{count} × {interval_ms} ms"),
            DialogReply { label, .. } => row.info.push(label.clone()),
            Inventory { query, .. } | Folders { query, .. } => row.subject = query.clone().unwrap_or_default(),
            Nearby { radius, .. } => row.subject = format!("{} m", radius.unwrap_or(64.)),
            Organize { folder, .. } => row.subject = folder.name.clone().or_else(|| folder.id.map(code)).unwrap_or_default(),
            Upload { spec, .. } => row.subject = spec.display_name().to_owned(),
            Install { plan } => row.subject.clone_from(&plan.name),
            Rez { item: id, position, .. } => {
                row.subject = item(app, id);
                if let Ok(point) = position.resolve(app) {
                    row.info.push(xyz(point.to_array()))
                }
            }
            ReplaceMesh { replacement, dry_run, .. } => {
                row.info.push(subject(app, *replacement));
                row.details.push(replacement.to_string());
                if dry_run.unwrap_or(true) {
                    row.info.push(tr!("mcp-swap-preview").to_owned());
                }
            }
            HudClick { x, y, .. } => row.subject = format!("HUD {:.1}% × {:.1}%", x * 100., y * 100.),
            VerifyMaterial { item: id, face, .. } | Apply { item: id, face, .. } => {
                row.info.push(item(app, id));
                row.info.push(number(tr!("mcp-act-face"), face))
            }
            Link { objects } => row.info.push(number(tr!("mcp-act-objects"), objects.len())),
            _ => {}
        }
        if let Some(run) = &app.mcp.run {
            row.subject = if matches!(action, Verify { targets, .. } if targets.len() > 1) {
                run.report.name.clone()
            } else {
                run.report.packages[run.report.index].name.clone()
            };
        }
        row
    }
    pub fn finish(&mut self, app: &App, result: &Value) {
        self.status = if result["ok"] == true { "complete" } else { "failed" };
        if let Some(id) = self.object
            && app.mcp.run.is_none()
        {
            self.subject = subject(app, id)
        }
        if self.method == "shape"
            && let Some(name) = result["name"].as_str()
        {
            self.subject = name.to_owned();
        }
        if self.method == "adjust_shape"
            && let Some(id) = result["backup_item"].as_str()
        {
            self.details.push(number(tr!("mcp-act-shape-backup"), id));
        }
        if self.status == "failed" {
            if let Some(message) = result["simulator_message"].as_str() {
                self.details.push(message.to_owned());
            }
            self.info.push(result["error"].as_str().unwrap_or_default().replace('_', " "));
            return;
        }
        if let Some(n) = result["land_impact"].as_f64() {
            self.info.push(format!("{n:.1} LI"))
        }
        if let Some(n) = result["cost"].as_i64() {
            self.info.push(format!("L$ {n}"))
        }
        if let Some(n) = result["faces"].as_u64() {
            self.info.push(number(tr!("mcp-act-faces"), n))
        }
        if let Some(v) = result["position"].as_array()
            && v.len() == 3
        {
            self.info.push(xyz(std::array::from_fn(|i| v[i].as_f64().unwrap_or(0.) as f32)));
        }
        if let Some(n) = result["count"].as_u64() {
            self.info.push(number(tr!("mcp-sorted"), n))
        }
        if self.method == "script_source"
            && let Some(name) = result["name"].as_str()
        {
            self.info.push(name.to_owned())
        }
        if result["running"] == true {
            self.info.push(tr!("mcp-act-running").to_string())
        }
        if let Some(n) = result["checked"].as_u64() {
            self.info.push(number(tr!("mcp-act-links"), n));
            if result["complete"] == false {
                self.info.push(tr!("mcp-act-partial").to_string());
            }
        }
        if result["submitted"] == true {
            self.info.push(tr!("mcp-act-sent").to_string())
        }
        for (key, label) in [
            ("errors", "errors"),
            ("lines", "messages"),
            ("items", "items"),
            ("folders", "items"),
            ("dialogs", "items"),
            ("objects", "objects"),
            ("links", "links"),
        ] {
            let Some(values) = result[key].as_array() else { continue };
            let word = match label {
                "errors" => tr!("mcp-act-errors"),
                "messages" => tr!("mcp-act-messages"),
                "links" => tr!("mcp-act-links"),
                "objects" => tr!("mcp-act-objects"),
                _ => tr!("mcp-act-items"),
            };
            self.info
                .push(number(word, result["total"].as_u64().unwrap_or(values.len() as u64)));
            if !matches!(key, "objects" | "links" | "items" | "folders") {
                continue;
            }
            for v in values.iter().take(64) {
                let id = v["object"].as_str().and_then(|s| s.parse::<Uuid>().ok());
                let name = v["name"].as_str().map(str::to_owned).or_else(|| id.map(|id| subject(app, id)));
                if let Some(name) = name {
                    let tag = v["link"].as_u64().map(|n| format!("#{n}  ")).unwrap_or_default();
                    let li = v["land_impact"].as_f64().map(|n| format!("  ·  {n:.1} LI")).unwrap_or_default();
                    self.details.push(format!("{tag}{name}{li}"));
                }
            }
        }
    }
}
