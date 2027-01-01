//! The agent's host as libonii-sync asks it (mytop-project/tracker#1041, S4): each question the library's server has
//! while it serves a handheld arrives as `host.<question>` with JSON parameters, and is answered from the agent's own
//! host ([`crate::host`]) in the shape abi/onii-sync.methods gives it. A question the agent has no answer of its own
//! for (`host.managed_save`, and any a newer library adds) answers [`Answer::Default`], so the library's default
//! applies, as sync-core's did.

use std::ops::Deref;
use std::path::PathBuf;

use droidtop_agent_core::apps::{AppOffer, Outcome};
use droidtop_agent_core::context::{AdapterOffer, RecordChange, Records};
use droidtop_agent_core::copy::CopyFile;
use droidtop_agent_core::gamecopy::GameSource;
use droidtop_agent_core::keys::PeerId;
use droidtop_agent_core::library::Change;
use droidtop_agent_core::proto::{Announcements, GameRef, StreamAsk};
use droidtop_agent_core::server::Host;
use onii_sync_rs::Answer;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::Agent;

/// The agent (an `Arc<Agent>`, or a `&'static Agent`), registered with the library as the host of its server or of
/// one connection it serves.
pub struct AgentHost<A>(pub A);

/// A question's parameter, or why it could not be read.
fn arg<T: DeserializeOwned>(p: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(p.get(key).cloned().unwrap_or(Value::Null)).map_err(|e| format!("the library's {key} was not understood ({e})"))
}

fn peer(p: &Value) -> Result<PeerId, String> {
    let text: String = arg(p, "peer")?;
    PeerId::from_hex(&text).map_err(|_| format!("{text:?} is not a device id"))
}

/// A value, or the words to report instead.
fn either<T: serde::Serialize>(answer: Result<T, String>) -> Answer {
    match answer {
        Ok(v) => Answer::Value(json!(v)),
        Err(message) => Answer::Refuse(message),
    }
}

fn done() -> Answer {
    Answer::Value(Value::Null)
}

impl<A: Deref<Target = Agent> + Send + Sync + 'static> onii_sync_rs::Host for AgentHost<A> {
    fn answer(&self, question: &str, p: Value) -> Answer {
        match answer(&self.0, question, &p) {
            Ok(answer) => answer,
            Err(message) => Answer::Refuse(message),
        }
    }
}

