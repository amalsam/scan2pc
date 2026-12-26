//! Pairing, sessions and transfers: the state shared by the window and the link.
//!
//! The window reads [`TransferView`]s and answers requests. Each phone
//! connection watches its transfer's [`Phase`] and reacts, whoever changed it.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tokio::sync::watch;

use crate::{
    download,
    protocol::{OfferedFile, Resume, SharedFile},
    secret::Secret,
    storage::{FileName, PartFile},
};

const PAIR_CODE_LIFETIME: Duration = Duration::from_mins(10);
const ANSWER_TIMEOUT: Duration = Duration::from_mins(2);
const STALLED_TIMEOUT: Duration = Duration::from_mins(10);
const SESSION_LIFETIME: Duration = Duration::from_hours(12);
const MAX_FILES: usize = 1000;
const MAX_HISTORY: usize = 50;
const MAX_DEVICE_CHARS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransferId(u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the person at the PC to answer.
    Pending,
    Receiving,
    Completed,
    Rejected,
    Cancelled,
    Failed(String),
}

impl Phase {
    #[must_use]
    pub const fn is_over(&self) -> bool {
        !matches!(self, Self::Pending | Self::Receiving)
    }
}

/// What the window shows about a transfer.
#[derive(Debug, Clone)]
pub struct TransferView {
    pub id: TransferId,
    pub device: String,
    pub files: Vec<(FileName, u64)>,
    pub received: u64,
    pub total: u64,
    pub phase: Phase,
}

/// How far a file is on its way to the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareState {
    /// The phone shows it, and nobody has saved it yet.
    Waiting,
    Sending {
        sent: u64,
    },
    Sent,
}

/// What the window shows about a file for the phone.
#[derive(Debug, Clone)]
pub struct ShareView {
    pub id: TransferId,
    pub device: String,
    pub name: String,
    pub size: u64,
    pub state: ShareState,
}

/// A phone that files can be sent to.
#[derive(Clone)]
pub struct Recipient {
    pub label: String,
    session: Arc<Session>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OfferError {
    #[error("choose at least one file")]
    Empty,
    #[error("send at most {MAX_FILES} files at a time")]
    TooMany,
    #[error("those files are too large")]
    TooLarge,
}

/// A paired phone. It outlives its connections, so that a phone that locks its
/// screen can pick up where it stopped.
pub struct Session {
    key: Secret,
    /// Newer sessions have higher numbers.
    number: u64,
    device: String,
    pub(crate) shares_changed: watch::Sender<()>,
    newest_connection: watch::Sender<()>,
    /// Held by the phone's current connection.
    pub(crate) incoming: tokio::sync::Mutex<Option<Incoming>>,
}

impl Session {
    #[must_use]
    pub const fn key(&self) -> &Secret {
        &self.key
    }

    fn is_connected(&self) -> bool {
        self.incoming.try_lock().is_err()
    }

    /// Asks older connections of this phone to let go of `incoming`. The
    /// returned receiver changes when a newer connection asks the same.
    pub(crate) fn take_over(&self) -> watch::Receiver<()> {
        self.newest_connection.send_replace(());
        self.newest_connection.subscribe()
    }
}

/// The files of one transfer, on their way to the disk. Dropping it deletes
/// whatever is unfinished.
pub(crate) struct Incoming {
    pub id: TransferId,
    pub files: Vec<IncomingFile>,
    pub folder: PathBuf,
}

pub(crate) struct IncomingFile {
    pub name: FileName,
    pub size: u64,
    pub state: FileState,
}

pub(crate) enum FileState {
    Waiting,
    Receiving(PartFile),
    Saved,
}

impl Incoming {
    pub fn resume(&self, accepted: bool) -> Resume {
        let received = |file: &IncomingFile| match &file.state {
            FileState::Waiting => 0,
            FileState::Receiving(part) => part.written(),
            FileState::Saved => file.size,
        };
        Resume {
            accepted,
            received: self.files.iter().map(received).collect(),
            saved: self.files.iter().map(IncomingFile::is_saved).collect(),
        }
    }

    pub fn all_saved(&self) -> bool {
        self.files.iter().all(IncomingFile::is_saved)
    }
}

impl IncomingFile {
    pub const fn is_saved(&self) -> bool {
        matches!(self.state, FileState::Saved)
    }

