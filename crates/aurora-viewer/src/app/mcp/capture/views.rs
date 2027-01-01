//! A fixed orbit of second-camera shots. Resolve the subject once at the
//! end of the readiness wait, so later exposures share the same frame.
use super::super::{Action, Panel, objects};
use super::{App, Burst, Duration, Instant, Photo, Step, Value, Vec3, fits, json};
use crate::{build, scene::Scene};
use glam::Quat;
use uuid::Uuid;

const SIDES: [f32; 4] = [0., 90., 180., 270.];

// Count drawn faces, not unique assets. A deferred out-of-view map is
// "settled" in the native portrait pipeline, but is not yet resident.
#[derive(Default, serde::Serialize)]
struct Maps {
    resident: usize,
    builtin: usize,
    pending: usize,
    unavailable: usize,
    unresolved_materials: usize,
}

impl Maps {
    fn inspect(&mut self, scene: &Scene, index: usize) {
        let Some(g) = scene.gpu.get(index) else { return };
        if g.hidden || g.unseen || g.rlva_hidden {
            return;
        }
        // A pending glTF material can currently have a nil (white) base
        // texture. Never count that placeholder as evidence of readiness.
        self.unresolved_materials += g.material_ids.iter().filter(|id| !scene.materials.is_loaded(id)).count();
        for face in &g.faces {
            let id = &face.tex_id;
            if face.pass == crate::scene::Pass::Hidden
                || face.cmd.index_count < 3
                || (*id == aurora_prim::te::WATER_EXCLUSION_TEXTURE && face.pbr_alpha.is_none() && face.te_alpha >= 0.999)
            {
                continue;
            }
            if id.is_nil()
                || *id == aurora_prim::te::BLANK_TEXTURE
                || *id == aurora_prim::te::BLANK_NORMAL
                || *id == aurora_prim::te::IMG_DEFAULT
                || crate::scene::textures::is_builtin_transparent(id)
            {
                self.builtin += 1;
            } else if scene.textures.is_unavailable(id) {
                self.unavailable += 1;
            } else if scene.textures.is_ready(id) {
                self.resident += 1;
            } else {
                self.pending += 1;
            }
        }
    }

    fn status(&self) -> &'static str {
        if self.pending > 0 {
            "pending"
        } else if self.unavailable > 0 {
            "unavailable"
        } else if self.unresolved_materials > 0 || self.resident + self.builtin == 0 {
            "unknown"
        } else {
            "ready"
        }
    }
}

struct Subject {
    center: Vec3,
    orientation: Quat,
    radius: f32,
    ready: bool,
    maps: Maps,
}

fn avatar(app: &App) -> Result<Subject, String> {
    let w = &app.world;
    let id = w.agent_id;
    let idx = w.objects.index_of_uuid(&id).ok_or("avatar_not_ready")?;
    let now = Instant::now();
    let (pelvis, orientation, _) = Scene::object_transform(w, idx, now, 0).ok_or("avatar_not_ready")?;
    // Use the same posed head and feet as the viewer's second camera.
    let head = app.scene.head_world(w, &id, now).ok_or("avatar_not_ready")?;
    let feet = ["mFootLeft", "mFootRight"]
        .iter()
        .filter_map(|joint| app.scene.joint_world(w, &id, joint, now))
        .map(|p| p.z)
        .reduce(f32::min)
        .unwrap_or(pelvis.z - app.scene.pelvis_to_foot(&id).unwrap_or(0.95));
    let top = head.z + 0.16;
    let center = Vec3::new(pelvis.x, pelvis.y, (top + feet) * 0.5);
    let radius = ((top - feet).abs() * 0.5).max(0.45);
    let ready = app.appearance_ui.pending.is_none()
        && !w.attachment_inventory.linking()
        && (app.demo || w.outfit.is_idle())
        && app.scene.own_look_complete(w);
    let mut maps = Maps::default();
    maps.inspect(&app.scene, idx);
    let avatar = w.objects.get(idx).ok_or("avatar_not_ready")?;
    for &i in w.objects.children_of(&avatar.key) {
        let Some(root) = w.objects.get(i) else { continue };
        if (31..=38).contains(&root.attachment_point()) {
            continue;
        }
        maps.inspect(&app.scene, i);
        for &child in w.objects.children_of(&root.key) {
            maps.inspect(&app.scene, child);
        }
    }
    Ok(Subject {
        center,
        orientation,
        radius,
        ready,
        maps,
    })
}

