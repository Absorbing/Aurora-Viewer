//! A drive is a single bounded timeline, never a queue of asynchronous
//! holds. An input frame can be late, but cannot extend any deadline.
use super::{App, Duration, Instant, MoveInput, Step, Uuid, Value, available, capture, check_owner, json, parse};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub keys: Vec<String>,
    pub duration_ms: u32,
}

struct Leg {
    keys: MoveInput,
    end: Duration,
    frames: u32,
    first_ms: Option<u64>,
}

fn plan(steps: &[Segment], shots: &[u32]) -> Result<Vec<Leg>, String> {
    if !(1..=32).contains(&steps.len()) || shots.len() > 16 {
        return Err("invalid_drive_length".into());
    }
    let mut end = 0u32;
    let mut legs = Vec::with_capacity(steps.len());
    for step in steps {
        let keys = parse(&step.keys, step.duration_ms)?;
        end += step.duration_ms;
        legs.push(Leg {
            keys,
            end: Duration::from_millis(end.into()),
            frames: 0,
            first_ms: None,
        });
    }
    if end > 30_000 || shots.last().is_some_and(|&ms| ms > end) || shots.windows(2).any(|w| w[1].saturating_sub(w[0]) < 50) {
        return Err("invalid_drive_schedule".into());
    }
    Ok(legs)
}

fn input(legs: &mut [Leg], elapsed: Duration) -> Result<Option<(usize, MoveInput)>, &'static str> {
    let index = legs.partition_point(|leg| elapsed >= leg.end);
    if index > 0 && legs[index - 1].frames == 0 {
        return Err("drive_step_missed");
    }
    let since = if index == 0 { Duration::ZERO } else { legs[index - 1].end };
    let Some(leg) = legs.get_mut(index) else { return Ok(None) };
    leg.frames += 1;
    leg.first_ms.get_or_insert(elapsed.as_millis() as u64);
    Ok(Some((
        index,
        MoveInput {
            turn_held: (elapsed - since).as_secs_f32(),
            ..leg.keys
        },
    )))
}

// The seated avatar's velocity may stay at zero. Use the vehicle root's
// simulator velocity and +X axis for a seated test and label the source.
fn sample(app: &App, elapsed: Duration, step: Option<usize>) -> Value {
    let w = &app.world;
    let agent = &w.agent;
    let seat = w.rlva_sit_id();
    let vehicle = (!seat.is_nil() && agent.seated)
        .then(|| w.objects.index_of_uuid(&seat))
        .flatten()
        .and_then(|i| w.objects.get(crate::build::root_of(w, i)));
    let (velocity, forward) = vehicle.map_or_else(
        || (agent.drawn_velocity(), agent.forward()),
        |o| (o.velocity, o.rotation * glam::Vec3::X),
    );
    let heading = forward.y.atan2(forward.x).to_degrees().rem_euclid(360.0);
    json!({
        "elapsed_ms":elapsed.as_millis() as u64, "timestamp_ms":chrono::Utc::now().timestamp_millis(),
        "step":step, "position":agent.position.to_array(), "seated":agent.seated,
        "seat":(!seat.is_nil()).then_some(seat), "vehicle":vehicle.map(|o| o.full_id),
        "vehicle_position":vehicle.map(|o| o.position.to_array()),
        "vehicle_acceleration":vehicle.map(|o| o.acceleration.to_array()),
        "vehicle_angular_velocity":vehicle.map(|o| o.angular_velocity.to_array()),
        "heading_degrees":heading, "velocity":velocity.to_array(),"speed_mps":velocity.length(),
        "mouselook":app.camera.mouselook()
    })
}

fn readable_vehicle(app: &App, seat: Uuid) -> Option<Uuid> {
    if seat.is_nil() || !app.world.agent.seated || app.world.rlva_sit_id() != seat {
        return None;
    }
    let i = super::super::objects::readable(app, seat).ok()?;
    let root = crate::build::root_of(&app.world, i);
    Some(app.world.objects.get(root)?.full_id)
}

// Never launch a read of script contents. The viewer's existing Debug
// buffer has already filtered out messages from others' objects.
fn errors(app: &App, root: Uuid, start: SystemTime, elapsed: Duration) -> Vec<Value> {
    let w = &app.world;
    let mut rows: Vec<_> = w
        .script_debug
        .lines
        .iter()
        .rev()
        .filter_map(|line| {
            let delta = line.time.duration_since(start).ok()?;
            if delta > elapsed
                || line.time < app.mcp.started
                || !matches!(line.kind, crate::world::ChatKind::Object(aurora_net::ChatType::Debug))
            {
                return None;
            }
            let source = super::super::objects::readable(app, line.source).ok()?;
            if w.objects.get(crate::build::root_of(w, source))?.full_id != root {
                return None;
            }
            Some(json!({"object":line.source, "text":line.text,
            "time_ms":line.time.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64,
            "elapsed_ms":delta.as_millis() as u64}))
        })
        .take(25)
        .collect();
    rows.reverse();
    rows
}