    /// Starts the file if it has not been started, and saves it once every
    /// byte is there. Returns how much of it has arrived.
    pub async fn accept(&mut self, folder: &std::path::Path, bytes: &[u8]) -> io::Result<u64> {
        if matches!(self.state, FileState::Waiting) {
            self.state = FileState::Receiving(PartFile::create(folder).await?);
        }
        let FileState::Receiving(part) = &mut self.state else {
            return Ok(self.size);
        };
        if bytes.len() as u64 > self.size - part.written() {
            return Err(io::Error::other("the phone sent more than it announced"));
        }
        if !bytes.is_empty() {
            part.append(bytes).await?;
        }
        let written = part.written();
        if written == self.size
            && let FileState::Receiving(part) = std::mem::replace(&mut self.state, FileState::Saved)
        {
            part.finish(&self.name).await?;
        }
        Ok(written)
    }
}

struct PairCode {
    secret: Secret,
    created: Instant,
}

impl PairCode {
    fn new() -> Self {
        Self {
            secret: Secret::random(),
            created: Instant::now(),
        }
    }
}

struct Transfer {
    view: TransferView,
    phase: watch::Sender<Phase>,
    session: Arc<Session>,
    last_activity: Instant,
}

struct Share {
    view: ShareView,
    /// Whoever knows this may download the file.
    key: Secret,
    path: PathBuf,
    session: Arc<Session>,
}

struct State {
    pair_code: PairCode,
    sessions: HashMap<Secret, (Arc<Session>, Instant)>,
    transfers: Vec<Transfer>,
    shares: Vec<Share>,
    next_id: u64,
    folder: PathBuf,
}

impl State {
    const fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

type Listener = Box<dyn Fn(Event) + Send + Sync>;

/// Why the window should look again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Somebody must answer a new request.
    Request,
    Changed,
}

pub struct Hub {
    pc_name: String,
    state: Mutex<State>,
    listener: std::sync::OnceLock<Listener>,
}

impl Hub {
    #[must_use]
    pub fn new(pc_name: String, folder: PathBuf) -> Self {
        Self {
            pc_name,
            state: Mutex::new(State {
                pair_code: PairCode::new(),
                sessions: HashMap::new(),
                transfers: Vec::new(),
                shares: Vec::new(),
                next_id: 1,
                folder,
            }),
            listener: std::sync::OnceLock::new(),
        }
    }

    /// Sets who is told about changes. Only the first listener counts.
    pub fn listen(&self, listener: impl Fn(Event) + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(listener));
    }

    /// Must be called without holding the state lock.
    fn notify(&self, event: Event) {
        if let Some(listener) = self.listener.get() {
            listener(event);
        }
    }

    #[must_use]
    pub fn pc_name(&self) -> &str {
        &self.pc_name
    }

    #[must_use]
    pub fn folder(&self) -> PathBuf {
        self.state.lock().folder.clone()
    }

    /// Applies to transfers that are offered from now on.
    pub fn set_folder(&self, folder: PathBuf) {
        self.state.lock().folder = folder;
    }

    /// The code to show in the QR code now. It changes after each use.
    #[must_use]
    pub fn pair_code(&self) -> Secret {
        let mut state = self.state.lock();
        if state.pair_code.created.elapsed() > PAIR_CODE_LIFETIME {
            state.pair_code = PairCode::new();
        }
        state.pair_code.secret.clone()
    }

    /// Exchanges the code from the QR code for a session. A code works once.
    #[must_use]
    pub fn pair(&self, code: &str, device: &str) -> Option<Arc<Session>> {
        let session = {
            let mut state = self.state.lock();
            let current = &state.pair_code;
            if current.created.elapsed() > PAIR_CODE_LIFETIME || !current.secret.matches(code) {
                return None;
            }
            state.pair_code = PairCode::new();
            let session = Arc::new(Session {
                key: Secret::random(),
                number: state.take_id(),
                shares_changed: watch::Sender::new(()),
                device: clean_device(device),
                newest_connection: watch::Sender::new(()),
                incoming: tokio::sync::Mutex::new(None),
            });
            state
                .sessions
                .insert(session.key.clone(), (Arc::clone(&session), Instant::now()));
            session
        };
        self.notify(Event::Changed);
        Some(session)
    }

