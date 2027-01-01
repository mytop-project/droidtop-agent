//! `droidtop-agent run`: serves paired handhelds through libonii-sync's own server (mytop-project/tracker#1041, B6;
//! #1035): the LAN listener, discovery answers, direct WireGuard, rendezvous away from the LAN and the relay all run in
//! the shared library, and every connection is answered by this agent's host ([`crate::host_answer`]). What stays
//! here is what only the agent does: the streaming consent monitor, the library scan, the cloud share and Syncthing
//! rounds, and serving a stream a tunnel carries with the embedded Windowcast host.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use droidtop_agent_core::keys::PeerId;
use droidtop_agent_core::sync::LockExt;
use droidtop_agent_core::PORT;
use onii_sync_rs::{Cancel, HostHandle, ServerOptions};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{periodic, Agent};

pub fn run(agent: Arc<Agent>) -> std::io::Result<()> {
    let io = |e: onii_sync_rs::Error| std::io::Error::other(e.to_string());
    let store = crate::library_store(&agent).map_err(io)?;
    let host = HostHandle::new(crate::host_answer::AgentHost(agent.clone())).map_err(io)?;
    let cancel = Cancel::new().map_err(io)?;

    // A bounded policy refresh sees changes written by a separate operator
    // process while media is active. If it cannot start or dies, do not let
    // the embedded host continue serving unverifiable permissions.
    let monitor = agent.clone();
    thread::Builder::new().name("droidtop-stream-consent".into()).spawn(move || {
        struct Running<'a>(&'a Agent);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.stream_monitor.store(false, Ordering::Release);
                self.0.streamer.stop();
            }
        }
        let _running = Running(&monitor);
        monitor.stream_monitor.store(true, Ordering::Release);
        while !monitor.stop.is_stopped() {
            let outcome = monitor.stream_policy.lock().unwrap_or_else(|e| e.into_inner()).refresh(&monitor);
            if let Err(error) = outcome {
                monitor.events.warn("stream", format!("Could not reconcile streaming consent: {error}"), json!({}));
            }
            monitor.stop.sleep(Duration::from_millis(500));
        }
    })?;

    periodic::spawn(
        "scan",
        &agent,
        Duration::ZERO,
        |a| Duration::from_secs(a.store.settings.locked().scan_minutes.max(5) * 60),
        |a| {
            let changes = a.rescan();
            if changes > 0 {
                a.events.info("library", format!("Library: {changes} changes from the scan."), json!({ "changes": changes }));
            }
        },
    );
    periodic::spawn(
        "share",
        &agent,
        Duration::ZERO,
        |_| Duration::from_secs(60),
        |a| {
            if let Err(e) = crate::share::process(a) {
                a.events.warn("share", format!("Cloud share: {e}"), json!({}));
            }
        },
    );
    periodic::spawn("syncthing", &agent, Duration::ZERO, |_| Duration::from_secs(30), crate::syncthing::tick);

    // Streams from away (mytop-project/tracker#113): the library hands each one to this loopback port, with a token
    // only it and this process know. Only where this computer can host a stream: elsewhere the tunnel's side link
    // stays untaken, which closes it.
    let carry = if droidtop_agent_stream::supported() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let mut secret = [0u8; 16];
        OsRng.fill_bytes(&mut secret);
        let token = droidtop_agent_core::hex::encode(&secret);
        let (a, t) = (agent.clone(), token.clone());
        thread::Builder::new().name("droidtop-carried".into()).spawn(move || take_carried(a, listener, t))?;
        Some(json!({ "port": port, "token": token }))
    } else {
        None
    };

    // The library's server stops when the agent does.
    let (a, c) = (agent.clone(), cancel.clone());
    thread::Builder::new().name("droidtop-stop".into()).spawn(move || {
        while !a.stop.sleep(Duration::from_secs(3600)) {}
        let _ = c.cancel();
    })?;

    let options = ServerOptions { port: Some(PORT), discovery: true, wireguard: true, relay: None, carry };
    let events = agent.clone();
    let mut on_event = move |name: &str, v: Value| server_event(&events, name, v);
    onii_sync_rs::serve_forever(&store, &host, &cancel, &options, &mut on_event).map_err(io)
}

/// What the library's server said, as the agent's own events (the same kinds and words as when it served itself).
fn server_event(agent: &Agent, name: &str, v: Value) {
    let text = |v: &Value| v["message"].as_str().unwrap_or_default().to_owned();
    match name {
        "listening" => agent.events.info("listening", text(&v), v["details"].clone()),
        "session_ended" => {
            let detail = json!({ "peer": v["peer"], "device": v["device"], "error": v["error"] });
            if v["error"].is_null() {
                agent.events.info("session", text(&v), detail);
            } else {
                agent.events.warn("session", text(&v), detail);
            }
        }
        "warning" => agent.events.warn(topic(v["topic"].as_str().unwrap_or_default()), text(&v), json!({})),
        "relay" => agent.events.info("relay", text(&v), v["details"].clone()),
        // The address the NAT gives the WireGuard socket, which the host states as an endpoint in its hello.
        "rendezvous" => {
            agent.rendezvous.locked().mapped = v["mapped"].as_str().and_then(|m| m.parse().ok());
        }
        // The agent reports the streams it serves itself ([`away_stream`]).
        _ => {}
    }
}

