//! Messages exchanged with the phone page, as JSON text frames.
//!
//! File contents travel as binary frames, and belong to the file named by the
//! latest [`FromPhone::File`] message.

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromPhone {
    /// Must be the first message. `pair` comes from the QR code, and `session`
    /// from an earlier [`ToPhone::Welcome`].
    Hello {
        pair: Option<String>,
        session: Option<String>,
        #[serde(default)]
        device: String,
    },
    Offer {
        files: Vec<OfferedFile>,
    },
    /// The binary frames that follow belong to this file.
    File {
        index: usize,
    },
    Cancel,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OfferedFile {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToPhone<'a> {
    Welcome {
        session: &'a str,
        pc: &'a str,
        resume: Option<Resume>,
    },
    /// The code or session is unknown, so the phone must scan again.
    Denied,
    Waiting,
    Accepted,
    Rejected,
    Cancelled,
    /// Also tells the phone that it may send more.
    Progress {
        index: usize,
        received: u64,
    },
    Saved {
        index: usize,
    },
    Completed,
    Failed {
        reason: &'a str,
    },
    /// Every file that the PC offers to this phone. Replaces earlier lists.
    Shared {
        files: Vec<SharedFile>,
    },
}

/// The phone downloads it from `/get/{key}/{name}`.
#[derive(Debug, Serialize)]
pub struct SharedFile {
    pub key: String,
    pub name: String,
    pub size: u64,
    /// Can also be opened at `/view/{key}/{name}`.
    pub image: bool,
    pub sent: bool,
}

/// Where an interrupted transfer stands after a reconnect.
#[derive(Debug, Serialize)]
pub struct Resume {
    pub accepted: bool,
    /// Bytes already safely received, per file.
    pub received: Vec<u64>,
    pub saved: Vec<bool>,
}
