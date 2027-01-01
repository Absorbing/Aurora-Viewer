//! Interactions go through the same command and notification paths as the viewer.
use super::{Action, App, Step, objects};
use crate::{
    build,
    world::notifications::{Data, Response},
};
use aurora_net::{ChatType, NetCommand};
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn valid_command(channel: i32, text: &str) -> bool {
    channel != 0 && channel != i32::MAX && !text.trim().is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
}

fn seat(app: &mut App, object: Uuid, sit: bool, started: &mut Option<Instant>) -> Result<Step, String> {
    let idx = objects::editable(app, object)?;
    let w = &app.world;
    if !matches!(build::select_type(w, idx), build::SelectType::World) {
        return Err("world_seat_required".into());
    }
    let o = w.objects.get(idx).ok_or("unknown_object")?;
    let current = w
        .objects
        .index_of_uuid(&w.agent_id)
        .and_then(|i| w.objects.get(i))
        .and_then(|a| w.objects.parent_of(a));
    let on_target = current.is_some_and(|i| build::root_of(w, i) == build::root_of(w, idx));
    if let Some(when) = started {
        if (sit && on_target && w.agent.is_sitting()) || (!sit && !w.agent.is_sitting() && current.is_none()) {
            return Ok(Step::Finish(json!({"ok":true,"object":object,"seated":sit})));
        }
        if when.elapsed() > Duration::from_secs(12) {
            return Err("seat_change_unconfirmed".into());
        }
        return Ok(Step::Wait);
    }
    let cmd = if sit {
        if w.agent.is_sitting() || current.is_some() {
            return Err("already_seated".into());
        }
        NetCommand::RequestSit {
            handle: o.key.region,
            target: object,
            offset: glam::Vec3::ZERO,
        }
    } else {
        if !on_target || !w.agent.is_sitting() {
            return Err("not_on_requested_seat".into());
        }
        NetCommand::OneShotControl(aurora_net::control::STAND_UP)
    };
    if !w.rlva_allows_command(&cmd, Uuid::nil()) {
        return Err("seat_change_denied".into());
    }
    *started = Some(Instant::now());
    Ok(Step::send(cmd))
}