pub struct Trial {
    steps: Vec<Segment>,
    shots: Vec<u32>,
    view: capture::View,
    pub(in crate::app::mcp) burst: Option<capture::Burst>,
    frames: Option<Value>,
    legs: Vec<Leg>,
    seat: Uuid,
    start: Option<Instant>,
    debug: Option<(Uuid, SystemTime)>,
    stopped: Option<(Instant, Option<String>)>,
    samples: Vec<Value>,
    next_sample: Duration,
}

impl Trial {
    pub fn new(steps: Vec<Segment>, shots: Vec<u32>, view: capture::View) -> Self {
        Self {
            steps,
            shots,
            view,
            burst: None,
            frames: None,
            legs: Vec::new(),
            seat: Uuid::nil(),
            start: None,
            debug: None,
            stopped: None,
            samples: Vec::new(),
            next_sample: Duration::ZERO,
        }
    }

    fn begin(&mut self, app: &mut App, session: Uuid) -> Result<(), String> {
        let legs = plan(&self.steps, &self.shots)?;
        check_owner(app, session, Instant::now())?;
        // Check every key before even the first segment runs.
        for leg in &legs {
            available(app, session, &leg.keys)?;
        }
        let start = if self.shots.is_empty() {
            Instant::now()
        } else {
            let (burst, start) = capture::Burst::driving(app, &self.shots, self.view.clone())?;
            self.burst = Some(burst);
            start
        };
        app.mcp.drive = None;
        self.start = Some(start);
        self.seat = app.world.rlva_sit_id();
        self.debug =
            readable_vehicle(app, self.seat).map(|root| (root, SystemTime::now() + start.saturating_duration_since(Instant::now())));
        self.legs = legs;
        Ok(())
    }

    pub(super) fn interrupt(&mut self, reason: &str) {
        if self.stopped.is_none() {
            self.stopped = Some((Instant::now(), Some(reason.to_owned())));
            if let Some(burst) = &mut self.burst {
                burst.interrupt();
            }
        }
    }

    pub(super) fn frame(&mut self, app: &mut App, session: Uuid) {
        let Some(start) = self.start else { return };
        if self.stopped.is_some() {
            return;
        }
        if self.seat != app.world.rlva_sit_id() {
            self.interrupt("seat_changed");
            return;
        }
        let Some(elapsed) = Instant::now().checked_duration_since(start) else {
            if let Err(reason) = available(app, session, &MoveInput::default()) {
                self.interrupt(&reason);
            }
            return;
        };
        let (index, keys) = match input(&mut self.legs, elapsed) {
            Err(reason) => return self.interrupt(reason),
            Ok(None) => return,
            Ok(Some(v)) => v,
        };
        if let Err(reason) = available(app, session, &keys) {
            self.legs[index].frames -= 1;
            if self.legs[index].frames == 0 {
                self.legs[index].first_ms = None;
            }
            self.interrupt(&reason);
            return;
        }
        if elapsed >= self.next_sample || self.legs[index].frames == 1 {
            self.samples.push(sample(app, elapsed, Some(index)));
            self.next_sample = elapsed + Duration::from_millis(100);
        }
        if keys.up {
            app.world.agent.record_jump_input(Instant::now());
        }
        app.input = keys;
    }

