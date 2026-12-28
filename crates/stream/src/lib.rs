//! Streaming the window of a game this computer started for a handheld,
//! with its sound and gamepads (docs/DESIGN.md section 22). This is
//! windowcast's host, embedded: the windowcast library serves, and this
//! crate only starts it, once, the first time a handheld asks to watch a
//! game, and keeps it for the life of the process. Pythia, which hosts the
//! agent in its own process, gets it through the agent.
//!
//! The host uses the identity and trusted list the agent already shares
//! with windowcast on this computer (`windowcast_identity::computer_dir`),
//! so a handheld's stream answers as the computer it paired with. PIN
//! pairing stays closed: a handheld's viewer is trusted because the agent
//! pinned it for a paired handheld that may start games here.
//!
//! On Windows and, in builds with the `linux-host` feature, on Linux, where
//! windowcast's host follows the desktop it finds (KDE Plasma through KWin,
//! or a wlroots compositor such as sway). There is no macOS host yet.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

// The agent's tunnel as windowcast's carrier (mytop-project/tracker#113); also
// built for its tests on Linux x86_64, where nothing serves it.
#[cfg(any(hosts, all(test, target_os = "linux", target_arch = "x86_64")))]
pub mod carried;

/// The port windowcast's host listens on, the one a handheld assumes when the
/// answer names no address.
pub const PORT: u16 = 47100;

/// One tunnel session's side link and datagrams, as mytop-sync hands them
/// over (`TunnelStream::side` and `TunnelStream::datagrams`). An empty read
/// on the side link is its end; dropping `side_out` closes it.
pub struct Carried {
    pub side_out: Sender<Vec<u8>>,
    pub side_in: Receiver<Vec<u8>>,
    pub datagrams_out: Sender<Vec<u8>>,
    pub datagrams_in: Receiver<Vec<u8>>,
}

impl Carried {
    /// Waits for the other end to say something on the side link: the
    /// handheld starting a stream's signaling. Its first bytes, or `None`
    /// when the tunnel ended first.
    pub fn first_words(&self) -> Option<Vec<u8>> {
        self.side_in.recv().ok().filter(|chunk| !chunk.is_empty())
    }
}

/// Whether this build can host a stream on this system.
pub const fn supported() -> bool {
    cfg!(hosts)
}

/// Explains why the handheld's launch-and-stream operation is unavailable.
pub fn remote_play_unavailable() -> &'static str {
    if cfg!(target_os = "linux") {
        "This build of Droidtop Agent has no streaming host for handheld remote play. A native Mytop session can share an approved window as video."
    } else if cfg!(target_os = "macos") {
        "Handheld remote play is not available on macOS yet. Droidtop Agent supports library and save sync on macOS."
    } else {
        "Handheld remote play is not available on this system."
    }
}

/// Who serves windowcast's port on this computer once [`Streamer::ensure`]
/// returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosting {
    /// This process: the embedded host.
    Here,
    /// Another program already listens on windowcast's port, most likely
    /// windowcast's own app on the same identity and trusted list. Embedded callers must refuse it.
    Elsewhere,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(hosts), allow(dead_code))]
enum State {
    Off,
    Serving,
    /// Waiting for the embedded runtime and all its sessions to stop.
    Stopping,
    /// The host stopped, and why; the next ask starts it again.
    Stopped(String),
}

/// A viewer connected to the embedded host now, as the window shows it
/// (mytop-project/tracker#116).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watcher {
    /// The viewer's windowcast identity in hex: a paired handheld's `viewer`.
    pub viewer: String,
    /// Where it connected from.
    pub address: String,
    /// How long it has been connected, in seconds.
    pub for_secs: u64,
    /// How many of this computer's windows it watches now.
    pub windows: usize,
}

/// The embedded host, started on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamScope {
    GameWindows(Vec<String>),
    Desktop,
}