pub(super) fn poll(app: &mut App, action: &Action, started: &mut Option<Instant>, session: Uuid) -> Result<Step, String> {
    let w = &app.world;
    match action {
        Action::ScriptOutput { object, after_ms } => app.mcp.journal.output(app, session, *object, *after_ms),
        Action::Touch { object } => {
            let i = objects::editable(app, *object)?;
            let o = w.objects.get(i).ok_or("unknown_object")?;
            let (handle, local_id) = (o.key.region, o.key.local_id);
            if !w.rlva_can_touch(handle, local_id) {
                return Err("touch_denied".into());
            }
            app.send(NetCommand::Touch { handle, local_id });
            Ok(Step::Finish(json!({"ok":true,"object":object,"submitted":true})))
        }
        Action::Sit { object } => seat(app, *object, true, started),
        Action::Stand { object } => seat(app, *object, false, started),
        Action::Chat { channel, message } => {
            let channel = *channel;
            if !valid_command(channel, message) || !w.rlva.allows_channel(channel) {
                return Err("script_channel_or_message_denied".into());
            }
            // Like the viewer's radar, use ScriptDialogReply for negative channels.
            let cmd = if channel < 0 {
                NetCommand::ScriptDialogReply {
                    sender: None,
                    object_id: w.agent_id,
                    channel,
                    index: 1,
                    label: message.clone(),
                }
            } else {
                NetCommand::Chat {
                    message: message.clone(),
                    channel,
                    chat_type: ChatType::Normal,
                }
            };
            if !w.rlva_allows_command(&cmd, Uuid::nil()) {
                return Err("channel_denied".into());
            }
            app.send(cmd);
            Ok(Step::Finish(json!({"ok":true,"channel":channel,"submitted":true})))
        }
        Action::Dialogs { object, .. } | Action::DialogReply { object, .. } | Action::TextReply { object, .. } => {
            let idx = w.objects.index_of_uuid(object).ok_or("unknown_object")?;
            let reading = matches!(action, Action::Dialogs { .. });
            // A no-mod HUD can still open owner menus. Require a live HUD
            // attached to this avatar. This never authorizes a build edit.
            if let Some(root) = w.hud_root(idx) {
                if !app.mcp.hud_access
                    || !app.huds_shown()
                    || w.rlva_locked_attachment(idx)
                    || w.concealed(idx)
                    || w.rlva_drops_picks()
                    || !w
                        .objects
                        .index_of_uuid(&w.agent_id)
                        .and_then(|i| w.objects.get(i))
                        .is_some_and(|me| w.objects.children_of(&me.key).contains(&root))
                {
                    return Err("hud_dialog_denied".into());
                }
                if !reading && objects::locked(app, idx) {
                    return Err("user_editing_linkset".into());
                }
            } else if reading {
                objects::readable(app, *object)?;
            } else {
                objects::editable(app, *object)?;
            }
            let history = matches!(action, Action::Dialogs { history: Some(true), .. });
            if w.rlva.has("shownames") || w.rlva.has("recvchat") {
                return Err("dialog_restricted".into());
            }
            let root = build::root_of(w, idx);
            let mut menus = Vec::new();
            for n in w
                .notifications
                .list
                .iter()
                .rev()
                .filter(|n| n.interactive() && n.time >= app.mcp.started)
            {
                let (source, buttons, channel, textbox) = match &n.data {
                    Data::Dialog {
                        object, buttons, channel, ..
                    } => (object, buttons.as_slice(), channel, false),
                    Data::TextBox { object, channel, .. } => (object, &[][..], channel, true),
                    _ => continue,
                };
                if !w.objects.index_of_uuid(source).is_some_and(|i| build::root_of(w, i) == root) {
                    continue;
                }
                if let Action::TextReply { dialog, text, .. } = action {
                    if !textbox
                        || n.id != *dialog
                        || source != object
                        || !n.text.is_empty()
                        || !w.rlva.allows_channel(*channel)
                        || !valid_command(*channel, text)
                        || text.len() > crate::world::notifications::TEXT_BOX_MAX_BYTES
                    {
                        return Err("textbox_changed_draft_or_denied".into());
                    }
                    let entry = app
                        .world
                        .notifications
                        .list
                        .iter_mut()
                        .find(|e| e.id == *dialog)
                        .ok_or("textbox_closed")?;
                    entry.text.clone_from(text);
                    let (cmds, _) = app.world.respond_notification(*dialog, Response::SendText);
                    if !matches!(cmds.as_slice(), [NetCommand::ScriptDialogReply { .. }]) {
                        return Err("textbox_not_sent".into());
                    }
                    for cmd in cmds {
                        app.send(cmd);
                    }
                    return Ok(Step::Finish(json!({"ok":true,"object":object,"dialog":dialog,"submitted":true})));
                }
                if let Action::DialogReply { dialog, index, label, .. } = action {
                    if n.id != *dialog {
                        return Err("menu_changed_or_denied".into());
                    }
                    if source != object
                        || buttons.get(*index) != Some(label)
                        || !w.rlva.allows_channel(*channel)
                        || (*channel == 0 && w.rlva.has("sendchat"))
                    {
                        return Err("menu_changed_or_denied".into());
                    }
                    let (cmds, _) = app.world.respond_notification(*dialog, Response::Button(*index));
                    if !matches!(cmds.as_slice(), [NetCommand::ScriptDialogReply { .. }]) {
                        return Err("dialog_no_longer_open".into());
                    }
                    for cmd in cmds {
                        app.send(cmd)
                    }
                    return Ok(Step::Finish(json!({"ok":true,"object":object,"dialog":dialog,"submitted":true})));
                }
                menus.push(json!({"object":source,"dialog":n.id,"message":n.body,"textbox":textbox,"buttons":buttons,"channel":channel}));
                if !history || menus.len() == 15 {
                    break;
                }
            }
            if !reading {
                return Err("dialog_no_longer_open".into());
            }
            Ok(Step::Finish(json!({"ok":true,"object":object,"dialogs":menus})))
        }
        _ => Err("invalid_operation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_stay_on_script_channels() {
        assert!(valid_command(-42042, "poll"));
        assert!(valid_command(42042, "dock SR42"));
        assert!(!valid_command(0, "hello"));
        assert!(!valid_command(i32::MAX, "debug"));
        assert!(!valid_command(12, "first\nsecond"));
    }
}
