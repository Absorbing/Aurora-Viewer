//! Bounded subscriptions polled by the existing viewer job loop.
//! Chat and dialogs use exactly the same visibility checks as their read tools.
use super::{Action, App, Step, interact, objects};
use crate::build;
use aurora_net::{
    NetCommand,
    build::{BuildCmd, TaskItem},
};
use glam::{Quat, Vec3};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Event {
    Output,
    Errors,
    Menu,
    Inventory,
    Object,
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn matches_text(filter: Option<&str>, text: &str) -> bool {
    filter.is_none_or(|needle| text.contains(needle))
}

type Items = BTreeMap<Uuid, TaskItem>;

// Compare full items internally to observe an in-place save as well as
// additions, renames or removals. Never expose asset IDs in a diff.
fn item_changes(before: &Items, after: &Items) -> Option<Value> {
    if before == after {
        return None;
    }
    let row = |item: &TaskItem| json!({"item":item.item_id,"name":item.name,"type":item.asset_type});
    let added: Vec<_> = after
        .values()
        .filter(|i| !before.contains_key(&i.item_id))
        .take(50)
        .map(row)
        .collect();
    let removed: Vec<_> = before
        .values()
        .filter(|i| !after.contains_key(&i.item_id))
        .take(50)
        .map(row)
        .collect();
    let changed: Vec<_> = after
        .values()
        .filter(|i| before.get(&i.item_id).is_some_and(|old| old != *i))
        .take(50)
        .map(row)
        .collect();
    Some(json!({"total":after.len(),"added":added,"removed":removed,"changed":changed}))
}

#[derive(Clone)]
struct Part {
    position: Vec3,
    rotation: Quat,
    scale: Vec3,
    flags: u32,
    text: String,
}

impl Part {
    fn changed(&self, next: &Self) -> bool {
        self.position.distance_squared(next.position) >= 0.005_f32.powi(2)
            || self.rotation.dot(next.rotation).abs() < 0.999999
            || self.scale.distance_squared(next.scale) >= 0.001_f32.powi(2)
            || self.flags != next.flags
            || self.text != next.text
    }
}

type Parts = BTreeMap<Uuid, Part>;

pub(super) struct Wait {
    object: Uuid,
    event: Event,
    timeout: Duration,
    start: Instant,
    cursor: Option<u64>,
    text: Option<String>,
    next: Instant,
    items: Option<Items>,
    requested: Option<u64>,
    parts: Option<(Uuid, Parts)>,
}

impl Wait {
    pub(super) fn new(object: Uuid, event: Event, after_ms: Option<u64>, timeout_ms: Option<u32>, text: Option<String>) -> Self {
        let start = Instant::now();
        Self {
            object,
            event,
            start,
            next: start,
            text,
            timeout: Duration::from_millis(u64::from(timeout_ms.unwrap_or(10_000))),
            cursor: after_ms.or_else(|| matches!(event, Event::Output | Event::Errors | Event::Menu).then(|| millis(SystemTime::now()))),
            items: None,
            requested: None,
            parts: None,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.timeout.is_zero()
            || self.timeout > Duration::from_secs(60)
            || self.text.as_ref().is_some_and(|s| s.len() > 512 || s.contains('\0'))
            || (matches!(self.event, Event::Inventory | Event::Object) && (self.cursor.is_some() || self.text.is_some()))
        {
            return Err("invalid_wait_options".into());
        }
        Ok(())
    }

    fn finish(&self, matched: bool, mut response: Value) -> Step {
        response["ok"] = json!(true);
        response["event"] = json!(self.event);
        response["object"] = json!(self.object);
        response["matched"] = json!(matched);
        response["timed_out"] = json!(!matched);
        response["elapsed_ms"] = json!(self.start.elapsed().as_millis() as u64);
        response["untrusted"] = json!(true);
        if let Some(cursor) = self.cursor {
            response["next_after_ms"] = json!(cursor);
        }
        Step::Finish(response)
    }

    pub(super) fn poll(&mut self, app: &mut App, session: Uuid) -> Result<Step, String> {
        self.validate()?;
        let idx = objects::readable(app, self.object)?;
        let now = Instant::now();
        let expired = self.start.elapsed() >= self.timeout;
        if !expired && now < self.next {
            return Ok(Step::Wait);
        }
        // Bound the cost of a long wait on high refresh rate displays.
        self.next = now + Duration::from_millis(50);
        let result = match self.event {
            Event::Output => self.output(app, session)?,
            Event::Menu => self.menu(app, session)?,
            Event::Errors => self.errors(app, idx),
            Event::Inventory => self.inventory(app, idx, expired)?,
            Event::Object => self.object_change(app, idx)?,
        };
        Ok(match result {
            Step::Wait if expired => self.finish(false, json!({})),
            other => other,
        })
    }

    fn output(&mut self, app: &App, session: Uuid) -> Result<Step, String> {
        let Step::Finish(mut response) = app.mcp.journal.output(app, session, self.object, self.cursor)? else {
            return Ok(Step::Wait);
        };
        self.cursor = response["next_after_ms"].as_u64().or(self.cursor);
        let lines = response["lines"].as_array_mut().ok_or("script_output_unavailable")?;
        lines.retain(|line| matches_text(self.text.as_deref(), line["text"].as_str().unwrap_or_default()));
        Ok(if lines.is_empty() {
            Step::Wait
        } else {
            self.finish(true, response)
        })
    }

    fn errors(&mut self, app: &App, idx: usize) -> Step {
        let w = &app.world;
        let root = build::root_of(w, idx);
        let mut errors = Vec::new();
        let after = self.cursor.unwrap_or_default();
        for line in &w.script_debug.lines {
            let time = millis(line.time);
            if line.time < app.mcp.started
                || time <= after
                || !matches!(line.kind, crate::world::ChatKind::Object(aurora_net::ChatType::Debug))
                || !w.objects.index_of_uuid(&line.source).is_some_and(|i| build::root_of(w, i) == root)
            {
                continue;
            }
            // Do not split ties at a page boundary.
            if errors.len() >= 25 && self.cursor != Some(time) {
                break;
            }
            self.cursor = Some(time);
            if matches_text(self.text.as_deref(), &line.text) {
                errors.push(json!({"time_ms":time,"object":line.source,"text":line.text}));
            }
        }
        if errors.is_empty() {
            Step::Wait
        } else {
            self.finish(true, json!({"errors":errors}))
        }
    }

    fn menu(&mut self, app: &mut App, session: Uuid) -> Result<Step, String> {
        let query = Action::Dialogs {
            object: self.object,
            history: None,
        };
        let Step::Finish(mut result) = interact::poll(app, &query, &mut None, session)? else {
            return Ok(Step::Wait);
        };
        let Some(id) = result["dialogs"][0]["dialog"].as_u64() else {
            return Ok(Step::Wait);
        };
        let Some(n) = app.world.notifications.list.iter().find(|n| n.id == id) else {
            return Ok(Step::Wait);
        };
        let time = millis(n.time);
        if self.cursor.is_some_and(|c| time <= c) {
            return Ok(Step::Wait);
        }
        self.cursor = Some(time);
        let dialog = &mut result["dialogs"][0];
        if !matches_text(self.text.as_deref(), &n.body)
            && !dialog["buttons"].as_array().is_some_and(|buttons| {
                buttons
                    .iter()
                    .any(|b| matches_text(self.text.as_deref(), b.as_str().unwrap_or_default()))
            })
        {
            return Ok(Step::Wait);
        }
        dialog["time_ms"] = json!(time);
        Ok(self.finish(true, result))
    }

    fn inventory(&mut self, app: &App, idx: usize, expired: bool) -> Result<Step, String> {
        if app.world.rlva.has("showinv") {
            return Err("inventory_query_refused".into());
        }
        let listing = app.build.contents.objects.get(&self.object);
        if let Some(previous) = self.requested {
            let Some(list) = listing.filter(|l| !l.loading && l.generation != previous) else {
                return Ok(Step::Wait);
            };
            self.requested = None;
            let items: Items = list.items.iter().filter(|i| !i.is_folder).map(|i| (i.item_id, i.clone())).collect();
            if let Some(before) = self.items.as_ref() {
                if let Some(change) = item_changes(before, &items) {
                    return Ok(self.finish(true, change));
                }
            } else {
                self.items = Some(items);
            }
            self.next = Instant::now() + Duration::from_secs(1);
            return Ok(Step::Wait);
        }
        if expired {
            return Ok(Step::Wait);
        }
        let key = app.world.objects.get(idx).ok_or("unknown_object")?.key;
        self.requested = Some(listing.map_or(0, |l| l.generation));
        Ok(Step::send(NetCommand::Build(BuildCmd::RequestTaskInventory {
            handle: key.region,
            local_id: key.local_id,
            object_id: self.object,
        })))
    }

    fn object_change(&mut self, app: &App, idx: usize) -> Result<Step, String> {
        let w = &app.world;
        let root = build::root_of(w, idx);
        let id = w.objects.get(root).ok_or("unknown_object")?.full_id;
        // Use received local transforms. Camera motion and interpolation in
        // the renderer must not trigger a change.
        let parts: Parts = build::family(w, root)
            .into_iter()
            .filter_map(|i| w.objects.get(i))
            .filter(|o| !o.is_avatar())
            .map(|o| {
                (
                    o.full_id,
                    Part {
                        position: o.position,
                        rotation: o.rotation,
                        scale: o.scale,
                        flags: o.update_flags,
                        text: o.text.clone(),
                    },
                )
            })
            .collect();
        let Some((old_root, before)) = &self.parts else {
            self.parts = Some((id, parts));
            return Ok(Step::Wait);
        };
        let changed: Vec<_> = parts
            .iter()
            .filter_map(|(key, part)| before.get(key).is_none_or(|old| old.changed(part)).then_some(key))
            .collect();
        let removed: Vec<_> = before.keys().filter(|key| !parts.contains_key(*key)).collect();
        if changed.is_empty() && removed.is_empty() && *old_root == id {
            return Ok(Step::Wait);
        }
        Ok(self.finish(true, json!({"root":id,"changed":changed,"removed":removed,"links":parts.len()})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_event_options_are_checked() {
        for (kind, valid) in [
            (Event::Menu, true),
            (Event::Errors, true),
            (Event::Output, true),
            (Event::Object, false),
            (Event::Inventory, false),
        ] {
            let wait = Wait::new(Uuid::new_v4(), kind, Some(1000), Some(60000), Some("Ready".into()));
            assert_eq!(wait.validate().is_ok(), valid);
            for timeout in [0, 60001] {
                assert!(Wait::new(Uuid::nil(), kind, None, Some(timeout), None).validate().is_err());
            }
        }
        assert!(matches_text(Some("Ready"), "Engine Ready"));
        assert!(!matches_text(Some("Ready"), "not ready"));
    }

    #[test]
    fn changes_do_not_expose_hidden_assets_or_trigger_on_plain_refreshes() {
        let id = Uuid::new_v4();
        let before = Items::from([(
            id,
            TaskItem {
                item_id: id,
                name: "Drive".into(),
                ..Default::default()
            },
        )]);
        let mut after = before.clone();
        assert!(item_changes(&before, &after).is_none());
        let secret = Uuid::new_v4();
        after.get_mut(&id).unwrap().asset_id = secret;
        let diff = item_changes(&before, &after).unwrap();
        assert_eq!(diff["changed"][0]["item"], json!(id));
        assert!(!diff.to_string().contains(&secret.to_string()));
        assert_eq!(item_changes(&before, &Items::new()).unwrap()["removed"][0]["name"], "Drive");
        assert_eq!(item_changes(&Items::new(), &after).unwrap()["added"][0]["name"], "Drive");
    }

    #[test]
    fn object_wait_ignores_jitter_and_equivalent_quaternions() {
        let part = Part {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            flags: 0,
            text: String::new(),
        };
        let mut next = part.clone();
        next.position.x = 0.002;
        next.rotation = -next.rotation;
        assert!(!part.changed(&next));
        next.position.x = 0.006;
        assert!(part.changed(&next));
    }
}