pub struct Streamer {
    generation: AtomicU64,
    state: Arc<Mutex<State>>,
    /// The serving host: its control (who is connected and what each
    /// watches), its windows, and the runtime it runs on, which a stream
    /// carried by the agent's tunnel uses too.
    #[cfg(hosts)]
    serving: Mutex<Option<Serving>>,
}

/// What the embedded host serves with, kept for a carried stream.
#[cfg(hosts)]
#[derive(Clone)]
struct Serving {
    control: Arc<windowcast_host::HostControl>,
    source: Arc<dyn windowcast_host::WindowSource>,
    runtime: tokio::runtime::Handle,
    stop: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

impl Default for Streamer {
    fn default() -> Self {
        Streamer::new()
    }
}

impl Streamer {
    pub fn new() -> Self {
        Streamer {
            generation: AtomicU64::new(0),
            state: Arc::new(Mutex::new(State::Off)),
            #[cfg(hosts)]
            serving: Mutex::new(None),
        }
    }

    /// Makes sure a windowcast host serves this computer's windows, starting
    /// it the first time. [`data_dir`] holds the identity and trusted list it
    /// shares with the agent.
    pub fn ensure(&self, data_dir: &Path) -> Result<Hosting, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*state, State::Serving) {
            return Ok(Hosting::Here);
        }
        if matches!(*state, State::Stopping) {
            return Err("Windowcast is still stopping after a permission change. Try again shortly.".into());
        }
        let hosting = match start(data_dir, Arc::clone(&self.state))? {
            Started::Here(_serving) => {
                #[cfg(hosts)]
                {
                    *self.serving.lock().unwrap_or_else(|e| e.into_inner()) = Some(_serving);
                }
                self.generation.fetch_add(1, Ordering::SeqCst);
                *state = State::Serving;
                Hosting::Here
            }
            Started::Elsewhere => Hosting::Elsewhere,
        };
        Ok(hosting)
    }

    /// Stops this embedded host and cancels all its sessions when permission
    /// changes. The library/save sync agent stays up. A new streaming request
    /// cannot restart the host until the old runtime has ended.
    pub fn stop(&self) {
        #[cfg(hosts)]
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*state, State::Serving) {
                if let Some(serving) = self.serving.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    // A carried session uses the same gate, even without the listener stop flag.
                    serving.control.set_stream_grants(Some(Default::default()));
                    *state = State::Stopping;
                    if let Some(stop) = serving.stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        let _ = stop.send(());
                    }
                }
            }
        }
    }

    /// A runtime-local epoch: an unexpectedly stopped or restarted host
    /// must never inherit grants from its predecessor.
    pub fn grant_generation(&self) -> Option<u64> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(*state, State::Serving).then(|| self.generation.load(Ordering::SeqCst))
    }

    /// Replace the entire in-memory grant map. No shared-trust mutation.
    /// Reject a stale runtime, malformed ID, or unsupported host.
    pub fn replace_grants(
        &self,
        generation: u64,
        scopes: &BTreeMap<String, StreamScope>,
        validator: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Result<(), String> {
        #[cfg(hosts)]
        {
            use windowcast_host::StreamGrant;
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(*state, State::Serving) || self.generation.load(Ordering::SeqCst) != generation {
                return Err("the streaming host changed".into());
            }
            let serving = self.serving.lock().unwrap_or_else(|e| e.into_inner());
            let serving = serving.as_ref().ok_or("the streaming host is not serving")?;
            let mut grants = std::collections::HashMap::new();
            for (viewer, scope) in scopes {
                if viewer.len() != 64 || !viewer.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("not a viewer id".into());
                }
                let id = windowcast_identity::PeerId::from_hex(viewer).map_err(|e| format!("not a viewer id ({e})"))?;
                let scope = match scope {
                    StreamScope::GameWindows(globs) => StreamGrant::GameWindows(globs.clone()),
                    StreamScope::Desktop => StreamGrant::Desktop,
                };
                grants.insert(id, scope);
            }
            serving.control.set_validated_stream_grants(grants, Arc::new(move |id| validator(&id.to_hex())));
            Ok(())
        }
        #[cfg(not(hosts))]
        {
            let _ = (generation, scopes, validator);
            Err(remote_play_unavailable().into())
        }
    }

    /// The viewers connected to the embedded host now; none while it does not
    /// serve here (another program on the port serves its own).
    pub fn watching(&self) -> Vec<Watcher> {
        #[cfg(hosts)]
        {
            if !matches!(*self.state.lock().unwrap_or_else(|e| e.into_inner()), State::Serving) {
                return Vec::new();
            }
            let Some(control) = self.serving.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| Arc::clone(&s.control)) else {
                return Vec::new();
            };
            let streams = control.streams();
            let mut out: Vec<Watcher> = control
                .clients()
                .into_iter()
                .map(|c| Watcher {
                    viewer: c.peer.to_hex(),
                    address: c.address.clone(),
                    for_secs: c.since.elapsed().as_secs(),
                    windows: streams.iter().filter(|s| s.peer == c.peer).count(),
                })
                .collect();
            out.sort_by_key(|w| std::cmp::Reverse(w.for_secs));
            out
        }
        #[cfg(not(hosts))]
        Vec::new()
    }

    /// Serves a handheld whose stream comes through the agent's own tunnel
    /// (mytop-project/tracker#113): windowcast's signaling on the tunnel's side
    /// link, its media on the tunnel's datagrams. `first` is what
    /// [`Carried::first_words`] read. Blocks until the session ends,
    /// so it runs on the tunnel session's own thread. Only this process's
    /// host can serve it: another program on windowcast's port has its own
    /// listener and no way in to the tunnel.
    #[cfg(hosts)]
    pub fn serve_carried(&self, generation: u64, viewer: &str, carried: Carried, first: Vec<u8>, address: String) -> Result<(), String> {
        let expected = windowcast_identity::PeerId::from_hex(viewer).map_err(|e| e.to_string())?;
        // Watch/launch already admitted this viewer. The carrier is not a
        // second way to start the host, and a late carrier cannot enter a
        // new runtime after a restart.
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*state, State::Serving) || generation != self.generation.load(Ordering::SeqCst) {
            return Err("the streaming host changed".into());
        }
        let Some(serving) = self.serving.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return Err("the streaming host is not serving".into());
        };
        drop(state);
        serving.runtime.block_on(carried::serve(carried, first, address, serving.control, serving.source, expected))
    }

    #[cfg(not(hosts))]
    pub fn serve_carried(
        &self,
        _generation: u64,
        _viewer: &str,
        _carried: Carried,
        _first: Vec<u8>,
        _address: String,
    ) -> Result<(), String> {
        Err(remote_play_unavailable().into())
    }

    /// In words, for the window and the log: whether it serves, and why it
    /// stopped when it did.
    pub fn status(&self) -> String {
        match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            State::Off if supported() => "not started: it starts when a handheld asks to watch a game".into(),
            State::Off => remote_play_unavailable().into(),
            State::Serving => format!("streaming host on port {PORT}"),
            State::Stopping => "streaming host stopping after a permission change".into(),
            State::Stopped(why) => format!("the streaming host stopped: {why}"),
        }
    }
}