fn object_index(app: &App, id: Uuid) -> Result<usize, String> {
    let idx = objects::readable(app, id)?;
    if app.world.objects.worn_on_hud(idx) || app.world.concealed(idx) {
        return Err("world_camera_subject_required".into());
    }
    Ok(idx)
}

fn object(app: &App, id: Uuid) -> Result<Subject, String> {
    let w = &app.world;
    let idx = object_index(app, id)?;
    let now = Instant::now();
    let (_, orientation, _) = Scene::object_transform(w, idx, now, 0).ok_or("object_not_ready")?;
    // A root frames the whole linkset. A child is a detail shot of that prim.
    let parts = if build::root_of(w, idx) == idx {
        build::family(w, idx)
    } else {
        vec![idx]
    };
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut ready = true;
    let mut maps = Maps::default();
    for i in parts {
        maps.inspect(&app.scene, i);
        let (center, size) = app.scene.click_bounds(w, i).ok_or("object_not_ready")?;
        let (_, rotation, _) = Scene::object_transform(w, i, now, 0).ok_or("object_not_ready")?;
        let basis = glam::Mat3::from_quat(rotation);
        let extent = (basis.x_axis.abs() * size.x + basis.y_axis.abs() * size.y + basis.z_axis.abs() * size.z) * 0.5;
        min = min.min(center - extent);
        max = max.max(center + extent);
        ready &= app
            .scene
            .gpu
            .get(i)
            .is_some_and(|g| g.geom.is_some() && g.geometry_built() && !g.hidden && !g.unseen && !g.rlva_hidden);
    }
    Ok(Subject {
        center: (min + max) * 0.5,
        orientation,
        radius: (max - min).length() * 0.5,
        ready,
        maps,
    })
}

fn fit_distance(radius: f32, size: [u32; 2], fov: f32) -> f32 {
    // The smaller half angle must fit the subject even in a portrait view.
    let aspect = size[0] as f32 / size[1] as f32;
    let half = ((0.5 * fov.to_radians()).tan() * aspect.min(1.)).atan();
    (1.1 * radius / half.sin()).max(0.15)
}

fn orbit(orientation: Quat, angle: f32, elevation: f32) -> Vec3 {
    let (sin, cos) = angle.rem_euclid(360.).to_radians().sin_cos();
    let (up, flat) = elevation.to_radians().sin_cos();
    orientation * Vec3::new(flat * cos, flat * sin, up)
}

pub struct Views {
    action: Action,
    began: Instant,
    ready_since: Option<Instant>,
    framing: Option<Value>,
    pub(super) burst: Option<Burst>,
}

impl Views {
    pub fn new(action: Action) -> Self {
        Self {
            action,
            began: Instant::now(),
            ready_since: None,
            framing: None,
            burst: None,
        }
    }

