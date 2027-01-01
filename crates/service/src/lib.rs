//! The running droidtop agent on a computer: what serves paired handhelds.
//! The command line (`droidtop-agent`), the window (`droidtop-agent-app`)
//! and a desktop manager that is this computer's agent (Pythia, through
//! `droidtop-agent-python`) are thin hosts over it (docs/DESIGN.md section 13).

mod agent;
pub mod apps;
pub mod autostart;
mod console_saves;
pub mod events;
pub mod host;
pub mod host_answer;
pub mod launch;
pub mod manager;
pub mod periodic;
pub mod relay;
pub mod remote;
pub mod rendezvous;
pub mod secure_screen;
pub mod serve;
pub mod share;
pub mod sharing;
mod stream_policy;
pub mod syncthing;
#[cfg(feature = "webdav")]
pub mod webdav;

pub use agent::{scan_options, Agent, SavePlan};

/// This agent's store, opened in libonii-sync over the same folders (mytop-project/tracker#1041): what the library's
/// server and methods work on. The library's copy and the agent's keep current with the files the same way two copies
/// of the agent do.
pub fn library_store(agent: &Agent) -> onii_sync_rs::Result<onii_sync_rs::Store> {
    let dirs = &agent.store.dirs;
    onii_sync_rs::Store::open_in(&onii_sync_rs::Dirs {
        config: dirs.config.clone(),
        data: dirs.data.clone(),
        computer: dirs.computer.clone(),
    })
}

/// The message a program shows instead of starting when a shared library it links is missing or too old
/// (mytop-project/tracker#1035, 7.4): libonii-windowcast or libonii-sync. None when both are new enough.
pub fn library_problem(program: &str) -> Option<String> {
    onii_windowcast_rs::library_problem(program).or_else(|| onii_sync_rs::library_problem(program))
}