/// The agent's event kinds for the topics the library's warnings name.
fn topic(topic: &str) -> &'static str {
    match topic {
        "discovery" => "discovery",
        "wireguard" => "wireguard",
        "rendezvous" => "rendezvous",
        "relay" => "relay",
        "session" => "session",
        "stream" => "stream",
        _ => "server",
    }
}

/// The first line the library writes on a carried stream's connection (#1041, B6).
#[derive(Deserialize)]
struct Header {
    token: String,
    peer: String,
    udp: u16,
}

/// Takes each stream the library hands over on `listener`: it must start with `token` and name a paired device.
fn take_carried(agent: Arc<Agent>, listener: TcpListener, token: String) {
    for conn in listener.incoming() {
        if agent.stop.is_stopped() {
            break;
        }
        let Ok(conn) = conn else { continue };
        let (a, t) = (agent.clone(), token.clone());
        thread::spawn(move || {
            if let Err(e) = carried(&a, conn, &t) {
                a.events.warn("stream", format!("A stream from away was refused: {e}"), json!({}));
            }
        });
    }
}

/// Compares the whole of both, so the time taken says nothing about where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

pub(crate) fn carried(agent: &Arc<Agent>, conn: TcpStream, token: &str) -> Result<(), String> {
    conn.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(conn.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.by_ref().take(4096).read_line(&mut line).map_err(|e| e.to_string())?;
    let header: Header = serde_json::from_str(line.trim()).map_err(|_| "it did not start with the library's header".to_string())?;
    if !same(header.token.as_bytes(), token.as_bytes()) {
        return Err("its token was wrong".into());
    }
    let peer = PeerId::from_hex(&header.peer).map_err(|_| "it named no device".to_string())?;
    if !agent.store.is_trusted(&peer) {
        return Err("it came from a device that is not paired".into());
    }
    conn.set_read_timeout(None).map_err(|e| e.to_string())?;
    let c = bridge(reader, conn, header.udp, token).map_err(|e| e.to_string())?;
    away_stream(agent, peer, c);
    Ok(())
}

/// The connection and the library's loopback UDP socket as the queues the embedded host serves a carried stream
/// from ([`droidtop_agent_stream::Carried`]).
fn bridge(
    mut reader: BufReader<TcpStream>,
    conn: TcpStream,
    udp_port: u16,
    token: &str,
) -> std::io::Result<droidtop_agent_stream::Carried> {
    let (side_out, side_out_rx) = mpsc::channel::<Vec<u8>>();
    let (side_in_tx, side_in) = mpsc::channel::<Vec<u8>>();
    let (datagrams_out, datagrams_out_rx) = mpsc::channel::<Vec<u8>>();
    let (datagrams_in_tx, datagrams_in) = mpsc::channel::<Vec<u8>>();
    let done = Arc::new(AtomicBool::new(false));

    // The side link's bytes from the handheld; an empty chunk is its end.
    let d = done.clone();
    thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if side_in_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = side_in_tx.send(Vec::new());
        d.store(true, Ordering::SeqCst);
    });
    // The host's bytes to the handheld, until it drops its end.
    let mut writer = conn;
    thread::spawn(move || {
        for chunk in side_out_rx {
            if writer.write_all(&chunk).is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });

    // Datagrams: the library takes them only from the address whose first datagram was the token.
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let library = SocketAddr::from((Ipv4Addr::LOCALHOST, udp_port));
    udp.send_to(token.as_bytes(), library)?;
    udp.set_read_timeout(Some(Duration::from_millis(200)))?;
    let sender = udp.try_clone()?;
    thread::spawn(move || {
        for datagram in datagrams_out_rx {
            let _ = sender.send_to(&datagram, library);
        }
    });
    thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        while !done.load(Ordering::SeqCst) {
            let Ok((n, from)) = udp.recv_from(&mut buf) else { continue };
            if from == library && datagrams_in_tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    Ok(droidtop_agent_stream::Carried { side_out, side_in, datagrams_out, datagrams_in })
}

/// Serves a stream the handheld started on a tunnel's side link with the embedded host, on this thread, once it has
/// said its first words. The host lets in only the viewer the handheld named when it asked to watch a game here, the
/// same as on the LAN (docs/DESIGN.md section 22).
fn away_stream(agent: &Arc<Agent>, peer: PeerId, carried: droidtop_agent_stream::Carried) {
    let Some(first) = carried.first_words() else { return };
    let device = agent.store.device_name(&peer);
    let detail = json!({ "peer": peer.to_hex(), "device": device });
    agent.events.info("stream", format!("{device} is watching from away, through WireGuard."), detail.clone());
    let admission = agent.stream_policy.lock().unwrap_or_else(|e| e.into_inner()).carried_viewer(agent, &peer);
    let result = admission.and_then(|(generation, viewer)| {
        agent.streamer.serve_carried(generation, &viewer, carried, first, format!("{device} (WireGuard)"))
    });
    match result {
        Ok(()) => agent.events.info("stream", format!("{device} stopped watching from away."), detail),
        Err(e) => agent.events.warn("stream", format!("Streaming to {device} from away: {e}"), detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_compare_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"abcd"));
    }
}
