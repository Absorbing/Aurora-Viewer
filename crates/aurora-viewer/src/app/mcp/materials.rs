//! Compare with a full simulator update after the write. An optimistic
//! texture entry, or an accepted HTTP request by itself, is not confirmation.
use super::{App, Step, Surface, Work, objects};
use aurora_assets::material::PbrOverride;
use aurora_net::{NetCommand, build::BuildCmd, objects::ObjectUpdate};
use aurora_prim::te::TextureFace;
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Readback {
    object: Uuid,
    caps: Vec<u64>,
    failed: bool,
    started: Option<Instant>,
    requested: Option<Instant>,
    pub observed: Option<Vec<(TextureFace, Uuid)>>,
    pub overrides: Option<Vec<(u8, PbrOverride)>>,
}

impl App {
    // ModifyMaterialParams writes the optimistic override to the world
    // immediately. Listen separately to the region's complete side list.
    pub(in crate::app) fn mcp_observe_gltf(&mut self, sent: Instant, handle: u64, local_id: u32, sides: &[(u8, aurora_llsd::Llsd)]) {
        if let Some(Work::Object(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            let read = &mut edit.check.read;
            if read.started.is_some_and(|since| sent >= since)
                && self
                    .world
                    .objects
                    .index_of_uuid(&read.object)
                    .and_then(|i| self.world.objects.get(i))
                    .is_some_and(|o| o.key.region == handle && o.key.local_id == local_id)
            {
                read.overrides = Some(sides.iter().map(|(face, data)| (*face, PbrOverride::from_llsd(data))).collect());
            }
        }
    }
}
pub(super) fn material(list: &[(u8, Uuid)], face: u8) -> Uuid {
    list.iter()
        .find(|(f, _)| *f == face)
        .or_else(|| list.iter().find(|(f, _)| *f == u8::MAX))
        .map_or(Uuid::nil(), |(_, id)| *id)
}
impl Readback {
    pub fn await_override(&self) -> Result<bool, String> {
        if self.overrides.is_some() {
            return Ok(true);
        }
        if self.started.is_some_and(|since| since.elapsed() > Duration::from_secs(14)) {
            return Err("override_readback_unavailable".into());
        }
        Ok(false)
    }
    pub fn begin(&mut self, object: Uuid, commands: &[NetCommand]) {
        // A replacement reuses this observer after the relink. Forget the
        // staging echo and any old request window before inspecting it again.
        *self = Self::default();
        self.object = object;
        self.started = Some(Instant::now());
        self.caps = commands
            .iter()
            .filter_map(|cmd| match cmd {
                NetCommand::Build(BuildCmd::Cap { tag, .. }) => Some(*tag),
                _ => None,
            })
            .collect();
    }
    pub fn reply(&mut self, tag: u64, success: bool) {
        if let Some(i) = self.caps.iter().position(|t| *t == tag) {
            self.caps.swap_remove(i);
            self.failed |= !success;
        }
    }
    pub fn observe(&mut self, sent: Instant, updates: &[ObjectUpdate]) {
        if self.requested.is_some_and(|when| sent >= when)
            && let Some(o) = updates.iter().find(|o| o.full_id == self.object)
            && let Some(te) = &o.texture_entry
        {
            self.observed = Some(
                te.faces
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (*t, material(&o.extra.render_materials, i as u8)))
                    .collect(),
            );
        }
    }
    pub fn ready(&mut self, app: &mut App) -> Result<bool, String> {
        let since = self.started.ok_or("readback_not_started")?;
        if self.failed {
            return Err("material_update_rejected".into());
        }
        let idx = objects::readable(app, self.object)?;
        let obj = app.world.objects.get(idx).ok_or("unknown_object")?;
        if app.demo {
            let te = obj.te.as_ref().ok_or("missing_texture_entry")?;
            self.observed = Some(
                te.faces
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (*t, material(&obj.extra.render_materials, i as u8)))
                    .collect(),
            );
            return Ok(true);
        }
        if self.observed.is_some() {
            return Ok(true);
        }
        if since.elapsed() > Duration::from_secs(14) {
            return Err("material_readback_unavailable".into());
        }
        if self.caps.is_empty()
            && since.elapsed() >= Duration::from_millis(650)
            && self.requested.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
        {
            self.requested = Some(Instant::now());
            app.send(NetCommand::RequestObjects {
                handle: obj.key.region,
                local_ids: vec![obj.key.local_id],
            });
        }
        Ok(false)
    }
}

#[derive(Default)]
pub(super) struct Check {
    pub read: Readback,
    pub expected: Option<(Uuid, Uuid, bool)>,
}
impl Check {
    pub fn poll(&mut self, app: &mut App, id: Uuid, face: u8, kind: Surface) -> Result<Step, String> {
        let (item, asset, submitted) = self.expected.ok_or("unknown_item")?;
        if !self.read.ready(app)? {
            return Ok(Step::Wait);
        }
        let (tf, pbr) = self
            .read
            .observed
            .as_ref()
            .and_then(|v| v.get(face as usize))
            .ok_or("face_not_returned")?;
        let ok = match kind {
            Surface::Texture => tf.texture == asset,
            Surface::Material => *pbr == asset,
        };
        let mut answer = json!({"ok":ok,"object":id,"face":face,"item":item,"submitted":submitted,"verified":ok,
            "verification":if app.demo{"demo"}else{"simulator_update"}});
        if !ok {
            answer["error"] = json!("material_mismatch");
        }
        Ok(Step::Finish(answer))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_material_precedes_all_sides_and_missing_means_none() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let list = [(255, a), (1, b)];
        assert_eq!(material(&list, 1), b);
        assert_eq!(material(&list, 7), a);
        assert!(material(&[], 1).is_nil());
    }

    #[test]
    fn second_read_requires_a_new_full_update() {
        let id = Uuid::new_v4();
        let mut read = Readback {
            observed: Some(Vec::new()),
            overrides: Some(Vec::new()),
            requested: Some(Instant::now()),
            failed: true,
            ..Default::default()
        };
        read.begin(id, &[]);
        assert!(read.observed.is_none() && read.requested.is_none() && !read.failed);
        assert!(read.overrides.is_none());
        assert_eq!(read.await_override(), Ok(false));
        read.started = Some(Instant::now() - Duration::from_secs(15));
        assert!(read.await_override().is_err());
        read.overrides = Some(Vec::new());
        assert_eq!(read.await_override(), Ok(true));
    }
}
