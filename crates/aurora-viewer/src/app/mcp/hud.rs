//! HUD photos use the main render between attachments and private UI. A
//! touch is picked against the wearer's visible meshes, never OS input.
use super::{App, Step, Work, objects};
use crate::interaction;
use aurora_net::{NetCommand, TouchSurface};
use aurora_render::HudView;
use base64::Engine;
use glam::{Mat3, Quat, Vec3};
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

fn hud_size(app: &App) -> Result<[f32; 2], String> {
    if !app.mcp.hud_access {
        return Err("enable_hud_access_in_mcp_session".into());
    }
    if !app.huds_shown() || app.scene_paused() || app.world.rlva_drops_picks() {
        return Err("hud_view_unavailable".into());
    }
    let size = app.gfx.as_ref().ok_or("no_window")?.window.inner_size();
    let extent = [size.width as f32, size.height as f32];
    if size.width == 0 || size.height == 0 || app.scene.lists.hud_view.is_some_and(|v| [v.width, v.height] != extent) {
        return Err("hud_view_not_ready".into());
    }
    Ok(extent)
}

/// Discovery and clicks use the same hit test, including transparent
/// buttons, overlapping attachments, the target guard and touch policy.
fn pick(
    app: &App,
    [width, height]: [f32; 2],
    [x, y]: [f32; 2],
    expected: Option<Uuid>,
) -> Result<(usize, Uuid, TouchSurface), &'static str> {
    if app.interactions.held.is_some() || !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
        return Err("hud_unavailable_or_invalid_point");
    }
    let pixel = (width * x, height * y);
    let w = &app.world;
    let (idx, point, ray) = app.scene.hud_click_pick(w, pixel).ok_or("no_hud_at_point")?;
    let part = w.objects.get(idx).ok_or("missing_hud")?;
    if expected.is_some_and(|e| e != part.full_id) {
        return Err("hud_target_changed");
    }
    let target = interaction::target(w, idx, &app.interactions.props).ok_or("no_hud_action")?;
    if !interaction::hud_takes_press(&target)
        || !matches!(target.action, interaction::Action::Touch | interaction::Action::Grab)
        || w.rlva_locked_attachment(idx)
        || !w.rlva_can_touch(part.key.region, part.key.local_id)
        || !w.rlva_can_interact_at(idx, Some(point))
    {
        return Err("hud_touch_denied");
    }
    let surface = app.scene.left_touch_surface(w, idx, ray).ok_or("hud_surface_not_ready")?;
    Ok((idx, target.root, surface))
}