    /// Finds the session of a phone that has paired before.
    #[must_use]
    pub fn session(&self, key: &str) -> Option<Arc<Session>> {
        let mut state = self.state.lock();
        let (session, last_seen) = state
            .sessions
            .values_mut()
            .find(|(session, _)| session.key.matches(key))?;
        *last_seen = Instant::now();
        Some(Arc::clone(session))
    }

    /// Records a request, and asks the person at the PC about it.
    pub(crate) fn offer(
        &self,
        session: &Arc<Session>,
        offered: &[OfferedFile],
    ) -> Result<(Incoming, watch::Receiver<Phase>), OfferError> {
        if offered.is_empty() {
            return Err(OfferError::Empty);
        }
        if offered.len() > MAX_FILES {
            return Err(OfferError::TooMany);
        }
        let total = offered
            .iter()
            .try_fold(0_u64, |sum, file| sum.checked_add(file.size))
            .ok_or(OfferError::TooLarge)?;
        let files: Vec<_> = offered
            .iter()
            .map(|file| (FileName::sanitize(&file.name), file.size))
            .collect();

        let mut state = self.state.lock();
        let id = TransferId(state.take_id());
        let (phase, watcher) = watch::channel(Phase::Pending);
        let incoming = Incoming {
            id,
            folder: state.folder.clone(),
            files: files
                .iter()
                .map(|(name, size)| IncomingFile {
                    name: name.clone(),
                    size: *size,
                    state: FileState::Waiting,
                })
                .collect(),
        };
        state.transfers.push(Transfer {
            view: TransferView {
                id,
                device: session.device.clone(),
                files,
                received: 0,
                total,
                phase: Phase::Pending,
            },
            phase,
            session: Arc::clone(session),
            last_activity: Instant::now(),
        });
        drop(state);
        self.notify(Event::Request);
        Ok((incoming, watcher))
    }

    /// Follows a transfer again after a reconnect.
    pub(crate) fn watch(&self, id: TransferId) -> Option<watch::Receiver<Phase>> {
        let state = self.state.lock();
        let transfer = state.transfers.iter().find(|t| t.view.id == id)?;
        Some(transfer.phase.subscribe())
    }

    pub(crate) fn add_received(&self, id: TransferId, bytes: u64) {
        {
            let mut state = self.state.lock();
            let Some(transfer) = state.transfers.iter_mut().find(|t| t.view.id == id) else {
                return;
            };
            transfer.view.received += bytes;
            transfer.last_activity = Instant::now();
        }
        self.notify(Event::Changed);
    }

    /// Lets the phone send its files. Does nothing unless it is still waiting.
    pub fn accept(&self, id: TransferId) {
        self.change_phase(id, |now| *now == Phase::Pending, &Phase::Receiving);
    }

    /// Turns the phone down. Does nothing unless it is still waiting.
    pub fn reject(&self, id: TransferId) {
        self.change_phase(id, |now| *now == Phase::Pending, &Phase::Rejected);
    }

    pub fn cancel(&self, id: TransferId) {
        self.change_phase(id, |now| !now.is_over(), &Phase::Cancelled);
    }

    pub(crate) fn complete(&self, id: TransferId) {
        self.change_phase(id, |now| *now == Phase::Receiving, &Phase::Completed);
    }

    pub(crate) fn fail(&self, id: TransferId, reason: String) {
        self.change_phase(id, |now| !now.is_over(), &Phase::Failed(reason));
    }

    fn change_phase(&self, id: TransferId, allowed: impl Fn(&Phase) -> bool, next: &Phase) {
        let session = {
            let mut state = self.state.lock();
            let Some(transfer) = state
                .transfers
                .iter_mut()
                .find(|t| t.view.id == id && allowed(&t.view.phase))
            else {
                return;
            };
            transfer.view.phase = next.clone();
            transfer.last_activity = Instant::now();
            transfer.phase.send_replace(next.clone());
            Arc::clone(&transfer.session)
        };
        // A live connection holds this lock and tidies up by itself.
        if next.is_over()
            && let Ok(mut incoming) = session.incoming.try_lock()
        {
            incoming.take_if(|incoming| incoming.id == id);
        }
        self.notify(Event::Changed);
    }

    /// Oldest first.
    #[must_use]
    pub fn transfers(&self) -> Vec<TransferView> {
        let state = self.state.lock();
        state.transfers.iter().map(|t| t.view.clone()).collect()
    }

