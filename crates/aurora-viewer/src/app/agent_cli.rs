//! Local control for a single viewer launched with --agent-stdio.
//! One request in flight. Only the event thread touches the world or renderer.
//! No listener, credential handling, arbitrary paths or deserialised network commands.

mod creator;

use super::{App, Renderer, Screen, Vec3};
use base64::Engine as _;
use image::ImageEncoder as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Creator { action: Box<creator::Action> },
    Status,
    Camera { eye: [f32; 3], target: [f32; 3] },
    Reset,
    Capture,
}

type Pixels = (u32, u32, Vec<u8>);

struct Reply {
    data: Value,
    pixels: Option<Pixels>,
}

impl Reply {
    fn json(data: Value) -> Self {
        Self { data, pixels: None }
    }

    fn encode(mut self) -> Value {
        if let Some((w, h, pixels)) = self.pixels {
            let mut png = Vec::new();
            let encoder = image::codecs::png::PngEncoder::new(&mut png);
            if encoder.write_image(&pixels, w, h, image::ExtendedColorType::Rgba8).is_err() {
                return error("png_encode_failed");
            }
            self.data["width"] = json!(w);
            self.data["height"] = json!(h);
            self.data["png"] = Value::String(base64::engine::general_purpose::STANDARD.encode(png));
        }
        self.data
    }
}

fn error(code: &str) -> Value {
    json!({"ok": false, "error": code})
}

struct Request {
    command: Command,
    reply: Sender<Reply>,
}

struct Pending {
    reply: Sender<Reply>,
    since: Instant,
    earliest: u64,
    stable: u8,
    texture_pass: u64,
}

pub(super) struct Session {
    input: Receiver<Request>,
    view: Option<(Vec3, Vec3)>,
    capture: Option<Pending>,
    creator: Option<Box<creator::Job>>,
    budget: i32,
    edits: bool,
}

impl Session {
    pub(super) fn start() -> anyhow::Result<Option<Self>> {
        if !crate::cli::get().agent_stdio {
            return Ok(None);
        }
        anyhow::ensure!(std::env::var_os("AURORA_CAPTURE").is_none(), "agent_capture_conflict");
        anyhow::ensure!(!crate::cli::get().vr, "agent_vr_conflict");
        let (send, input) = mpsc::channel();
        std::thread::Builder::new().name("aurora-agent".into()).spawn(move || {
            let mut reader = std::io::stdin().lock();
            let mut line = Vec::new();
            loop {
                line.clear();
                // A controller that exceeds the bound or closes a partial line loses the session.
                if (&mut reader).take(4097).read_until(b'\n', &mut line).is_err() || line.last() != Some(&b'\n') || line.len() > 4096 {
                    break;
                }
                let answer = match serde_json::from_slice::<Command>(&line) {
                    Ok(command) => {
                        let (reply, result) = mpsc::channel();
                        if send.send(Request { command, reply }).is_err() {
                            break;
                        }
                        let Ok(response) = result.recv() else { break };
                        response.encode()
                    }
                    Err(_) => error("invalid_request"),
                };
                // The viewer can emit diagnostics too. Frame replies so a controller can discard those.
                let mut out = std::io::stdout().lock();
                if writeln!(out, "AURORA/1 {answer}").and_then(|_| out.flush()).is_err() {
                    break;
                }
            }
        })?;
        Ok(Some(Self {
            input,
            view: None,
            capture: None,
            creator: None,
            edits: std::env::var("AURORA_AGENT_EDIT").as_deref() == Ok("1"),
            budget: std::env::var("AURORA_AGENT_BUDGET")
                .ok()
                .and_then(|n| n.parse::<i32>().ok())
                .unwrap_or(0)
                .max(0),
        }))
    }
}

fn valid_view(eye: Vec3, target: Vec3) -> bool {
    [eye, target].iter().all(|v| v.is_finite() && v.abs().max_element() <= 65536.0) && eye.distance_squared(target) >= 0.0001
}

impl App {
    fn agent_ready(&self) -> bool {
        matches!(self.screen, Screen::World)
            && self.camera.initialized()
            && !self.world.teleporting
            && self.tp_overlay.is_none()
            && !self.exit_prompt.quitting()
    }

