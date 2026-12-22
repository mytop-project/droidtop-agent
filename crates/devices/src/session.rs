//! The one pairing session the Devices page shows at a time, as the `Session` property carries it.

use std::collections::HashMap;

use zbus::zvariant::{OwnedValue, Value};

use crate::{Entry, NearbyDevice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Picking: nearby devices, "Show a code", or typing another device's address and code.
    Choose,
    /// Showing an invitation (address, code, QR text) until a device uses it.
    Invite,
    /// Both screens show the same comparison code; waiting for this person's answer.
    Compare,
    /// Working: connecting, or waiting for the other screen's answer.
    Progress,
    Ended,
    Success,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Choose => "choose",
            Step::Invite => "invite",
            Step::Compare => "compare",
            Step::Progress => "progress",
            Step::Ended => "ended",
            Step::Success => "success",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Expired,
    Cancelled,
    Rejected,
    Mismatch,
    Failed,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Expired => "expired",
            EndReason::Cancelled => "cancelled",
            EndReason::Rejected => "rejected",
            EndReason::Mismatch => "mismatch",
            EndReason::Failed => "failed",
        }
    }

    /// The reason a pairing call's error text stands for.
    pub fn from_error(message: &str) -> EndReason {
        let m = message.to_lowercase();
        if m.contains("stopped") || m.contains("cancel") {
            EndReason::Cancelled
        } else if m.contains("in time") || m.contains("expired") || m.contains("timed out") {
            EndReason::Expired
        } else if m.contains("not the same") || m.contains("did not match") || m.contains("mismatch") {
            EndReason::Mismatch
        } else if m.contains("rejected") || m.contains("declined") {
            EndReason::Rejected
        } else {
            EndReason::Failed
        }
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub step: Step,
    pub address: String,
    pub code: String,
    pub qr: String,
    pub expires: u64,
    pub peer: Option<NearbyDevice>,
    pub comparison: String,
    pub message: String,
    pub end: Option<EndReason>,
}

impl Session {
    pub fn new(id: String) -> Session {
        Session {
            id,
            step: Step::Choose,
            address: String::new(),
            code: String::new(),
            qr: String::new(),
            expires: 0,
            peer: None,
            comparison: String::new(),
            message: String::new(),
            end: None,
        }
    }

    pub fn finished(&self) -> bool {
        matches!(self.step, Step::Ended | Step::Success)
    }

    /// Clears the secrets (code, QR text, comparison code) and records how it ended.
    pub fn end(&mut self, reason: EndReason, message: &str) {
        self.step = Step::Ended;
        self.end = Some(reason);
        self.message = message.to_string();
        self.clear_secrets();
    }

    pub fn succeed(&mut self, name: &str) {
        self.step = Step::Success;
        self.message = name.to_string();
        self.clear_secrets();
    }

    fn clear_secrets(&mut self) {
        self.code.clear();
        self.qr.clear();
        self.comparison.clear();
        self.address.clear();
    }

    pub fn to_entry(&self) -> Entry {
        let mut m: Entry = HashMap::new();
        let mut put = |k: &str, v: Value<'_>| {
            if let Ok(v) = v.try_to_owned() {
                m.insert(k.to_string(), v);
            }
        };
        put("id", Value::from(self.id.as_str()));
        put("step", Value::from(self.step.as_str()));
        put("address", Value::from(self.address.as_str()));
        put("code", Value::from(self.code.as_str()));
        put("qr", Value::from(self.qr.as_str()));
        put("expires", Value::from(self.expires));
        put("comparison", Value::from(self.comparison.as_str()));
        put("message", Value::from(self.message.as_str()));
        put("end", Value::from(self.end.map(|e| e.as_str()).unwrap_or("")));
        if let Some(p) = &self.peer {
            let peer = nearby_entry(p);
            if let Ok(v) = OwnedValue::try_from(Value::from(peer)) {
                m.insert("peer".into(), v);
            }
        }
        m
    }
}

pub(crate) fn nearby_entry(p: &NearbyDevice) -> HashMap<String, Value<'static>> {
    let mut m = HashMap::new();
    m.insert("id".to_string(), Value::from(p.id.clone()));
    m.insert("name".to_string(), Value::from(p.name.clone()));
    m.insert("kind".to_string(), Value::from(p.kind.as_str()));
    m.insert("protocol".to_string(), Value::from("rainbow"));
    m
}