    pub fn clear_finished(&self) {
        {
            let mut state = self.state.lock();
            state.transfers.retain(|t| !t.view.phase.is_over());
        }
        self.remove_shares(|share| share.view.state == ShareState::Sent);
    }

    /// Phones that files can go to now. Without any connected phone, that is
    /// the one paired last, which sees the files when its page is opened again.
    #[must_use]
    pub fn recipients(&self) -> Vec<Recipient> {
        let mut sessions: Vec<_> = {
            let state = self.state.lock();
            let sessions = state.sessions.values();
            sessions.map(|(session, _)| Arc::clone(session)).collect()
        };
        sessions.sort_by_key(|session| session.number);
        if sessions.iter().any(|session| session.is_connected()) {
            sessions.retain(|session| session.is_connected());
        } else {
            sessions.drain(..sessions.len().saturating_sub(1));
        }

        let mut recipients: Vec<Recipient> = Vec::with_capacity(sessions.len());
        for session in sessions {
            let twins = recipients
                .iter()
                .filter(|other| other.session.device == session.device)
                .count();
            let label = match twins {
                0 => session.device.clone(),
                twins => format!("{} {}", session.device, twins + 1),
            };
            recipients.push(Recipient { label, session });
        }
        recipients
    }

    /// Shows files on the phone, ready to be saved there. Returns how many
    /// were left out, because they are folders or cannot be read.
    pub fn share(&self, recipient: &Recipient, paths: &[PathBuf]) -> usize {
        let session = &recipient.session;
        let files: Vec<_> = paths
            .iter()
            .filter_map(|path| {
                let metadata = std::fs::metadata(path)
                    .ok()
                    .filter(std::fs::Metadata::is_file)?;
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((path, name, metadata.len()))
            })
            .collect();
        let skipped = paths.len() - files.len();
        {
            let mut state = self.state.lock();
            for (path, name, size) in files {
                let id = TransferId(state.take_id());
                state.shares.push(Share {
                    view: ShareView {
                        id,
                        device: session.device.clone(),
                        name,
                        size,
                        state: ShareState::Waiting,
                    },
                    key: Secret::random(),
                    path: path.clone(),
                    session: Arc::clone(session),
                });
            }
        }
        session.shares_changed.send_replace(());
        self.notify(Event::Changed);
        skipped
    }

    /// Takes a file back. A download that is under way still finishes.
    pub fn unshare(&self, id: TransferId) {
        self.remove_shares(|share| share.view.id == id);
    }

    fn remove_shares(&self, remove: impl Fn(&Share) -> bool) {
        let removed: Vec<_> = {
            let mut state = self.state.lock();
            state.shares.extract_if(.., |share| remove(share)).collect()
        };
        for share in &removed {
            share.session.shares_changed.send_replace(());
        }
        self.notify(Event::Changed);
    }

    /// Oldest first.
    #[must_use]
    pub fn shares(&self) -> Vec<ShareView> {
        let state = self.state.lock();
        state.shares.iter().map(|s| s.view.clone()).collect()
    }

    pub(crate) fn shared_with(&self, session: &Arc<Session>) -> Vec<SharedFile> {
        let state = self.state.lock();
        let shares = state.shares.iter();
        shares
            .filter(|share| Arc::ptr_eq(&share.session, session))
            .map(|share| SharedFile {
                key: share.key.as_str().to_owned(),
                name: share.view.name.clone(),
                size: share.view.size,
                image: download::image_type(Path::new(&share.view.name)).is_some(),
                sent: share.view.state == ShareState::Sent,
            })
            .collect()
    }

    pub(crate) fn shared_file(&self, key: &str) -> Option<(TransferId, PathBuf)> {
        let state = self.state.lock();
        let share = state.shares.iter().find(|share| share.key.matches(key))?;
        Some((share.view.id, share.path.clone()))
    }

    /// Records progress. A file that was sent once stays sent.
    pub(crate) fn set_share_state(&self, id: TransferId, next: ShareState) {
        {
            let mut state = self.state.lock();
            let Some(share) = state
                .shares
                .iter_mut()
                .find(|s| s.view.id == id && s.view.state != ShareState::Sent)
            else {
                return;
            };
            share.view.state = next;
            if next == ShareState::Sent {
                share.session.shares_changed.send_replace(());
            }
        }
        self.notify(Event::Changed);
    }

    #[must_use]
    pub fn paired_phones(&self) -> usize {
        self.state.lock().sessions.len()
    }

