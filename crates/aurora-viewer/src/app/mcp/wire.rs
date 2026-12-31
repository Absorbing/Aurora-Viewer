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
    action: Action,
}

pub(super) struct Call {
    pub received: std::time::Instant,
    pub session: Uuid,
    pub action: Action,
    pub reply: Sender<Value>,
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
                        let (tx, ctx, count) = (tx.clone(), ctx.clone(), active.clone());
                        active.fetch_add(1, Ordering::Relaxed);
                        let worker = std::thread::Builder::new().name("mcp-call".into()).spawn(move || {
                            let _ = serve(socket, tx, ctx);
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

fn serve(mut socket: TcpStream, tx: mpsc::SyncSender<Call>, ctx: egui::Context) -> std::io::Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(4)))?;
    socket.set_write_timeout(Some(Duration::from_secs(8)))?;
    let mut line = Vec::new();
    BufReader::new((&socket).take(2_097_152)).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Ok(());
    }
    let result = if let Ok(Envelope { session, action }) = serde_json::from_slice(&line)
        && !session.is_nil()
    {
        let (reply, rx) = mpsc::channel();
        if tx
            .try_send(Call {
                received: std::time::Instant::now(),
                session,
                action,
                reply,
            })
            .is_err()
        {
            error("viewer_busy")
        } else {
            ctx.request_repaint();
            rx.recv_timeout(Duration::from_secs(125))
                .unwrap_or_else(|_| error("stopped_or_timed_out_check_world"))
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
        let worker = std::thread::spawn(move || serve(socket, tx, egui::Context::default()));
        let session = Uuid::new_v4();
        writeln!(
            client,
            "{}",
            json!({"session":session.simple().to_string(),"action":{"type":"status"}})
        )
        .unwrap();
        let call = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(call.session, session);
        assert!(matches!(call.action, Action::Status));
        call.reply.send(json!({"ok":true,"remaining":17})).unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(result["remaining"], 17);
        worker.join().unwrap().unwrap();
    }
}
