//! Borrow only an idle second view. A dropped frame can be retried, but
//! the main camera, the HUD and the user's photo queue are never touched.
use super::{App, Step, Work};
use aurora_render::second_view::{Picture, SecondViewJob};
use base64::Engine as _;
use glam::Vec3;
use image::ImageEncoder as _;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

pub(super) struct Photo {
    eye: Vec3,
    target: Vec3,
    size: [u32; 2],
    fov: f32,
    midday: bool,
    lod: Option<f32>,
    start: Instant,
    pixels: Option<Receiver<Picture>>,
    encoded: Option<Receiver<Value>>,
}

impl Photo {
    pub(super) fn new(
        eye: [f32; 3],
        target: [f32; 3],
        width: Option<u32>,
        height: Option<u32>,
        degrees: Option<f32>,
        midday: bool,
        lod: Option<f32>,
    ) -> Self {
        Self {
            eye: Vec3::from_array(eye),
            target: Vec3::from_array(target),
            size: [width.unwrap_or(1280), height.unwrap_or(720)],
            fov: degrees.unwrap_or(55.0),
            midday,
            lod,
            start: Instant::now(),
            pixels: None,
            encoded: None,
        }
    }

    fn valid(&self) -> bool {
        let [w, h] = self.size;
        self.eye.is_finite()
            && self.target.is_finite()
            && self.eye.length() < 100_000.0
            && self.target.length() < 100_000.0
            && self.eye.distance(self.target) > 0.01
            && (15.0..=110.0).contains(&self.fov)
            && self.lod.is_none_or(|v| (0.5..=4.0).contains(&v))
            && (64..=2560).contains(&w)
            && (64..=2560).contains(&h)
            && w * h <= 2560 * 1440
    }

    pub(super) fn poll(&mut self, app: &App) -> Result<Step, String> {
        if !self.valid() {
            return Err("invalid_camera_or_resolution".into());
        }
        if self.midday && app.world.rlva.has("setenv") {
            return Err("lighting_restricted".into());
        }
        if app.panels.second_camera || app.camera.first_person_view() || app.scene_paused() {
            return Err("second_camera_busy_or_paused".into());
        }
        if self.start.elapsed() > Duration::from_secs(20) {
            return Err("second_view_unavailable".into());
        }
        if let Some(rx) = &self.encoded {
            return match rx.try_recv() {
                Ok(result) => Ok(Step::Finish(result)),
                Err(TryRecvError::Empty) => Ok(Step::Wait),
                Err(TryRecvError::Disconnected) => Err("png_failed".into()),
            };
        }
        if let Some(rx) = &self.pixels {
            match rx.try_recv() {
                Ok((width, height, pixels)) => {
                    let midday = self.midday;
                    let lod = self.lod.unwrap_or(app.settings.lod_factor);
                    let (tx, rx) = mpsc::channel();
                    self.encoded = Some(rx);
                    app.scene.jobs.execute(move || {
                        let mut png = Vec::new();
                        if image::codecs::png::PngEncoder::new(&mut png)
                            .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
                            .is_ok()
                        {
                            let data = base64::engine::general_purpose::STANDARD.encode(png);
                            let _ = tx.send(json!({"ok":true,"width":width,"height":height,"midday":midday,"lod_factor":lod,"png":data}));
                        }
                    });
                }
                Err(TryRecvError::Disconnected) => self.pixels = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        Ok(Step::Wait)
    }
}

impl App {
    pub(in crate::app) fn mcp_lod(&self) -> Option<f32> {
        let Work::Capture(photo) = &self.mcp.job.as_ref()?.work else {
            return None;
        };
        photo.lod.filter(|_| photo.valid() && photo.encoded.is_none() && self.mcp_ready())
    }

    pub(in crate::app) fn mcp_camera(&mut self) -> Option<SecondViewJob> {
        if !self.mcp_ready() {
            return None;
        }
        let Work::Capture(photo) = &mut self.mcp.job.as_mut()?.work else {
            return None;
        };
        if photo.pixels.is_some() || photo.encoded.is_some() || !photo.valid() || (photo.midday && self.world.rlva.has("setenv")) {
            return None;
        }
        let lighting = photo.midday.then(|| {
            use crate::world::{eep, env};
            let light = env::Environment::from_eep(
                &eep::SkyFrame::with_sun(env::midday_sun()),
                &eep::WaterFrame::default(),
                glam::Vec2::ZERO,
                self.settings.draw_distance,
            );
            std::sync::Arc::new(aurora_render::second_view::Lighting {
                sky: light.sky,
                sun_dir: light.sun_dir,
                sun_color: light.sun_color,
                sun_visible: light.sun_visible,
                zenith: light.zenith,
                horizon: light.horizon,
                ground: light.ground,
                fog_color: light.fog_color,
                fog_density: light.fog_density,
            })
        });
        let eye = photo.eye;
        let direction = (photo.target - eye).normalize();
        let up = if direction.z.abs() > 0.999 { Vec3::Y } else { Vec3::Z };
        let size = photo.size;
        let fov_y = photo.fov.to_radians();
        // Give the shared scene several frames to request geometry at the new LOD.
        let warming = photo.lod.is_some() && photo.start.elapsed() < Duration::from_millis(800);
        let readback = (!warming).then(|| {
            let (tx, rx) = mpsc::channel();
            photo.pixels = Some(rx);
            tx
        });
        Some(SecondViewJob {
            lighting,
            view: glam::camera::rh::view::look_to_mat4(eye, direction, up),
            proj: glam::camera::rh::proj::directx::perspective_infinite_reverse(
                fov_y,
                size[0] as f32 / size[1] as f32,
                crate::camera::second::NEAR,
            ),
            eye,
            size,
            fov_y,
            readback,
            fall_seen: self.fall_seen_at(eye),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_rejects_degenerate_or_oversized_requests() {
        let photo = |target, width| Photo::new([0.; 3], target, Some(width), None, None, false, None);
        assert!(!Photo::new([0.; 3], [1.; 3], None, None, None, true, Some(4.1)).valid());
        assert!(photo([0., 0., 1.], 1280).valid());
        assert!(!photo([0.; 3], 1280).valid());
        assert!(!photo([f32::NAN, 0., 0.], 1280).valid());
        assert!(!photo([1.; 3], u32::MAX).valid());
    }
}
