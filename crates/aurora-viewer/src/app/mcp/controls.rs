//! Short movement holds enter the ordinary avatar input path for a single
//! frame at a time. Never post key events or change the user's held keys.
use super::{App, Step, Work, capture};
use crate::agent::MoveInput;
use crate::app::MouseMode;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod trial;
pub(super) use trial::{Segment, Trial};

const MAX_HOLD_MS: u32 = 5_000;

pub(super) struct Drive {
    session: Uuid,
    region: Option<(u32, u32)>,
    seat: Uuid,
    start: Instant,
    duration: Duration,
    keys: MoveInput,
}

fn parse(keys: &[String], duration_ms: u32) -> Result<MoveInput, String> {
    if !(1..=MAX_HOLD_MS).contains(&duration_ms) {
        return Err("duration_ms_must_be_1_to_5000".into());
    }
    let mut input = MoveInput::default();
    for key in keys {
        let pressed = match key.as_str() {
            "forward" => &mut input.forward,
            "back" => &mut input.back,
            "left" => &mut input.turn_left,
            "right" => &mut input.turn_right,
            "strafe_left" => &mut input.strafe_left,
            "strafe_right" => &mut input.strafe_right,
            "up" => &mut input.up,
            "down" => &mut input.down,
            _ => return Err("unknown_movement_key".into()),
        };
        if std::mem::replace(pressed, true) {
            return Err("duplicate_movement_key".into());
        }
    }
    if (input.forward && input.back)
        || (input.turn_left && input.turn_right)
        || (input.strafe_left && input.strafe_right)
        || (input.up && input.down)
    {
        return Err("opposing_movement_keys".into());
    }
    Ok(input)
}

fn user_moving(input: &MoveInput) -> bool {
    input.stop || input.run || input.resets_camera(false)
}

fn available(app: &App, session: Uuid, input: &MoveInput) -> Result<(), String> {
    if !app.mcp.control_access {
        return Err("enable_control_access_in_mcp_session".into());
    }
    if app.mcp.pause
        || app.mcp.server.is_none()
        || app.mcp.agent != app.world.agent_id
        || !app.mcp.clients.contains(&session)
        || !app.mcp_ready()
        || app.scene_paused()
        || app.photo_world_frozen()
        || app.avatar_studio.active
        || app.studio_transition.busy()
        || app.camera.free().is_some()
        || app.game_control.flycam
        || app.joystick.active
    {
        return Err("movement_unavailable".into());
    }
    if user_moving(&app.input)
        || app.mouse_mode == MouseMode::Steer
        || app.autopilot.is_some()
        || app.autopilot_flags != 0
        || app.follow_recovery.is_some()
        || app.selection_turn.is_some()
    {
        return Err("user_moving".into());
    }
    let agent = &app.world.agent;
    if (input.up && !agent.flying && app.world.rlva.has("jump"))
        || (agent.flying && app.world.rlva.has("fly"))
        || (agent.is_sitting() && app.world.rlva.has("unsit"))
        || (agent.seated && app.world.rlva_sit_id().is_nil())
    {
        return Err("movement_restricted_or_seat_unknown".into());
    }
    Ok(())
}

impl Drive {
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= self.duration
    }

    fn frame(&self, now: Instant, region: Option<(u32, u32)>, seat: Uuid) -> Option<MoveInput> {
        if self.expired(now) || self.region != region || self.seat != seat {
            return None;
        }
        Some(MoveInput {
            turn_held: now.saturating_duration_since(self.start).as_secs_f32(),
            ..self.keys
        })
    }
}

fn check_owner(app: &App, session: Uuid, now: Instant) -> Result<(), String> {
    if app.mcp.drive.as_ref().is_some_and(|d| !d.expired(now) && d.session != session) {
        return Err("controls_held_by_another_client".into());
    }
    Ok(())
}

/// Release is also accepted while a different tool is waiting for a reply.
pub(super) fn release(app: &mut App, session: Uuid) -> Result<Value, String> {
    check_owner(app, session, Instant::now())?;
    if let Some(job) = &mut app.mcp.job
        && let Work::Drive(trial) = &mut job.work
    {
        if session != job.session {
            return Err("controls_held_by_another_client".into());
        }
        trial.interrupt("released");
    }
    app.mcp.drive = None;
    Ok(json!({"ok":true, "released":true}))
}

