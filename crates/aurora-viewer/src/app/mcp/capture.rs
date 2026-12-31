//! Borrow only an idle second view. A dropped frame can be retried, but
//! the main camera, the HUD and the user's photo queue are never touched.
use super::{App, Step, Work, wire};
use aurora_render::second_view::{Picture, SecondViewJob};
use base64::Engine as _;
use glam::Vec3;
use image::ImageEncoder as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct View {
    eye: Option<[f32; 3]>,
    target: Option<[f32; 3]>,
    width: Option<u32>,
    height: Option<u32>,
    fov_degrees: Option<f32>,
    midday: Option<bool>,
    lod_factor: Option<f32>,
}

impl View {
    fn photo(self, eye: Vec3, forward: Vec3, fov: f32) -> Photo {
        let eye = self.eye.map_or(eye, Vec3::from_array);
        Photo::new(
            eye.to_array(),
            self.target.unwrap_or_else(|| (eye + forward).to_array()),
            Some(self.width.unwrap_or(960)),
            Some(self.height.unwrap_or(540)),
            Some(self.fov_degrees.unwrap_or_else(|| fov.to_degrees().clamp(15., 110.))),
            self.midday.unwrap_or(false),
            self.lod_factor,
        )
    }
}

// Retain the actual operation's response until its optional frame arrives.
// A failed picture must never turn a completed write into a failed call.
pub(super) struct Preview {
    photo: Photo,
    region: Option<(u32, u32)>,
    tx: mpsc::Sender<Value>,
    answer: Value,
}

impl Preview {
    pub(super) fn unavailable(mut self, reason: &str) {
        self.answer["screenshot_error"] = json!(reason);
        let _ = self.tx.send(self.answer);
    }

    fn complete(mut self, mut image: Value) {
        if image["ok"] != true || !image["png"].is_string() {
            return self.unavailable("png_failed");
        }
        self.answer["png"] = image["png"].take();
        self.answer["screenshot"] = json!({
            "eye": self.photo.eye.to_array(), "target": self.photo.target.to_array(),
            "width": image["width"], "height": image["height"], "fov_degrees": self.photo.fov,
            "midday": image["midday"], "lod_factor": image["lod_factor"],
        });
        let _ = self.tx.send(self.answer);
    }
}