    pub fn poll(&mut self, app: &mut App, session: Uuid) -> Result<Step, String> {
        if self.start.is_none() {
            self.begin(app, session)?;
        }
        let start = self.start.ok_or("drive_not_started")?;
        let now = Instant::now();
        let duration = self.legs.last().ok_or("invalid_drive_length")?.end;
        if self.stopped.is_none() {
            if self.seat != app.world.rlva_sit_id() {
                self.interrupt("seat_changed");
            } else if let Err(reason) = available(app, session, &MoveInput::default()) {
                self.interrupt(&reason);
            } else if now >= start + duration {
                if self.legs.iter().any(|leg| leg.frames == 0) {
                    self.interrupt("drive_step_missed");
                } else {
                    self.stopped = Some((now, None));
                }
            }
        }
        // End telemetry belongs to the last driving frame, not to PNG completion.
        if let Some((at, _)) = &self.stopped
            && self.samples.last().is_none_or(|s| !s["step"].is_null())
        {
            self.samples.push(sample(app, at.saturating_duration_since(start), None));
        }
        if let Some(burst) = &mut self.burst
            && self.frames.is_none()
            && let Step::Finish(mut result) = burst.poll(app)?
        {
            let mut frames = result["frames"].take();
            if let Some(rows) = frames.as_array_mut() {
                for (frame, ms) in rows.iter_mut().zip(&self.shots) {
                    frame["requested_ms"] = json!(ms);
                }
            }
            self.frames = Some(frames);
        }
        let Some((stopped, reason)) = &self.stopped else {
            return Ok(Step::Wait);
        };
        if self.burst.is_some() && self.frames.is_none() {
            return Ok(Step::Wait);
        }
        let steps: Vec<_> = self
            .legs
            .iter()
            .zip(&self.steps)
            .map(|(leg, step)| json!({"keys":step.keys,"duration_ms":step.duration_ms,"input_frames":leg.frames,"first_ms":leg.first_ms}))
            .collect();
        let mut result = json!({
            "ok":reason.is_none(),"completed":reason.is_none(),"stop_reason":reason.as_deref().unwrap_or("completed"),
            "elapsed_ms":stopped.saturating_duration_since(start).as_millis() as u64, "steps":steps,
            "start":self.samples.first(), "end":self.samples.last(), "heading_reference":"east_ccw",
        });
        if let Some(error) = reason {
            result["error"] = json!(error);
        }
        let debug = self.debug.filter(|(root, _)| readable_vehicle(app, self.seat) == Some(*root));
        result["script_errors_available"] = json!(debug.is_some());
        result["script_errors_untrusted"] = json!(true);
        result["script_errors"] = Value::Array(debug.map_or_else(Vec::new, |(root, wall)| {
            errors(app, root, wall, stopped.saturating_duration_since(start))
        }));
        result["samples"] = Value::Array(std::mem::take(&mut self.samples));
        result["frames"] = self.frames.take().unwrap_or_else(|| json!([]));
        result["pictures_complete"] = json!(result["frames"].as_array().is_some_and(|v| v.iter().all(|f| f["ok"] == true)));
        Ok(Step::Finish(result))
    }

    pub fn record(&mut self, panel: &mut super::super::Panel, answer: &Value) {
        if let Some(burst) = &mut self.burst {
            burst.record(panel, answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(key: &str, duration_ms: u32) -> Segment {
        Segment {
            keys: vec![key.into()],
            duration_ms,
        }
    }

    #[test]
    fn invalid_late_steps_and_capture_times_fail_before_driving() {
        assert!(plan(&[], &[]).is_err());
        assert!(plan(&[segment("forward", 200), segment("Enter", 10)], &[]).is_err());
        assert!(plan(&(0..7).map(|_| segment("up", 5000)).collect::<Vec<_>>(), &[]).is_err());
        let steps = [segment("forward", 300)];
        for shots in [&[0, 30], &[90, 10], &[100, 100], &[0, 301]] {
            assert!(plan(&steps, shots).is_err());
        }
        assert!(plan(&steps, &[0, 50, 300]).is_ok());
    }

    #[test]
    fn no_late_input_after_deadlines_or_a_missed_step() {
        let steps = [
            segment("left", 200),
            Segment {
                keys: vec![],
                duration_ms: 200,
            },
        ];
        let mut legs = plan(&steps, &[]).unwrap();
        assert!(input(&mut legs, Duration::from_millis(205)).is_err());
        let (_, left) = input(&mut legs, Duration::from_millis(90)).unwrap().unwrap();
        assert!(left.turn_left);
        assert_eq!(left.turn_held, 0.09);
        let (i, coast) = input(&mut legs, Duration::from_millis(200)).unwrap().unwrap();
        assert_eq!(i, 1);
        assert!(!coast.turn_left && !coast.forward);
        assert!(input(&mut legs, Duration::from_millis(400)).unwrap().is_none());
        assert_eq!(legs[1].frames, 1);
    }

    #[test]
    fn first_interruption_wins_and_is_permanent() {
        let mut trial = Trial::new(Vec::new(), Vec::new(), capture::View::default());
        trial.interrupt("user_moving");
        trial.interrupt("released");
        assert_eq!(trial.stopped.unwrap().1.as_deref(), Some("user_moving"));
    }
}