pub(super) fn set(app: &mut App, session: Uuid, keys: &[String], duration_ms: u32) -> Result<Step, String> {
    if keys.is_empty() {
        return release(app, session).map(Step::Finish);
    }
    let input = parse(keys, duration_ms)?;
    let start = Instant::now();
    check_owner(app, session, start)?;
    available(app, session, &input)?;
    app.mcp.drive = Some(Drive {
        session,
        region: app.world.main_origin(),
        seat: app.world.rlva_sit_id(),
        start,
        duration: Duration::from_millis(u64::from(duration_ms)),
        keys: input,
    });
    Ok(Step::Finish(json!({
        "ok":true,"accepted":true,"keys":keys,"duration_ms":duration_ms,
        "seated":app.world.agent.seated,"mouselook":app.camera.mouselook()
    })))
}

impl App {
    /// Called after physical input and autopilot have been sampled. A manual
    /// takeover cancels the hold permanently, even if the key is released.
    pub(in crate::app) fn mcp_drive_frame(&mut self) {
        // The job owns the sequence. Dropping the job on stop or a region
        // change also releases all its keys, even during camera warm-up.
        if self.mcp.job.as_ref().is_some_and(|job| matches!(job.work, Work::Drive(_))) {
            if let Some(mut job) = self.mcp.job.take() {
                if let Work::Drive(trial) = &mut job.work {
                    trial.frame(self, job.session);
                }
                self.mcp.job = Some(job);
            }
            return;
        }
        let Some(drive) = self.mcp.drive.as_ref() else { return };
        let now = Instant::now();
        if let Some(keys) = drive.frame(now, self.world.main_origin(), self.world.rlva_sit_id())
            && available(self, drive.session, &keys).is_ok()
        {
            if keys.up {
                self.world.agent.record_jump_input(now);
            }
            self.input = keys;
        } else {
            self.mcp.drive = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_net::control;

    #[test]
    fn driving_uses_the_normal_vehicle_and_mouselook_flags() {
        let keys = parse(&["forward".into(), "left".into()], 300).unwrap();
        let agent = crate::agent::AgentState::default();
        let flags = agent.control_flags(&keys, false);
        assert_ne!(flags & control::AT_POS, 0);
        assert_ne!(flags & control::YAW_POS, 0);
        assert_eq!(flags & control::LEFT_POS, 0);
        let ml = agent.control_flags(&keys, true);
        assert_ne!(ml & control::LEFT_POS, 0);
        assert_eq!(ml & control::YAW_POS, 0);
    }

    #[test]
    fn limits_and_movement_keys_are_strict() {
        for key in ["chat", "Enter", "F12", "w", "forward "] {
            assert!(parse(&[key.into()], 100).is_err());
        }
        for (a, b) in [
            ("up", "down"),
            ("left", "right"),
            ("forward", "back"),
            ("strafe_left", "strafe_right"),
            ("up", "up"),
        ] {
            assert!(parse(&[a.into(), b.into()], 100).is_err());
        }
        assert!(parse(&["back".into()], 0).is_err());
        assert!(parse(&["back".into()], 5_000).is_ok());
        assert!(parse(&["back".into()], 5_001).is_err());
    }

    #[test]
    fn manual_movement_braking_and_joystick_take_priority() {
        assert!(!user_moving(&MoveInput::default()));
        for key in ["forward", "back", "left", "right", "strafe_left", "strafe_right", "up", "down"] {
            assert!(user_moving(&parse(&[key.into()], 1).unwrap()));
        }
        assert!(user_moving(&MoveInput {
            stop: true,
            ..Default::default()
        }));
        assert!(user_moving(&MoveInput {
            joystick_yaw: 0.25,
            ..Default::default()
        }));
        assert!(user_moving(&MoveInput {
            pad_yaw: -0.5,
            ..Default::default()
        }));
    }

    #[test]
    fn timed_input_stays_on_the_original_seat_and_region() {
        let start = Instant::now();
        let hold = Drive {
            session: Uuid::from_u128(1),
            region: Some((256, 512)),
            seat: Uuid::from_u128(2),
            start,
            duration: Duration::from_millis(300),
            keys: parse(&["left".into()], 300).unwrap(),
        };
        let mid = start + Duration::from_millis(150);
        assert_eq!(hold.frame(mid, hold.region, hold.seat).unwrap().turn_held, 0.15);
        assert!(hold.frame(start + hold.duration, hold.region, hold.seat).is_none());
        assert!(hold.frame(mid, hold.region, Uuid::nil()).is_none());
        assert!(hold.frame(mid, Some((512, 512)), hold.seat).is_none());
    }
}
