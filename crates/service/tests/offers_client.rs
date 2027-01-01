//! The side that receives an offer (docs/DESIGN.md section 20), between two
//! real agents paired as computers over loopback: what the other one offers
//! is all this one sees, a game it accepts is copied into its own game
//! folder and recorded, and asking it to play one gets its own answer.

use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;

use droidtop_agent_core::channel::Channel;
use droidtop_agent_core::keys::DeviceKey;
use droidtop_agent_core::library::{Install, ScannedGame};
use droidtop_agent_core::pairing::Kind;
use droidtop_agent_core::proto::{GameRef, Launch, Request, Response, StreamAsk, Watch};
use droidtop_agent_service::host_answer::AgentHost;
use droidtop_agent_service::Agent;
use droidtop_agent_store::Dirs;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dta-offers-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn agent(name: &str, games: &std::path::Path) -> &'static Agent {
    let root = temp(name);
    let dirs = Dirs { config: root.join("config"), data: root.join("data"), computer: root.join("computer") };
    for d in [&dirs.config, &dirs.data, &dirs.computer] {
        fs::create_dir_all(d).unwrap();
    }
    let agent: &'static Agent = Box::leak(Box::new(Agent::open_in(dirs).unwrap()));
    {
        let mut s = agent.store.settings.lock().unwrap();
        s.name = Some(name.into());
        s.game_folders = vec![games.to_path_buf()];
        s.rendezvous = false;
    }
    agent.store.save_settings().unwrap();
    agent
}

/// Serves [`host`] on loopback, answering only the devices it trusts: each connection served by libonii-sync with the
/// agent's host answering the library's questions (mytop-project/tracker#1041), as the running agent does.
fn serve_on_loopback(host: &'static Agent) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let answers = onii_sync_rs::HostHandle::new(AgentHost(host)).unwrap();
                let _ = onii_sync_rs::serve(&host.lib, &answers, stream);
            });
        }
    });
    at
}

#[test]
fn a_computer_browses_accepts_and_asks_to_play_only_what_it_is_offered() {
    let desk_games = temp("desk-games");
    fs::create_dir_all(desk_games.join("Moonlit Harbor v1.0/data")).unwrap();
    fs::write(desk_games.join("Moonlit Harbor v1.0/MoonlitHarbor.exe"), b"MZ moonlit").unwrap();
    fs::write(desk_games.join("Moonlit Harbor v1.0/data/script.bin"), vec![7u8; 300_000]).unwrap();
    let lap_games = temp("lap-games");
    let (desk, lap) = (agent("Desk", &desk_games), agent("Lap", &lap_games));
    desk.store.add_device(lap.store.peer_id(), "Lap", Kind::Computer).unwrap();
    lap.store.add_device(desk.store.peer_id(), "Desk", Kind::Computer).unwrap();
    desk.rescan();
    // A handheld's game Desk knows of, which Desk never offers another computer.
    let handheld = DeviceKey::generate().peer_id();
    desk.store.edit_library(|lib| {
        let only_there = ScannedGame {
            key: "steam:440".into(),
            title: "Team Fortress 2".into(),
            platform: Some("pc".into()),
            install: Install { installed: true, ..Install::default() },
        };
        (lib.update_device(&handheld, "Pocket", vec![only_there]), true)
    });
    let at = serve_on_loopback(desk);
    lap.store.seen(&desk.store.peer_id(), Some(at));
    let desk_id = desk.store.peer_id();

    // Nothing is offered to a computer until the person offers it.
    let seen = lap.browse(&desk_id).unwrap();
    assert_eq!(seen.name, "Desk");
    assert!(!seen.offered.library && !seen.offered.saves && seen.offered.launch);
    assert!(seen.games.is_empty());
    let game = GameRef { key: "title:moonlit harbor".into(), title: "Moonlit Harbor".into() };
    assert!(lap.accept(&desk_id, &game, &mut |_, _| {}).unwrap_err().contains("does not offer its library"));

    // Desk offers Lap its library: Lap sees Desk's own game, not the handheld's.
    desk.store.set_offer(&lap.store.peer_id().to_hex(), Some(true), None);
    desk.store.save_settings().unwrap();
    let seen = lap.browse(&desk_id).unwrap();
    assert!(seen.offered.library && !seen.offered.saves);
    let titles: Vec<&str> = seen.games.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(titles, ["Moonlit Harbor"], "{:?}", seen.games);
    assert_eq!(seen.games[0].version.as_deref(), Some("1.0"));
    let game = GameRef { key: seen.games[0].key.clone(), title: seen.games[0].title.clone() };

    // Accepting copies it into Lap's game folder under Desk's own folder name, and records it.
    let mut last = (0, 0);
    let accepted = lap.accept(&desk_id, &game, &mut |done, total| last = (done, total)).unwrap();
    assert_eq!(accepted.folder, lap_games.join("Moonlit Harbor v1.0"));
    assert_eq!(fs::read(lap_games.join("Moonlit Harbor v1.0/MoonlitHarbor.exe")).unwrap(), b"MZ moonlit");
    assert_eq!(fs::read(lap_games.join("Moonlit Harbor v1.0/data/script.bin")).unwrap().len(), 300_000);
    assert_eq!(last.0, last.1);
    assert!(!accepted.keep_in_step, "keeping in step is off until the person turns it on");
    assert_eq!(lap.accepted(), std::slice::from_ref(&accepted));
    assert!(lap.browse(&desk_id).unwrap().games[0].accepted);
    // Accepted again, it lands beside the first copy, never on it.
    let again = lap.accept(&desk_id, &game, &mut |_, _| {}).unwrap();
    assert_eq!(again.folder, lap_games.join("Moonlit Harbor v1.0 (2)"));
    lap.set_keep_in_step(&accepted.folder, true).unwrap();
    assert!(lap.accepted().iter().any(|a| a.folder == accepted.folder && a.keep_in_step));

    // A missing selected removable drive is a refusal, never a copy to the
    // next configured folder or a manufactured directory beneath the mount.
    let disconnected = temp("missing-game-drive");
    fs::remove_dir(&disconnected).unwrap();
    let second = temp("other-game-drive");
    lap.store.settings.lock().unwrap().game_folders = vec![disconnected.clone(), second.clone()];
    lap.store.save_settings().unwrap();
    let refusal = lap.accept(&desk_id, &game, &mut |_, _| {}).unwrap_err();
    assert!(refusal.contains("selected game folder is not available"));
    assert!(!disconnected.exists() && fs::read_dir(&second).unwrap().next().is_none());
    // The host-side receiving path must obey the same rule.
    use droidtop_agent_core::server::Host;
    assert!(Host::game_inbox(lap).unwrap_err().contains("selected game folder is not available"));

    // Playing it there is Desk's own switch, off until allowed.
    assert_eq!(lap.play_on(&desk_id, &game).unwrap(), Launch::NotAllowed);

    // A device that is not paired is not reached.
    let stranger = DeviceKey::generate().peer_id();
    assert!(lap.browse(&stranger).unwrap_err().contains("not paired"));
}