    /// Forgets every phone and stops what they were sending.
    pub fn disconnect_all(&self) {
        let (sessions, active) = {
            let mut state = self.state.lock();
            let sessions = std::mem::take(&mut state.sessions);
            state.shares.clear();
            (sessions, active_ids(&state))
        };
        for id in active {
            self.cancel(id);
        }
        for (session, _) in sessions.into_values() {
            session.newest_connection.send_replace(());
        }
        self.notify(Event::Changed);
    }

    /// Ends requests nobody answered and transfers that stopped, and forgets
    /// old sessions. Call it every now and then.
    pub fn sweep(&self) {
        let (unanswered, stalled) = {
            let mut state = self.state.lock();
            let late = |t: &&Transfer, phase: &Phase, limit| {
                t.view.phase == *phase && t.last_activity.elapsed() > limit
            };
            let ids = |phase: &Phase, limit| -> Vec<_> {
                let transfers = state.transfers.iter();
                transfers
                    .filter(|t| late(t, phase, limit))
                    .map(|t| t.view.id)
                    .collect()
            };
            let unanswered = ids(&Phase::Pending, ANSWER_TIMEOUT);
            let stalled = ids(&Phase::Receiving, STALLED_TIMEOUT);

            let mut excess = state.transfers.len().saturating_sub(MAX_HISTORY);
            state.transfers.retain(|t| {
                let remove = excess > 0 && t.view.phase.is_over();
                excess -= usize::from(remove);
                !remove
            });
            let State {
                sessions,
                transfers,
                shares,
                ..
            } = &mut *state;
            sessions.retain(|_, (session, last_seen)| {
                last_seen.elapsed() < SESSION_LIFETIME
                    || session.is_connected()
                    || transfers
                        .iter()
                        .any(|t| Arc::ptr_eq(&t.session, session) && !t.view.phase.is_over())
            });
            shares.retain(|share| sessions.contains_key(share.session.key()));
            (unanswered, stalled)
        };
        for id in unanswered {
            self.reject(id);
        }
        for id in stalled {
            self.fail(id, "the phone stopped sending".to_owned());
        }
    }
}

fn active_ids(state: &State) -> Vec<TransferId> {
    let transfers = state.transfers.iter();
    transfers
        .filter(|t| !t.view.phase.is_over())
        .map(|t| t.view.id)
        .collect()
}

fn clean_device(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_CHARS)
        .collect();
    match name.trim() {
        "" => "Phone".to_owned(),
        name => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub::new("PC".to_owned(), PathBuf::from("unused"))
    }

    fn offered(name: &str, size: u64) -> OfferedFile {
        OfferedFile {
            name: name.to_owned(),
            size,
        }
    }

    #[test]
    fn a_pair_code_works_once() {
        let hub = hub();
        let code = hub.pair_code();
        assert!(hub.pair("wrong", "iPhone").is_none());
        let session = hub.pair(code.as_str(), "iPhone").expect("pairs");
        assert!(hub.pair(code.as_str(), "iPhone").is_none());
        assert_ne!(hub.pair_code(), code);
        assert!(hub.session(session.key().as_str()).is_some());
        hub.disconnect_all();
        assert!(hub.session(session.key().as_str()).is_none());
    }

    #[test]
    fn unreasonable_offers_are_refused() {
        let hub = hub();
        let session = hub.pair(hub.pair_code().as_str(), "").expect("pairs");
        let refuse = |files: &[OfferedFile]| hub.offer(&session, files).err().expect("refused");
        assert_eq!(refuse(&[]), OfferError::Empty);
        assert_eq!(refuse(&vec![offered("a", 1); 1001]), OfferError::TooMany);
        let huge = [offered("a", u64::MAX), offered("b", 1)];
        assert_eq!(refuse(&huge), OfferError::TooLarge);
        assert!(hub.transfers().is_empty());
    }

    #[test]
    fn a_final_answer_stays_final() {
        let hub = hub();
        let session = hub.pair(hub.pair_code().as_str(), "").expect("pairs");
        let (incoming, watcher) = hub.offer(&session, &[offered("a", 1)]).expect("offers");
        hub.reject(incoming.id);
        hub.accept(incoming.id);
        hub.cancel(incoming.id);
        assert_eq!(*watcher.borrow(), Phase::Rejected);
        assert_eq!(hub.transfers()[0].device, "Phone");
    }
}
