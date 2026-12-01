use std::io;
use std::net::SocketAddr;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use windowcast_agent_linux::{GrantedWindowSource, Options};
use windowcast_host::{command::NoCommands, HostConfig, HostControl, WindowSource};
use windowcast_identity::{HOST_IDENTITY_FILE, HOST_TRUST_FILE};

pub const USAGE: &str = "droidtop-agent share-granted-window --listen ADDRESS:PORT --state DIRECTORY";

pub fn run(args: &[String]) -> Result<(), String> {
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("{USAGE}");
        println!("Share the window granted by the compositor with previously trusted devices.");
        println!("Use a specific local IP address and a nonzero port, and an absolute host state directory.");
        return Ok(());
    }
    let [listen_flag, address, state_flag, directory] = args else { return Err(USAGE.into()) };
    if listen_flag != "--listen" || state_flag != "--state" {
        return Err(USAGE.into());
    }
    let address: SocketAddr = address.parse().map_err(|_| "Specify an IP address and port")?;
    if address.ip().is_unspecified() || address.port() == 0 {
        return Err("Choose a specific local listen address and a nonzero port".into());
    }
    let data_dir = PathBuf::from(directory);
    if !data_dir.is_absolute() {
        return Err("Specify an absolute Windowcast state directory".into());
    }
    if !data_dir.is_dir() {
        return Err("The Windowcast state directory is missing or inaccessible".into());
    }
    for name in [HOST_IDENTITY_FILE, HOST_TRUST_FILE] {
        if !data_dir.join(name).is_file() {
            return Err(format!("The Windowcast state directory is missing a usable {name} file"));
        }
    }
    let socket = inherited_grant()?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|error| error.to_string())?;
    runtime.block_on(async move {
        let config = HostConfig { listen: address.to_string(), pairing: false, data_dir };
        let control = HostControl::open(&config).map_err(|error| error.to_string())?;
        if control.trusted().await.is_empty() {
            return Err("The Windowcast host has no previously trusted devices".into());
        }
        control.set_command_authorizer(Arc::new(NoCommands));
        let listener = tokio::net::TcpListener::bind(address).await.map_err(|error| match error.kind() {
            io::ErrorKind::AddrInUse => format!("Window sharing address {address} is already in use. Choose another port."),
            io::ErrorKind::AddrNotAvailable => {
                format!("Window sharing address {address} is unavailable. Choose an IP address assigned to this computer.")
            }
            _ => format!("Could not listen for window sharing on {address}: {error}"),
        })?;
        let source = Arc::new(GrantedWindowSource::from_socket(socket, Options::default())?);
        if source.list_windows().is_empty() {
            eprintln!("Window sharing ended before the listener was ready.");
            return Ok(());
        }
        eprintln!("Window sharing is ready for trusted devices on {address}.");
        let watched_source = Arc::clone(&source);
        let grant_ended = async move {
            let mut poll = tokio::time::interval(Duration::from_millis(250));
            loop {
                poll.tick().await;
                if watched_source.list_windows().is_empty() {
                    break;
                }
            }
        };
        tokio::select! {
            result = windowcast_host::serve_with(listener, control, source) => result.map_err(|error| error.to_string()),
            () = grant_ended => {
                eprintln!("Window sharing stopped because the compositor grant ended.");
                Ok(())
            },
        }
    })
}

fn inherited_grant() -> Result<UnixStream, String> {
    let fd = std::env::var("WAYLAND_SOCKET")
        .ok()
        .and_then(|value| value.parse::<RawFd>().ok())
        .filter(|fd| *fd >= 3)
        .ok_or("A compositor-granted WAYLAND_SOCKET is required")?;
    // SAFETY: fcntl validates the inherited descriptor and returns a new owned descriptor.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(format!("Could not open the inherited Wayland descriptor: {}", io::Error::last_os_error()));
    }
    // SAFETY: this process owns the freshly duplicated descriptor.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(duplicate) });
    let mut socket_type: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&socket_type) as libc::socklen_t;
    // SAFETY: getsockopt writes at most the declared length to a live integer.
    let status = unsafe {
        libc::getsockopt(duplicate, libc::SOL_SOCKET, libc::SO_TYPE, (&mut socket_type as *mut libc::c_int).cast(), &mut len)
    };
    if status != 0 || socket_type != libc::SOCK_STREAM || socket.peer_addr().is_err() {
        return Err("The compositor grant must be a connected Unix stream socket".into());
    }
    // SAFETY: this dedicated process has adopted the inherited grant through the
    // duplicate and does not use the original descriptor again.
    unsafe { libc::close(fd) };
    Ok(socket)
}