#[test]
fn a_rom_copies_only_the_requested_file_to_the_selected_console() {
    let desk_games = temp("rom-desk-games");
    let library = temp("rom-library");
    let snes = library.join("snes");
    fs::create_dir_all(&snes).unwrap();
    fs::write(snes.join("Selected.sfc"), b"selected fixture").unwrap();
    fs::write(snes.join("Sibling.sfc"), b"unrelated fixture").unwrap();
    fs::write(snes.join("Selected.srm"), b"disposable save fixture").unwrap();
    let desk = agent("ROM-Desk", &desk_games);
    let lap_games = temp("rom-lap-games");
    let lap_roms = temp("rom-lap-roms");
    let lap_console = lap_roms.join("snes");
    fs::create_dir(&lap_console).unwrap();
    let lap = agent("ROM-Lap", &lap_games);
    lap.store.settings.lock().unwrap().rom_folders = vec![lap_roms.clone()];
    lap.store.save_settings().unwrap();
    desk.store.add_device(lap.store.peer_id(), "ROM-Lap", Kind::Computer).unwrap();
    lap.store.add_device(desk.store.peer_id(), "ROM-Desk", Kind::Computer).unwrap();
    desk.store.set_offer(&lap.store.peer_id().to_hex(), Some(true), None);
    desk.store.save_settings().unwrap();
    desk.store.settings.lock().unwrap().rom_folders = vec![library.clone()];
    desk.store.save_settings().unwrap();
    desk.rescan();
    let key = DeviceKey::generate();
    let peer = key.peer_id();
    desk.store.add_device(peer, "Pocket", Kind::Computer).unwrap();
    desk.store.set_offer(&peer.to_hex(), Some(true), None);
    desk.store.save_settings().unwrap();
    let game = GameRef { key: "rom:snes/selected".into(), title: "Selected".into() };
    let scan = desk.fresh_scan(300);
    let found = scan.find(&game.key).expect("real ROM fixture must scan");
    assert_eq!(found.base.as_deref(), Some(snes.as_path()));

    let at = serve_on_loopback(desk);
    lap.store.seen(&desk.store.peer_id(), Some(at.clone()));
    let stream = std::net::TcpStream::connect(at).unwrap();
    let mut ch = Channel::connect(stream, &key, &desk.store.peer_id()).unwrap();
    ch.send_json(&Request::GameFiles { game: game.clone() }).unwrap();
    match ch.recv_json::<Response>().unwrap() {
        Response::GameFiles { folder } => {
            assert_eq!(folder.files.len(), 1);
            assert_eq!(folder.files[0].path, "Selected.sfc");
        }
        other => panic!("expected exact ROM manifest, got {other:?}"),
    }
    for request in [
        Request::GameFileGet { game: game.clone(), path: "Sibling.sfc".into(), offset: 0 },
        Request::GameFileGet { game: game.clone(), path: "Selected.srm".into(), offset: 0 },
        // A forged key with the matching title must not bypass the restriction.
        Request::GameFiles { game: GameRef { key: "title:selected".into(), title: "Selected".into() } },
    ] {
        ch.send_json(&request).unwrap();
        assert!(matches!(ch.recv_json::<Response>().unwrap(), Response::Error { .. }));
    }

    let copied = lap.accept(&desk.store.peer_id(), &game, &mut |_, _| {}).unwrap();
    assert_eq!(copied.folder, lap_console.join("Selected"));
    assert_eq!(fs::read(copied.folder.join("Selected.sfc")).unwrap(), b"selected fixture");
    assert_eq!(fs::read_dir(&copied.folder).unwrap().count(), 1);
    assert!(fs::read_dir(&lap_games).unwrap().next().is_none());
    assert!(lap.accept(&desk.store.peer_id(), &game, &mut |_, _| {}).unwrap_err().contains("already exists"));
    assert_eq!(fs::read_dir(&lap_console).unwrap().count(), 1);
    use droidtop_agent_core::server::Host;
    assert_eq!(Host::game_inbox_for(lap, &game).unwrap(), lap_console);

    // Creating another ROM with the same canonical normalized ID must not
    // silently substitute one of the two source files.
    fs::create_dir(snes.join("duplicates")).unwrap();
    fs::write(snes.join("duplicates/Selected.sfc"), b"ambiguous different fixture").unwrap();
    desk.rescan();
    assert!(Host::game_source(desk, &game).is_none());
    assert!(lap.accept(&desk.store.peer_id(), &game, &mut |_, _| {}).is_err());

    let missing = temp("missing-rom-drive");
    fs::remove_dir(&missing).unwrap();
    lap.store.settings.lock().unwrap().rom_folders = vec![missing.clone(), lap_roms.clone()];
    lap.store.save_settings().unwrap();
    assert!(Host::game_inbox_for(lap, &game).unwrap_err().contains("selected console folder is not available"));
    assert!(!missing.exists());
}