/// What [`start`] found: its own host, with the control the window reads, or
/// another program already on the port.
enum Started {
    #[cfg(hosts)]
    Here(Serving),
    #[cfg(not(hosts))]
    #[allow(dead_code)]
    Here(()),
    #[cfg_attr(not(hosts), allow(dead_code))]
    Elsewhere,
}

/// This computer's windows, as windowcast's host captures them: games at
/// 60 frames a second, which the host steps down when the link is thin.
#[cfg(windows)]
fn window_source() -> Result<Arc<dyn windowcast_host::WindowSource>, String> {
    use windowcast_agent_windows::{Options, WindowsSource};

    // Captures and injected input are in physical pixels; a process that is
    // not DPI-aware gets a scaled view of a scaled monitor. A process whose
    // window already set it (the app) keeps what it set.
    // SAFETY: a plain Win32 call with a constant argument.
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    Ok(Arc::new(WindowsSource::new(Options { fps: 60, ..Options::default() })?))
}

/// The same on Linux: windowcast's seat source, which uses KWin's own
/// protocols under KDE Plasma and the wlroots ones under sway and its kin.
/// It needs the desktop session's Wayland socket, so an agent started
/// outside a signed-in desktop says why it cannot stream.
#[cfg(all(hosts, target_os = "linux"))]
fn window_source() -> Result<Arc<dyn windowcast_host::WindowSource>, String> {
    use windowcast_agent_linux::{Options, SeatSource};

    let source = SeatSource::new(Options { fps: 60, ..Options::default() })
        .map_err(|e| format!("could not reach this computer's desktop to stream it ({e})"))?;
    eprintln!("droidtop-agent: streaming through {}", source.compositor());
    Ok(Arc::new(source))
}

