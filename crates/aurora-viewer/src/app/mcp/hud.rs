//! HUD photos use the main render between attachments and private UI. A
//! touch is picked against the wearer's visible meshes, never OS input.
use super::{App, Step, Work, objects};
use crate::interaction;
use aurora_net::NetCommand;
use base64::Engine;
use image::ImageEncoder;
use serde_json::{Value, json};
use std::sync::mpsc;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Photo {
    encoded: Option<mpsc::Receiver<Value>>,
}
impl Photo {
    pub fn poll(&self, app: &App) -> Result<Step, String> {
        if !app.mcp.hud_access {
            return Err("enable_hud_access_in_mcp_session".into());
        }
        if !app.huds_shown() || app.scene_paused() {
            return Err("hud_view_unavailable".into());
        }
        if let Some(rx) = &self.encoded {
            return match rx.try_recv() {
                Ok(result) => Ok(Step::Finish(result)),
                Err(mpsc::TryRecvError::Empty) => Ok(Step::Wait),
                Err(_) => Err("hud_encode_failed".into()),
            };
        }
        Ok(Step::Wait)
    }
}
impl App {
    pub(in crate::app) fn mcp_wants_hud(&self) -> bool {
        matches!(self.mcp.job.as_ref().map(|j| &j.work), Some(Work::Hud(Photo { encoded: None })))
            && self.mcp.hud_access
            && self.mcp_ready()
            && self.huds_shown()
            && !self.mcp.pause
    }
    pub(in crate::app) fn mcp_hud_frame(&mut self, (w, h, pixels): (u32, u32, Vec<u8>)) {
        if !self.mcp_wants_hud() {
            return;
        }
        let front = self.seen_in_front();
        let Some(Work::Hud(photo)) = self.mcp.job.as_mut().map(|j| &mut j.work) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        photo.encoded = Some(rx);
        let health = json!({"fps":self.perf.fps,"particles_drawn":if self.settings.world_overlays.hide_particles{0}else{self.scene.particles.live},
            "particle_limit":self.settings.max_particles,"lod_factor":self.settings.lod_factor,
            "in_front":front,"focused":self.focused,"occluded":self.occluded,"background_fps_target":self.mcp.fps_target});
        let now = chrono::Utc::now().timestamp_millis();
        self.scene.jobs.execute(move || {
            let Some(mut rgba) = image::RgbaImage::from_raw(w, h, pixels) else {
                return;
            };
            if w.max(h) > 1920 {
                let side = w.max(h);
                rgba = image::imageops::thumbnail(&rgba, (w * 1920 / side).max(1), (h * 1920 / side).max(1));
            }
            let (width, height) = rgba.dimensions();
            let mut png = Vec::new();
            if image::codecs::png::PngEncoder::new(&mut png)
                .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
                .is_ok()
            {
                let png = base64::engine::general_purpose::STANDARD.encode(png);
                let _ = tx.send(json!({"ok":true,"png":png,"width":width,"height":height,"timestamp_ms":now,
                    "health":health,"hud":true,"coordinates":"normalized_top_left"}));
            }
        });
    }
}

pub(super) fn click(app: &mut App, x: f32, y: f32, expected: Option<Uuid>, dry: bool) -> Result<Step, String> {
    if !app.mcp.hud_access {
        return Err("enable_hud_access_in_mcp_session".into());
    }
    if !app.huds_shown()
        || app.world.rlva_drops_picks()
        || app.interactions.held.is_some()
        || !(0.0..1.0).contains(&x)
        || !(0.0..1.0).contains(&y)
    {
        return Err("hud_unavailable_or_invalid_point".into());
    }
    let size = app.gfx.as_ref().ok_or("no_window")?.window.inner_size();
    let pixel = (size.width as f32 * x, size.height as f32 * y);
    let w = &app.world;
    let (idx, point, ray) = app.scene.hud_click_pick(w, pixel).ok_or("no_hud_at_point")?;
    let part = w.objects.get(idx).ok_or("missing_hud")?;
    let target = interaction::target(w, idx, &app.interactions.props).ok_or("no_hud_action")?;
    if !interaction::hud_takes_press(&target)
        || !matches!(target.action, interaction::Action::Touch | interaction::Action::Grab)
        || w.rlva_locked_attachment(idx)
        || !w.rlva_can_touch(part.key.region, part.key.local_id)
        || !w.rlva_can_interact_at(idx, Some(point))
    {
        return Err("hud_touch_denied".into());
    }
    let id = part.full_id;
    if expected.is_some_and(|e| e != id) {
        return Err("hud_target_changed".into());
    }
    let surface = app.scene.left_touch_surface(w, idx, ray).ok_or("hud_surface_not_ready")?;
    let result = json!({"ok":true,"object":id,"root":target.root,"face":surface.face,
        "uv":surface.uv.to_array(),"st":surface.st.to_array(),"submitted":!dry});
    if !dry {
        if objects::locked(app, idx) {
            return Err("user_editing_linkset".into());
        }
        let root = w.objects.index_of_uuid(&target.root).ok_or("missing_hud")?;
        let now = std::time::Instant::now();
        let (pos, rot, _) = crate::scene::Scene::object_transform(w, root, now, 0).ok_or("hud_not_ready")?;
        let (clicked, _, _) = crate::scene::Scene::object_transform(w, idx, now, 0).ok_or("hud_not_ready")?;
        let offset = rot.inverse() * (pos - clicked) / w.hud_scale(idx);
        let handle = part.key.region;
        let local_id = part.key.local_id;
        let grab = NetCommand::ObjectGrab {
            handle,
            local_id,
            offset,
            surface,
        };
        let release = NetCommand::ObjectRelease { handle, local_id, surface };
        if !w.rlva_allows_command(&grab, Uuid::nil()) || !w.rlva_allows_command(&release, Uuid::nil()) {
            return Err("hud_touch_denied".into());
        }
        app.send(grab);
        app.send(release);
    }
    Ok(Step::Finish(result))
}