pub(super) struct Photo {
    eye: Vec3,
    target: Vec3,
    size: [u32; 2],
    fov: f32,
    midday: bool,
    lod: Option<f32>,
    start: Instant,
    pixels: Option<Receiver<Picture>>,
    encoded: Option<Receiver<(Value, Option<egui::ColorImage>)>>,
    pub(super) thumbnail: Option<egui::TextureHandle>,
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
            thumbnail: None,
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
                Ok((result, thumb)) => {
                    self.thumbnail = thumb.map(|image| app.egui_ctx.load_texture("mcp-build", image, egui::TextureOptions::LINEAR));
                    Ok(Step::Finish(result))
                }
                Err(TryRecvError::Empty) => Ok(Step::Wait),
                Err(TryRecvError::Disconnected) => Err("png_failed".into()),
            };
        }
        if let Some(rx) = &self.pixels {
            match rx.try_recv() {
                Ok((width, height, pixels)) => {
                    let midday = self.midday;
                    let lod = self.lod.unwrap_or(app.settings.lod_factor);
                    let in_build = !app.mcp.live.is_empty();
                    let (tx, rx) = mpsc::channel();
                    self.encoded = Some(rx);
                    app.scene.jobs.execute(move || {
                        let mut png = Vec::new();
                        if image::codecs::png::PngEncoder::new(&mut png)
                            .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
                            .is_ok()
                        {
                            let data = base64::engine::general_purpose::STANDARD.encode(png);
                            let thumb = if in_build {
                                image::RgbaImage::from_raw(width, height, pixels).map(|rgba| {
                                    let side = width.max(height).max(384);
                                    let (w, h) = (width * 384 / side, height * 384 / side);
                                    let small = image::imageops::thumbnail(&rgba, w, h);
                                    egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], small.as_raw())
                                })
                            } else {
                                None
                            };
                            let _ = tx.send((
                                json!({"ok":true,"width":width,"height":height,"midday":midday,"lod_factor":lod,"png":data}),
                                thumb,
                            ));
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
    pub(super) fn mcp_answer(&mut self, reply: wire::Reply, answer: Value) {
        let Some(view) = reply.screenshot else {
            let _ = reply.tx.send(answer);
            return;
        };
        let preview = Preview {
            photo: view.photo(self.camera.position, self.camera.forward(), self.camera.fov_y),
            region: self.world.main_origin(),
            tx: reply.tx,
            answer,
        };
        if !self.mcp_ready() {
            self.mcp_picture_error(preview, "not_ready_or_restricted");
        } else if self.mcp.preview.is_some() || matches!(self.mcp.job.as_ref().map(|job| &job.work), Some(Work::Capture(_))) {
            self.mcp_picture_error(preview, "second_camera_busy");
        } else {
            self.mcp.preview = Some(Box::new(preview));
        }
    }

    fn mcp_picture_error(&mut self, mut preview: Preview, reason: &str) {
        self.mcp.picture(&preview.answer, &super::error(reason), &mut preview.photo);
        preview.unavailable(reason);
    }

    pub(super) fn mcp_preview_tick(&mut self) {
        let Some(mut preview) = self.mcp.preview.take() else { return };
        if !self.mcp_ready() || self.world.main_origin() != preview.region {
            return self.mcp_picture_error(*preview, "world_changed_or_restricted");
        }
        if preview.photo.start.elapsed() > Duration::from_secs(5) {
            return self.mcp_picture_error(*preview, "preview_timeout");
        }
        match preview.photo.poll(self) {
            Ok(Step::Finish(image)) => {
                self.mcp.picture(&preview.answer, &image, &mut preview.photo);
                preview.complete(image);
            }
            Ok(Step::Wait) => self.mcp.preview = Some(preview),
            Err(reason) => self.mcp_picture_error(*preview, &reason),
            Ok(Step::Send(_)) => self.mcp_picture_error(*preview, "unexpected_capture_command"),
        }
    }

    pub(in crate::app) fn mcp_lod(&self) -> Option<f32> {
        let photo = match self.mcp.job.as_ref().map(|job| &job.work) {
            Some(Work::Capture(photo)) => photo,
            _ => &self.mcp.preview.as_ref()?.photo,
        };
        photo.lod.filter(|_| photo.valid() && photo.encoded.is_none() && self.mcp_ready())
    }

    pub(in crate::app) fn mcp_camera(&mut self) -> Option<SecondViewJob> {
        if !self.mcp_ready() {
            return None;
        }
        let photo = match self.mcp.job.as_mut().map(|job| &mut job.work) {
            Some(Work::Capture(photo)) => photo,
            _ => &mut self.mcp.preview.as_mut()?.photo,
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
    fn per_call_views_inherit_the_camera_or_use_explicit_region_coordinates() {
        let current = View::default().photo(Vec3::Y, Vec3::X, 1.);
        assert_eq!(current.eye, Vec3::Y);
        assert_eq!(current.target, Vec3::Y + Vec3::X);
        assert_eq!(current.size, [960, 540]);
        let view: View = serde_json::from_value(json!({
            "eye":[1,2,3], "target":[3,2,1], "midday":true, "lod_factor":3, "width":640, "height":360,
        }))
        .unwrap();
        let custom = view.photo(Vec3::ZERO, Vec3::X, 1.);
        assert_eq!(custom.eye.to_array(), [1., 2., 3.]);
        assert_eq!(custom.target.to_array(), [3., 2., 1.]);
        assert_eq!(custom.size, [640, 360]);
        assert!(custom.valid() && custom.midday);
        assert_eq!(custom.lod, Some(3.));
    }

    #[test]
    fn preview_result_preserves_the_action_even_on_failure() {
        let (tx, rx) = mpsc::channel();
        let preview = |ok| Preview {
            photo: View::default().photo(Vec3::ZERO, Vec3::X, 1.),
            region: None,
            tx: tx.clone(),
            answer: json!({"ok":ok,"cost":15}),
        };
        preview(true).unavailable("second_camera_busy");
        assert_eq!(
            rx.recv().unwrap(),
            json!({"ok":true,"cost":15,"screenshot_error":"second_camera_busy"})
        );
        preview(false).complete(json!({"ok":true,"png":"image","width":960,"height":540}));
        let result = rx.recv().unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["png"], "image");
        assert_eq!(result["screenshot"]["width"], 960);
    }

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