    fn agent_blocked(&self) -> bool {
        self.world.rlva.second_camera_blocked()
            || self.world.rlva.camera_view_held()
            || self.world.rlva.has("showloc")
            || self.world.rlva_has_locked_hud()
            || self.vr_camera.is_some()
    }

    fn agent_status(&self) -> Value {
        let ready = self.agent_ready();
        let blocked = ready && self.agent_blocked();
        let mut state = json!({
            "ok": true, "demo": self.demo, "hidden": crate::cli::get().agent_hidden,
            "ready": ready, "restricted": blocked, "frame": self.frame_count,
            "edits": self.agent_cli.as_ref().is_some_and(|s| s.edits),
            "remaining": self.agent_cli.as_ref().map_or(0, |s| s.budget),
            "screen": match self.screen {
                Screen::Login => "login",
                Screen::Loading { .. } => "loading",
                Screen::World => "world",
            },
        });
        if ready && !blocked {
            let limits = self.world.prim_limits();
            state["prim_size"] = json!([limits.min, limits.max]);
            if let Some(region) = self.world.main() {
                state["region_size"] = json!([region.heightmap.size_x, region.heightmap.size_y]);
            }
            state["eye"] = json!(self.camera.position.to_array());
            state["forward"] = json!(self.camera.forward().to_array());
            state["pending_textures"] = json!(self.scene.textures.pending_in_view());
            state["pending_geometry"] = json!(self.scene.stats.geom_pending);
        }
        state
    }

    /// Poll once per frame. EOF from the owner goes through the normal logout path.
    pub(super) fn poll_agent_pipe(&mut self) -> bool {
        if self.tick_creator() {
            return false;
        }
        let Some(session) = &self.agent_cli else { return false };
        let Request { command, reply } = match session.input.try_recv() {
            Err(TryRecvError::Disconnected) => return true,
            Err(TryRecvError::Empty) => return false,
            Ok(request) => request,
        };
        let data = match command {
            Command::Status => self.agent_status(),
            _ if !self.agent_ready() => error("world_not_ready"),
            _ if self.agent_blocked() => error("view_restricted"),
            Command::Creator { action } => {
                self.begin_creator(*action, reply);
                return false;
            }
            Command::Camera { eye, target } => {
                let view = (Vec3::from_array(eye), Vec3::from_array(target));
                if valid_view(view.0, view.1) {
                    if let Some(session) = &mut self.agent_cli {
                        session.view = Some(view);
                    }
                    json!({"ok": true, "frame": self.frame_count})
                } else {
                    error("invalid_view")
                }
            }
            Command::Reset => {
                self.agent_release_camera();
                json!({"ok": true, "frame": self.frame_count})
            }
            Command::Capture => {
                if let Some(session) = &mut self.agent_cli {
                    session.capture = Some(Pending {
                        reply,
                        since: Instant::now(),
                        earliest: self.frame_count + 3,
                        stable: 0,
                        texture_pass: self.scene.textures.wants_passes(),
                    });
                }
                return false;
            }
        };
        let _ = reply.send(Reply::json(data));
        false
    }

    pub(super) fn agent_camera_active(&self) -> bool {
        self.agent_cli.as_ref().is_some_and(|s| s.view.is_some())
    }

    fn agent_release_camera(&mut self) {
        if self.agent_cli.as_mut().and_then(|s| s.view.take()).is_some() {
            self.camera.end_free(&self.settings.camera);
        }
    }

    pub(super) fn agent_camera(&mut self) {
        let Some((eye, target)) = self.agent_cli.as_ref().and_then(|s| s.view) else {
            return;
        };
        if !self.agent_ready() || self.agent_blocked() {
            self.agent_release_camera();
            return;
        }
        self.camera.start_free(&mut self.world.agent, &self.settings.camera);
        if let Some(free) = self.camera.free_mut() {
            *free = crate::camera::FreeCamera::from_view(eye, target);
        }
    }

    fn agent_fail_capture(&mut self, code: &str) {
        if let Some(pending) = self.agent_cli.as_mut().and_then(|s| s.capture.take()) {
            let _ = pending.reply.send(Reply::json(error(code)));
        }
    }