#[cfg(hosts)]
fn start(data_dir: &Path, state: Arc<Mutex<State>>) -> Result<Started, String> {
    use windowcast_host::{HostConfig, HostControl};

    let listener = match std::net::TcpListener::bind(("0.0.0.0", PORT)) {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Ok(Started::Elsewhere),
        Err(e) => return Err(format!("could not listen on port {PORT} ({e})")),
    };
    listener.set_nonblocking(true).map_err(|e| format!("could not listen on port {PORT} ({e})"))?;
    let source = window_source()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("windowcast-host")
        .build()
        .map_err(|e| format!("could not start the streaming host ({e})"))?;
    let config = HostConfig { listen: format!("0.0.0.0:{PORT}"), pairing: false, data_dir: data_dir.to_path_buf() };
    // The host's own control, kept so the window can show who is watching.
    let control = HostControl::open(&config).map_err(|e| format!("could not start the streaming host ({e})"))?;
    // Install deny-all before the listener starts accepting, regardless of
    // any Windowcast identities already pinned on disk for other purposes.
    control.set_stream_grants(Some(Default::default()));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let kept = Serving {
        control: Arc::clone(&control),
        source: Arc::clone(&source),
        runtime: runtime.handle().clone(),
        stop: Arc::new(Mutex::new(Some(stop))),
    };
    let serving = control;
    std::thread::Builder::new()
        .name("windowcast-host".into())
        .spawn(move || {
            let served = runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener)?;
                tokio::select! {
                    result = windowcast_host::serve_with(listener, serving, source) => result,
                    _ = stopped => Ok(()),
                }
            });
            // Drop the runtime before reporting Stopped; any tasks spawned
            // by serve_with are cancelled before the next host can start.
            drop(runtime);
            let why = match served {
                Ok(()) => "it ended".to_string(),
                Err(e) => e.to_string(),
            };
            eprintln!("droidtop-agent: the streaming host stopped: {why}");
            *state.lock().unwrap_or_else(|e| e.into_inner()) = State::Stopped(why);
        })
        .map_err(|e| format!("could not start the streaming host ({e})"))?;
    Ok(Started::Here(kept))
}

#[cfg(not(hosts))]
fn start(_data_dir: &Path, _state: Arc<Mutex<State>>) -> Result<Started, String> {
    Err(remote_play_unavailable().into())
}

// Where the host really starts, a unit test cannot start it.
#[cfg(all(test, not(hosts)))]
mod tests {
    use super::*;

    #[test]
    fn elsewhere_it_says_it_cannot_stream() {
        let s = Streamer::new();
        assert!(!supported());
        let why = remote_play_unavailable();
        assert_eq!(s.ensure(Path::new(".")).unwrap_err(), why);
        assert_eq!(s.status(), why);
        assert!(s.watching().is_empty());
    }
}