pub(super) fn click(app: &mut App, x: f32, y: f32, expected: Option<Uuid>, dry: bool) -> Result<Step, String> {
    let (idx, root_id, surface) = pick(app, hud_size(app)?, [x, y], expected)?;
    let w = &app.world;
    let part = w.objects.get(idx).ok_or("missing_hud")?;
    let result = json!({"ok":true,"object":part.full_id,"root":root_id,"face":surface.face,
        "uv":surface.uv.to_array(),"st":surface.st.to_array(),"submitted":!dry});
    if !dry {
        if objects::locked(app, idx) {
            return Err("user_editing_linkset".into());
        }
        let root = w.objects.index_of_uuid(&root_id).ok_or("missing_hud")?;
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

/// Project a single link's oriented box. The renderer's HUD projection is
/// orthographic. Its Y and Z axes map to screen left and up respectively.
fn screen_rect(view: HudView, center: Vec3, size: Vec3, rotation: Quat) -> Option<[f32; 4]> {
    let axes = Mat3::from_quat(rotation);
    let half = (axes.x_axis.abs() * size.x + axes.y_axis.abs() * size.y + axes.z_axis.abs() * size.z) * 0.5;
    let [left, top] = view.pixel(center + half);
    let [right, bottom] = view.pixel(center - half);
    if ![left, top, right, bottom].iter().all(|p| p.is_finite()) {
        return None;
    }
    let l = (left / view.width).max(0.0);
    let t = (top / view.height).max(0.0);
    let r = (right / view.width).min(1.0);
    let b = (bottom / view.height).min(1.0);
    (l < r && t < b).then_some([l, t, r, b])
}

fn probes([l, t, r, b]: [f32; 4]) -> [[f32; 2]; 5] {
    let x = (l + r) * 0.5;
    let y = (t + b) * 0.5;
    let dx = (r - l) * 0.25;
    let dy = (b - t) * 0.25;
    [[x, y], [x - dx, y - dy], [x + dx, y - dy], [x - dx, y + dy], [x + dx, y + dy]]
}

pub(super) fn elements(app: &App, offset: Option<usize>) -> Result<Step, String> {
    const PAGE: usize = 20;
    let extent = hud_size(app)?;
    let w = &app.world;
    let offset = offset.unwrap_or(0);
    let mut results = Vec::new();
    let mut next = None;
    if let Some(view) = app.scene.lists.hud_view {
        let own = w.objects.index_of_uuid(&w.agent_id).ok_or("hud_avatar_not_ready")?;
        let avatar = w.objects.get(own).ok_or("hud_avatar_not_ready")?;
        let now = std::time::Instant::now();
        // Visit only this avatar's HUD linksets. Do the more expensive
        // picking on a bounded page, never across the whole scene.
        let parts = w
            .objects
            .children_of(&avatar.key)
            .iter()
            .copied()
            .filter(|&i| w.hud_root(i) == Some(i))
            .flat_map(|root| crate::build::family(w, root))
            .filter_map(|i| {
                let gpu = app.scene.gpu.get(i)?;
                if !gpu.hud
                    || gpu.owner_avatar != Some(own)
                    || gpu.geom.is_none()
                    || gpu.hidden
                    || gpu.unseen
                    || gpu.rlva_hidden
                    || w.concealed(i)
                    || w.hud_put_away(i)
                    || w.rlva_locked_attachment(i)
                {
                    return None;
                }
                let part = w.objects.get(i)?;
                if part.full_id.is_nil() || !w.rlva_can_touch(part.key.region, part.key.local_id) {
                    return None;
                }
                let root = w.objects.get(w.hud_root(i)?)?;
                let button = interaction::target(w, i, &app.interactions.props).is_some_and(|t| {
                    interaction::hud_takes_press(&t) && matches!(t.action, interaction::Action::Touch | interaction::Action::Grab)
                });
                if !button && gpu.faces.iter().all(|f| f.pass == crate::scene::Pass::Hidden) {
                    return None;
                }
                let (center, size) = app.scene.click_bounds(w, i)?;
                let (_, rot, _) = crate::scene::Scene::object_transform(w, i, now, 0)?;
                let rect = screen_rect(view, center, size, rot)?;
                Some((i, part.full_id, root, gpu.built_faces, rect, button))
            });
        for (i, id, root, faces, rect, button) in parts.skip(offset).take(PAGE + 1) {
            if results.len() == PAGE {
                next = Some(offset + PAGE);
                break;
            }
            let samples = probes(rect);
            let editing = objects::locked(app, i);
            let hit = if button && !editing {
                samples.into_iter().find_map(|xy| {
                    let (_, _, surface) = pick(app, extent, xy, Some(id)).ok()?;
                    Some((xy, surface.face))
                })
            } else {
                None
            };
            let root_name = objects::name(app, root.full_id).or_else(|| {
                if w.rlva.has("showinv") {
                    return None;
                }
                w.inventory.items.get(&root.attachment_item_id()?).map(|item| item.name.as_str())
            });
            results.push(json!({
                "object":id,"root":root.full_id,"name":objects::name(app,id),"root_name":root_name,
                "faces":faces,"rect":rect,"centre":samples[0],"user_editing":editing,
                "click":hit.map(|h| h.0),"face":hit.map(|h| h.1)
            }));
        }
    }
    Ok(Step::Finish(json!({
        "ok":true,"coordinates":"normalized_top_left","elements":results,
        "next_offset":next,"names_untrusted":true
    })))
}

/// Keep the original UUID and face locked throughout a held HUD gesture.
/// Release on errors, revocation and manual takeover as well as normal completion.
pub(super) struct Gesture {
    object: Uuid,
    face: u32,
    points: Vec<[f32; 2]>,
    duration_ms: u32,
    dry_run: bool,
    held: Option<Held>,
}

struct Held {
    start: std::time::Instant,
    last: std::time::Instant,
    offset: Vec3,
    position: Vec3,
    release: NetCommand,
    root: Uuid,
    extent: [f32; 2],
}

fn interpolate(points: &[[f32; 2]], fraction: f32) -> [f32; 2] {
    let t = fraction.clamp(0., 1.) * (points.len() - 1) as f32;
    let i = t as usize;
    let a = glam::Vec2::from_array(points[i]);
    let b = glam::Vec2::from_array(points[(i + 1).min(points.len() - 1)]);
    a.lerp(b, t.fract()).to_array()
}

impl Gesture {
    pub fn new(object: Uuid, face: u32, points: Vec<[f32; 2]>, duration_ms: u32, dry_run: bool) -> Self {
        Self {
            object,
            face,
            points,
            duration_ms,
            dry_run,
            held: None,
        }
    }
    pub fn release(&mut self, app: &mut App) {
        if let Some(h) = self.held.take()
            && let NetCommand::ObjectRelease { handle, local_id, .. } = &h.release
            && let Some(part) = app.world.objects.index_of_uuid(&self.object).and_then(|i| app.world.objects.get(i))
            && part.key.region == *handle
            && part.key.local_id == *local_id
        {
            app.send(h.release);
        }
    }
    pub fn poll(&mut self, app: &mut App) -> Result<Step, String> {
        if !(100..=5000).contains(&self.duration_ms) || !(1..=32).contains(&self.points.len()) {
            return Err("invalid_hud_gesture".into());
        }
        let extent = hud_size(app)?;
        let hit = |point| -> Result<_, String> {
            let (i, root, surface) = pick(app, extent, point, Some(self.object))?;
            if surface.face as i64 != i64::from(self.face) {
                return Err("hud_face_changed".into());
            }
            if objects::locked(app, i) {
                return Err("user_editing_linkset".into());
            }
            Ok((i, root, surface))
        };
        let now = std::time::Instant::now();
        let w = &app.world;
        if let Some(h) = &mut self.held {
            let elapsed = h.start.elapsed().as_millis() as u32;
            let finished = elapsed >= self.duration_ms;
            let dt = h.last.elapsed().as_millis() as u32;
            if !finished && dt < 100 && app.interactions.held.is_none() {
                return Ok(Step::Wait);
            }
            let (i, root, surface) = hit(interpolate(&self.points, elapsed as f32 / self.duration_ms as f32))?;
            if root != h.root || extent != h.extent {
                return Err("hud_target_changed".into());
            }
            let part = w.objects.get(i).ok_or("missing_hud")?;
            let handle = part.key.region;
            let local_id = part.key.local_id;
            let cmd = NetCommand::ObjectGrabUpdate {
                handle,
                object: self.object,
                offset: h.offset,
                position: h.position,
                elapsed_ms: dt,
                surface,
            };
            if !w.rlva_allows_command(&cmd, Uuid::nil()) {
                return Err("hud_gesture_denied".into());
            }
            h.release = NetCommand::ObjectRelease { handle, local_id, surface };
            h.last = now;
            app.send(cmd);
            if finished {
                self.release(app);
                return Ok(Step::Finish(
                    json!({"ok":true,"object":self.object,"elapsed_ms":elapsed,"submitted":true}),
                ));
            }
        } else {
            for point in &self.points {
                hit(*point)?;
            }
            let (i, root, surface) = hit(self.points[0])?;
            let ri = w.objects.index_of_uuid(&root).ok_or("missing_hud")?;
            let part = w.objects.get(i).ok_or("missing_hud")?;
            let (position, rot, _) = crate::scene::Scene::object_transform(w, ri, now, 0).ok_or("hud_not_ready")?;
            let clicked = crate::scene::Scene::object_transform(w, i, now, 0).ok_or("hud_not_ready")?.0;
            let offset = rot.inverse() * (position - clicked) / w.hud_scale(i);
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
                return Err("hud_gesture_denied".into());
            }
            if self.dry_run {
                return Ok(Step::Finish(json!({"ok":true,"object":self.object,"submitted":false})));
            }
            self.held = Some(Held {
                start: now,
                last: now,
                offset,
                position,
                root,
                release,
                extent,
            });
            app.send(grab);
        }
        Ok(Step::Wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gesture_endpoints_and_hold() {
        assert_eq!(interpolate(&[[0.25, 0.5]], 0.9), [0.25, 0.5]);
        let points = [[0., 0.], [0.5, 0.75], [0.75, 0.5]];
        assert_eq!(interpolate(&points, 0.25), [0.25, 0.375]);
        assert_eq!(interpolate(&points, 1.2), points[2]);
    }

    #[test]
    fn hud_bounds_follow_rotation_zoom_and_reserved_area() {
        let view = HudView::new([1024, 512], 0.5, -1.0, 1.0).in_area([0., 0., 512., 512.]);
        let size = Vec3::new(0.125, 1.0, 0.5);
        let rect = screen_rect(view, Vec3::ZERO, size, Quat::IDENTITY).unwrap();
        assert_eq!(rect, [0.125, 0.375, 0.375, 0.625]);
        let rotation = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let rotated = screen_rect(view, Vec3::ZERO, size, rotation).unwrap();
        for (a, b) in rotated.into_iter().zip([0.1875, 0.25, 0.3125, 0.75]) {
            assert!((a - b).abs() < 0.00001);
        }
    }

    #[test]
    fn clipped_bounds_keep_probes_inside_the_view_and_skip_parked_buttons() {
        let view = HudView::new([512, 512], 1.0, -1.0, 1.0);
        let rect = |center| screen_rect(view, center, Vec3::splat(0.25), Quat::IDENTITY);
        let corner = rect(Vec3::new(0., 0.5, -0.5)).unwrap();
        assert_eq!(corner, [0.0, 0.875, 0.125, 1.0]);
        assert_eq!(probes(corner)[0], [0.0625, 0.9375]);
        for [x, y] in probes(corner) {
            assert!((0.0..0.125).contains(&x) && (0.875..1.0).contains(&y));
        }
        assert!(rect(Vec3::Y).is_none());
        assert!(rect(Vec3::NEG_Z).is_none());
        assert!(rect(Vec3::NAN).is_none());
    }
}