    fn agent_capture_pending(&self) -> bool {
        self.agent_cli.as_ref().is_some_and(|s| s.capture.is_some())
    }

    /// Never let a login screen, a stale readback or another capture stand in for the world.
    pub(super) fn agent_capture_begin(&mut self, renderer: &mut Renderer, paused: bool) -> bool {
        if !self.agent_capture_pending() {
            return false;
        }
        if !self.agent_ready() || self.agent_blocked() {
            self.agent_fail_capture("view_unavailable");
            return false;
        }
        let Some(job) = self.agent_cli.as_mut().and_then(|s| s.capture.as_mut()) else {
            return false;
        };
        if job.since.elapsed() >= Duration::from_secs(45) {
            self.agent_fail_capture("scene_timeout");
            return false;
        }
        if paused
            || self.frame_count < job.earliest
            || !renderer.settings_applied()
            || self.scene.textures.wants_dropped()
            || self.scene.textures.wants_passes() == job.texture_pass
            || self.scene.textures.pending_in_view() != 0
            || self.scene.stats.geom_pending != 0
            || renderer.capture_scene
            || renderer.capture_request
            || renderer.captured.is_some()
            || renderer.snapshot_request.is_some()
            || renderer.film_request.is_some()
            || self.scene_capture_pending
            || self.report_abuse.capture_pending
            || self.inventory_images.capturing.is_some()
        {
            job.stable = 0;
            return false;
        }
        job.stable += 1;
        if job.stable < 3 {
            return false;
        }
        renderer.capture_request = true;
        true
    }

    // The capture path waits for this frame's readback. Fail closed on a skipped frame.
    pub(super) fn agent_capture_finish(&mut self, renderer: &mut Renderer) {
        renderer.capture_request = false;
        let Some(pixels) = renderer.captured.take() else {
            self.agent_fail_capture("readback_failed");
            return;
        };
        if let Some(job) = self.agent_cli.as_mut().and_then(|s| s.capture.take()) {
            let _ = job.reply.send(Reply {
                data: self.agent_status(),
                pixels: Some(pixels),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_camera_and_strict_protocol() {
        assert!(valid_view(Vec3::ZERO, Vec3::X));
        assert!(!valid_view(Vec3::ZERO, Vec3::ZERO));
        assert!(!valid_view(Vec3::NAN, Vec3::X));
        assert!(!valid_view(Vec3::ZERO, Vec3::splat(70000.0)));
        assert!(serde_json::from_str::<Command>(r#"{"op":"delete"}"#).is_err());
        assert!(serde_json::from_str::<Command>(r#"{"op":"camera","eye":[1,2],"target":[1,2,3]}"#).is_err());
        assert!(serde_json::from_str::<Command>(r#"{"op":"camera","eye":[1,2,3],"target":[4,5,6]}"#).is_ok());
    }

    #[test]
    fn strict_creator_requests() {
        let spec = json!({"kind":"mesh","path":"body.dae","medium":"mid.dae","physics":"hull.dae"});
        let decode = |action: Value| serde_json::from_value::<Command>(json!({"op":"creator","action":action}));
        assert!(decode(json!({"type":"upload","spec":spec})).is_ok());
        assert!(decode(json!({"type":"upload","spec":spec,"max_cost":0})).is_ok());
        assert!(decode(json!({"type":"upload","spec":spec,"max_cost":true})).is_err());
        assert!(decode(json!({"type":"upload","spec":spec,"force":true})).is_err());
        assert!(decode(json!({"type":"inspect","object":"not-a-uuid"})).is_err());
        assert!(decode(json!({"type":"link","objects":["00000000-0000-4000-8000-000000000001"]})).is_ok());
    }

    #[test]
    fn reply_carries_a_decodable_png() {
        let reply = Reply {
            data: json!({"ok": true}),
            pixels: Some((2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255])),
        };
        let data = reply.encode();
        let png = base64::engine::general_purpose::STANDARD.decode(data["png"].as_str().unwrap()).unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(1, 0).0, [0, 255, 0, 255]);
    }
}
