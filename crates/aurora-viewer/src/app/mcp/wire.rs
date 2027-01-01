//! Loopback transport for the stdio companion. No HTTP, files or grid credentials.
//! Bound the work before deserialising. Each connection carries just one call.
use super::{Action, error};
use serde::Deserialize;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    session: Uuid,
    key: Option<Uuid>,
    action: Action,
    wait_until_free_ms: Option<u32>,
    screenshot: Option<super::capture::View>,
}

pub(super) struct Reply {
    pub tx: Sender<Value>,
    pub screenshot: Option<super::capture::View>,
}

pub(super) struct Call {
    pub received: std::time::Instant,
    pub session: Uuid,
    pub key: Option<Uuid>,
    pub action: Action,
    pub wait_until_free_ms: Option<u32>,
    pub reply: Reply,
}

pub(super) struct Server {
    pub calls: Receiver<Call>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Server {
    pub fn start(port: u16, ctx: egui::Context) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        let (tx, calls) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let closed = stop.clone();
        let active = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new().name("mcp-listener".into()).spawn(move || {
            while !closed.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, addr)) => {
                        if !addr.ip().is_loopback() || active.load(Ordering::Relaxed) >= 8 {
                            continue;
                        }
                        let (tx, ctx, count, stopped) = (tx.clone(), ctx.clone(), active.clone(), closed.clone());
                        active.fetch_add(1, Ordering::Relaxed);
                        let worker = std::thread::Builder::new().name("mcp-call".into()).spawn(move || {
                            let _ = serve(socket, tx, ctx, &stopped);
                            count.fetch_sub(1, Ordering::Relaxed);
                        });
                        if worker.is_err() {
                            active.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
                    Err(_) => break,
                }
            }
        })?;
        Ok(Self { calls, stop })
    }
}

fn serve(mut socket: TcpStream, tx: mpsc::SyncSender<Call>, ctx: egui::Context, stopped: &AtomicBool) -> std::io::Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(4)))?;
    socket.set_write_timeout(Some(Duration::from_secs(8)))?;
    let mut line = Vec::new();
    BufReader::new((&socket).take(2_097_152)).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Ok(());
    }
    let result = if let Ok(Envelope {
        session,
        key,
        action,
        wait_until_free_ms,
        screenshot,
    }) = serde_json::from_slice(&line)
        && !session.is_nil()
        && wait_until_free_ms.is_none_or(|ms| ms <= 60_000)
    {
        let (reply, rx) = mpsc::channel();
        let screenshot = if matches!(action, Action::Screenshot { .. } | Action::Burst { .. } | Action::HudScreenshot) {
            None
        } else {
            screenshot
        };
        let listing = match &action {
            Action::Status { directory, offset } => Some((directory.clone().unwrap_or_default(), offset.unwrap_or_default())),
            _ => None,
        };
        if tx
            .try_send(Call {
                received: std::time::Instant::now(),
                session,
                key,
                action,
                wait_until_free_ms,
                reply: Reply { tx: reply, screenshot },
            })
            .is_err()
        {
            error("viewer_busy")
        } else {
            ctx.request_repaint();
            let mut answer = rx
                .recv_timeout(Duration::from_secs(125))
                .unwrap_or_else(|_| error("stopped_or_timed_out_check_world"));
            // Only the viewer can supply the selected directory, after pairing.
            // Enumerate on this bounded socket worker, never on the frame thread.
            if let Some((directory, offset)) = listing
                && answer["ok"] == true
            {
                if !stopped.load(Ordering::Acquire) {
                    super::folder::add_listing(&mut answer, &directory, offset);
                }
                if stopped.load(Ordering::Acquire) {
                    return Ok(());
                }
            }
            answer
        }
    } else {
        error("invalid_request")
    };
    serde_json::to_writer(&socket, &result)?;
    socket.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_transport_carries_one_call_and_one_response() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || serve(socket, tx, egui::Context::default(), &AtomicBool::new(false)));
        let session = Uuid::new_v4();
        writeln!(
            client,
            "{}",
            json!({"session":session.simple().to_string(),"action":{"type":"status"}})
        )
        .unwrap();
        let call = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(call.session, session);
        assert!(matches!(
            call.action,
            Action::Status {
                directory: None,
                offset: None
            }
        ));
        assert!(call.reply.screenshot.is_none());
        call.reply.tx.send(json!({"ok":true,"remaining":17})).unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(result["remaining"], 17);
        assert_eq!(result["files"], json!([]));
        worker.join().unwrap().unwrap();
    }
}
