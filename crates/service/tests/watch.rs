//! Watching a computer's whole desktop (docs/DESIGN.md section 22): who is
//! refused before anything starts. The stream itself needs a desktop to
//! capture, so these cases stop short of the host.

use std::fs;
use std::path::PathBuf;

use droidtop_agent_core::keys::DeviceKey;
use droidtop_agent_core::pairing::Kind;
use droidtop_agent_core::proto::{StreamAsk, Watch};
use droidtop_agent_core::server::Host;
use droidtop_agent_service::sharing::{self, Sharing};
use droidtop_agent_service::Agent;
use droidtop_agent_store::Dirs;

fn agent(name: &str) -> Agent {
    let root = std::env::temp_dir().join(format!("dta-watch-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let dirs = Dirs { config: root.join("config"), data: root.join("data"), computer: root.join("computer") };
    for d in [&dirs.config, &dirs.data, &dirs.computer] {
        fs::create_dir_all(d).unwrap();
    }
    let agent = Agent::open_in(dirs).unwrap();
    agent.store.settings.lock().unwrap().rendezvous = false;
    agent
}

fn ask() -> StreamAsk {
    StreamAsk { via: "windowcast".into(), viewer: DeviceKey::generate().peer_id().to_hex() }
}

fn config(agent: &Agent) -> PathBuf {
    agent.store.dirs.config.clone()
}

#[test]
fn a_handheld_that_may_not_start_games_may_not_watch_the_desktop() {
    let desk = agent("not-allowed");
    let handheld = DeviceKey::generate().peer_id();
    desk.store.add_device(handheld, "Pocket", Kind::Handheld).unwrap();
    assert_eq!(desk.watch(&handheld, &ask()), Watch::NotAllowed);
}

#[test]
fn a_handheld_that_may_watch_only_its_games_is_refused_the_desktop() {
    let desk = agent("games-only");
    let handheld = DeviceKey::generate().peer_id();
    desk.store.add_device(handheld, "Pocket", Kind::Handheld).unwrap();
    desk.store.settings.lock().unwrap().launch_devices.push(handheld.to_hex());
    desk.store.save_settings().unwrap();
    sharing::set(&config(&desk), &handheld.to_hex(), Sharing::Games).unwrap();
    assert_eq!(desk.watch(&handheld, &ask()), Watch::GamesOnly);
}