fn answer(a: &Agent, question: &str, p: &Value) -> Result<Answer, String> {
    Ok(match question {
        "host.name" => Answer::Value(json!(a.name())),
        "host.endpoints" => Answer::Value(json!(a.endpoints())),
        "host.disco_id" => Answer::Value(json!(a.disco_id())),
        "host.hello" => {
            let disco: Option<String> = arg(p, "disco")?;
            a.hello(&peer(p)?, disco.as_deref());
            done()
        }
        "host.extra_features" => Answer::Value(json!(a.extra_features())),
        "host.offers" => Answer::Value(json!(a.offers(&peer(p)?))),
        "host.syncs_contexts" => Answer::Value(json!(a.syncs_contexts(&peer(p)?))),
        "host.saves" => {
            let game: GameRef = arg(p, "game")?;
            Answer::Value(json!(a.saves(&game).map(|(spec, roots)| json!({ "spec": spec, "roots": roots }))))
        }
        "host.save_file_policy" => {
            let game: GameRef = arg(p, "game")?;
            Answer::Value(json!(a.save_file_policy(&game).map(|f| json!({ "name": f.name, "max_bytes": f.max_bytes }))))
        }
        "host.archive_dir" => Answer::Value(json!(a.archive_dir(&arg::<GameRef>(p, "game")?))),
        "host.game_folder" => {
            let game: GameRef = arg(p, "game")?;
            Answer::Value(json!(a.game_folder(&game).map(|(path, version)| json!({ "path": path, "version": version }))))
        }
        "host.game_source" => {
            let game: GameRef = arg(p, "game")?;
            Answer::Value(match a.game_source(&game) {
                Some(GameSource::Folder { path, version }) => json!({ "kind": "folder", "path": path, "version": version }),
                Some(GameSource::SingleFile { path, version }) => json!({ "kind": "single_file", "path": path, "version": version }),
                None => Value::Null,
            })
        }
        "host.game_inbox" => either(a.game_inbox()),
        "host.game_inbox_for" => either(a.game_inbox_for(&arg::<GameRef>(p, "game")?)),
        "host.game_arrived" => {
            let (game, folder): (GameRef, PathBuf) = (arg(p, "game")?, arg(p, "folder")?);
            a.game_arrived(&game, &folder);
            done()
        }
        "host.saves_synced" => {
            let game: GameRef = arg(p, "game")?;
            a.saves_synced(&peer(p)?, &game, arg(p, "sent")?, arg(p, "received")?, arg(p, "removed")?);
            done()
        }
        "host.announce" => {
            let theirs: Announcements = arg(p, "theirs")?;
            either(a.announce(&peer(p)?, theirs).map_err(|e| e.to_string()))
        }
        "host.launch_game" => {
            let (game, stream): (GameRef, Option<StreamAsk>) = (arg(p, "game")?, arg(p, "stream")?);
            Answer::Value(json!(a.launch_game(&peer(p)?, &game, stream.as_ref())))
        }
        "host.watch" => {
            let stream: StreamAsk = arg(p, "stream")?;
            Answer::Value(json!(a.watch(&peer(p)?, &stream)))
        }
        "host.app_offered" => either(a.app_offered(&peer(p)?, arg::<AppOffer>(p, "offer")?)),
        "host.app_offer_state" => {
            let id: String = arg(p, "id")?;
            Answer::Value(json!(a.app_offer_state(&peer(p)?, &id).map(|(state, offer)| json!({ "state": state, "offer": offer }))))
        }
        "host.app_withdrawn" => {
            a.app_withdrawn(&peer(p)?, &arg::<String>(p, "id")?);
            done()
        }
        "host.app_staging" => either(a.app_staging(&peer(p)?)),
        "host.app_arrived" => {
            let (offer, folder): (AppOffer, PathBuf) = (arg(p, "offer")?, arg(p, "folder")?);
            Answer::Value(json!(a.app_arrived(&peer(p)?, &offer, &folder)))
        }
        "host.apps_for" => Answer::Value(json!(a.apps_for(&peer(p)?))),
        "host.app_source" => {
            let id: String = arg(p, "id")?;
            Answer::Value(json!(a.app_source(&peer(p)?, &id).map(|(offer, folder)| json!({ "offer": offer, "folder": folder }))))
        }
        "host.app_done" => {
            let (id, outcome): (String, Outcome) = (arg(p, "id")?, arg(p, "outcome")?);
            a.app_done(&peer(p)?, &id, outcome);
            done()
        }
        "host.library_pull" => {
            let since: u64 = arg(p, "since")?;
            either(
                a.library_pull(&peer(p)?, since).map(|(changes, seq)| json!({ "changes": changes, "seq": seq })).map_err(|e| e.to_string()),
            )
        }
        "host.library_push" => {
            let changes: Vec<Change> = arg(p, "changes")?;
            either(a.library_push(&peer(p)?, changes).map(|()| json!({})).map_err(|e| e.to_string()))
        }
        "host.context_pull" => {
            let (context, offer): (String, Option<AdapterOffer>) = (arg(p, "context")?, arg(p, "offer")?);
            either(a.context_pull(&context, offer.as_ref()).map_err(|e| e.to_string()))
        }
        "host.context_push" => {
            let (context, changes): (String, Vec<RecordChange>) = (arg(p, "context")?, arg(p, "changes")?);
            either(a.context_push(&context, changes).map(|wait| json!({ "wait": wait })).map_err(|e| e.to_string()))
        }
        "host.context_copy" => either(a.context_copy(&arg::<String>(p, "context")?).map_err(|e| e.to_string())),
        "host.context_copy_put" => {
            let context: String = arg(p, "context")?;
            let (base, records, files): (u64, Records, Vec<CopyFile>) = (arg(p, "base_generation")?, arg(p, "records")?, arg(p, "files")?);
            either(
                a.context_copy_put(&context, base, records, files)
                    .map(|(generation, wait)| json!({ "generation": generation, "wait": wait }))
                    .map_err(|e| e.to_string()),
            )
        }
        _ => Answer::Default,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_that_are_missing_or_of_another_shape_are_refused_in_words() {
        assert!(arg::<u64>(&json!({ "since": "soon" }), "since").is_err());
        assert!(arg::<u64>(&json!({}), "since").is_err());
        assert_eq!(arg::<Option<String>>(&json!({}), "disco"), Ok(None));
        assert!(peer(&json!({ "peer": "not a device" })).is_err());
    }
}