/// Even an authenticated, already connected handheld must be separately allowed
/// to watch. The decision follows current consent on every typed Watch request.
#[test]
fn desktop_watch_uses_current_permissions_over_an_authenticated_loopback_channel() {
    let games = temp("watch-games");
    let desk = agent("Watch-Desk", &games);
    let device = DeviceKey::generate();
    let peer = device.peer_id();
    let viewer = DeviceKey::generate().peer_id();
    desk.store.add_device(peer, "Pocket", Kind::Handheld).unwrap();
    let at = serve_on_loopback(desk);
    let stream = std::net::TcpStream::connect(at).unwrap();
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
    let mut ch = Channel::connect(stream, &device, &desk.store.peer_id()).unwrap();
    let mut ask = |via: &str| {
        ch.send_json(&Request::Watch { stream: StreamAsk { via: via.into(), viewer: viewer.to_hex() } }).unwrap();
        match ch.recv_json::<Response>().unwrap() {
            Response::Watch { outcome } => outcome,
            other => panic!("expected a typed Watch response, got {other:?}"),
        }
    };
    assert_eq!(ask("windowcast"), Watch::NotAllowed);
    desk.store.settings.lock().unwrap().launch_devices.push(peer.to_hex());
    desk.store.save_settings().unwrap();
    droidtop_agent_service::sharing::set(&desk.store.dirs.config, &peer.to_hex(), droidtop_agent_service::sharing::Sharing::Games).unwrap();
    assert_eq!(ask("windowcast"), Watch::GamesOnly);
    droidtop_agent_service::sharing::set(&desk.store.dirs.config, &peer.to_hex(), droidtop_agent_service::sharing::Sharing::All).unwrap();
    assert_eq!(ask("windowcast"), Watch::NotAllowed);
    desk.set_desktop_watch(&peer, true).unwrap();
    // This exercises the real route without opening the streaming listener
    // or any real desktop. The accepted protocol never guesses a transport.
    assert!(matches!(ask("wrong-transport"), Watch::Failed { message } if message.contains("windowcast only")));
    assert!(desk.store.devices_now().iter().all(|d| d.viewer.is_none()));
    desk.set_desktop_watch(&peer, false).unwrap();
    assert_eq!(ask("windowcast"), Watch::NotAllowed);
    desk.set_desktop_watch(&peer, true).unwrap();
    desk.store.settings.lock().unwrap().launch_devices.clear();
    desk.store.save_settings().unwrap();
    assert_eq!(ask("windowcast"), Watch::NotAllowed);
    ch.send_json(&Request::Bye).unwrap();
}