    pub fn poll(&mut self, app: &App) -> Result<Step, String> {
        let Action::Views {
            object: id,
            angles,
            distance,
            elevation,
            offset,
            view,
            wait_ready_ms,
        } = &self.action
        else {
            return Err("expected_views".into());
        };
        let angles = if angles.is_empty() { &SIDES[..] } else { angles.as_slice() };
        if self.framing.is_none() {
            let elevation = elevation.unwrap_or(0.);
            let wait = wait_ready_ms.unwrap_or(10_000);
            let size = [view.width.unwrap_or(960), view.height.unwrap_or(540)];
            let fov = view.fov_degrees.unwrap_or(40.);
            let offset = Vec3::from_array(offset.unwrap_or_default());
            if !fits(angles.len(), size)
                || angles.iter().any(|a| !a.is_finite())
                || view.eye.is_some()
                || view.target.is_some()
                || !(-90.0..=90.0).contains(&elevation)
                || !offset.is_finite()
                || offset.length() > 512.
                || wait > 30_000
                || !(15.0..=110.0).contains(&fov)
            {
                return Err("invalid_view_orbit".into());
            }
            let subject = match id {
                Some(id) => object(app, *id)?,
                None => avatar(app)?,
            };
            let target = subject.center + subject.orientation * offset;
            let distance = distance.unwrap_or_else(|| fit_distance(subject.radius, size, fov));
            if !(0.1..=512.).contains(&distance) {
                return Err("invalid_orbit_distance".into());
            }
            let now = Instant::now();
            let texture_status = subject.maps.status();
            let ready = subject.ready && texture_status == "ready";
            let settled = if ready || (subject.ready && texture_status == "unavailable" && subject.maps.unresolved_materials == 0) {
                now.duration_since(*self.ready_since.get_or_insert(now)) >= Duration::from_millis(300)
            } else {
                self.ready_since = None;
                false
            };
            let elapsed = now.duration_since(self.began);
            let warming = !settled && elapsed < Duration::from_millis(wait.into());
            let mut frames = Vec::with_capacity(if warming { 1 } else { angles.len() });
            let clock = chrono::Utc::now().timestamp_millis();
            for (i, &angle) in angles.iter().enumerate() {
                let eye = target + orbit(subject.orientation, angle, elevation) * distance;
                let mut photo = Photo::new(
                    eye.to_array(),
                    target.to_array(),
                    Some(size[0]),
                    Some(size[1]),
                    Some(fov),
                    view.midday.unwrap_or(false),
                    view.lod_factor,
                );
                // Keep the second frustum active while geometry loads, but
                // never send a warm-up image to the caller.
                let delay = if warming { 1000 } else { 100 * i as u64 };
                photo.start = now + Duration::from_millis(delay);
                photo.scheduled = Some(clock + delay as i64);
                photo.poll(app)?;
                frames.push((photo, None));
                if warming {
                    break;
                }
            }
            self.burst = Some(Burst { frames, follow: false });
            if warming {
                return Ok(Step::Wait);
            }
            self.framing = Some(json!({
                "object":id,"subject":if id.is_some() { "object" } else { "avatar" },
                "ready":ready, "readiness":if id.is_some() { "geometry_and_base_textures" } else { "avatar_appearance" },
                "subject_ready":subject.ready, "texture_status":texture_status, "textures":subject.maps,
                "waited_ms":elapsed.as_millis() as u64,
                "target":target.to_array(), "distance":distance, "elevation":elevation,
                "angles":angles, "orientation":subject.orientation.to_array()
            }));
        } else if let Some(id) = id {
            object_index(app, *id)?;
        }
        let burst = self.burst.as_mut().ok_or("views_not_ready")?;
        let Step::Finish(mut answer) = burst.poll(app)? else {
            return Ok(Step::Wait);
        };
        if let Some(frames) = answer["frames"].as_array_mut() {
            for (frame, angle) in frames.iter_mut().zip(angles) {
                frame["angle"] = json!(angle);
            }
        }
        if let Some(Value::Object(framing)) = self.framing.take() {
            for (k, v) in framing {
                answer[k] = v;
            }
        }
        Ok(Step::Finish(answer))
    }

    pub fn record(&mut self, panel: &mut Panel, answer: &Value) {
        if let Some(burst) = &mut self.burst {
            burst.record(panel, answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_maps_require_drawn_faces_and_resolved_materials() {
        let mut maps = Maps::default();
        assert_eq!(maps.status(), "unknown");
        maps.builtin = 1;
        maps.unresolved_materials = 1;
        assert_eq!(maps.status(), "unknown");
        maps.unresolved_materials = 0;
        assert_eq!(maps.status(), "ready");
        maps.pending = 2;
        maps.unavailable = 1;
        assert_eq!(maps.status(), "pending");
        maps.pending = 0;
        assert_eq!(maps.status(), "unavailable");
        maps.unavailable = 0;
        maps.resident = 3;
        assert_eq!(maps.status(), "ready");
    }

    #[test]
    fn quarter_turns_use_the_subjects_forward_and_left() {
        let facing = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        for (angle, expected) in [(0., Vec3::Y), (90., -Vec3::X), (180., -Vec3::Y), (-90., Vec3::X), (360., Vec3::Y)] {
            assert!(orbit(facing, angle, 0.).distance(expected) < 1e-5);
        }
        assert!(orbit(facing, 0., 90.).distance(Vec3::Z) < 1e-5);
    }

    #[test]
    fn narrow_views_back_off_and_all_frames_share_the_pixel_cap() {
        let body = fit_distance(1., [960, 540], 40.);
        assert!(fit_distance(1., [540, 960], 40.) > body);
        assert!(fit_distance(2., [960, 540], 40.) > body);
        assert!(fits(16, [960, 540]));
        assert!(!fits(17, [960, 540]));
        assert!(!fits(4, [2560, 1440]));
        assert!(!fits(2, [u32::MAX, u32::MAX]));
    }
}
