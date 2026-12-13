//! The computers added for agents by invitation, kept sealed in a file of
//! their own (Keychain on macOS, DPAPI on Windows, a key in a file of the
//! user's own on Linux); where nothing seals them they last for the
//! session. While what seals them refuses (locked,
//! denied), they are left as they are and no change is saved over them.

use super::computers::refresh;
use super::live;
use crate::ctl::Origin;
use crate::error::{CtlError, ErrorCode};
use crate::handle::PbMapperHandle;
use pb_mapper::desktop::trust::Sealer as _;
use pb_mapper_computer_gateway::{Computer, Reach, Source};
use pb_mapper_core::timeout::RetryBackoff;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE: &str = "computer-use-computers.sealed";
/// Fifty computers and their invitations fit many times over.
const LIMIT: u64 = 256 * 1024;
const MAX_ADDED: usize = 50;
const VERSION: u32 = 1;
/// After what seals the added computers refused, a status read asks it
/// again no sooner than this, doubling up to `REFUSED_MAX`: each ask may
/// put a Keychain prompt before the owner. A change asks at once.
const REFUSED_FIRST: Duration = Duration::from_secs(30);
const REFUSED_MAX: Duration = Duration::from_secs(600);
const _: () = assert!(
    REFUSED_FIRST.as_secs() > 0 && REFUSED_MAX.as_secs() >= REFUSED_FIRST.as_secs(),
    "RetryBackoff takes a positive first wait no longer than its last"
);
/// What a sealer seals to show it works now.
const PROBE: &[u8] = b"pb-mapper computer use";

/// The added computers, read on first use.
#[derive(Default)]
pub(crate) struct Added {
    loaded: bool,
    computers: Vec<Entry>,
    /// While what seals them refuses: when a status read may ask it again.
    refused: Option<Refused>,
}

struct Refused {
    again: Instant,
    backoff: RetryBackoff,
}

/// When a read may ask a sealer that refused last time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Attempt {
    /// A change the owner asked for: at once.
    Now,
    /// A status read: once the last refusal's wait has passed.
    WhenDue,
}

/// Why the added computers were not read.
enum Unread {
    /// The file can never be read as them: sealed for another user or by a
    /// key gone since, changed since, or not what this build writes.
    Unreadable,
    /// What seals them fails now (a locked or denied Keychain, DPAPI
    /// failing), and may answer later.
    Refused(std::io::Error),
    /// The file system did not hand the file over.
    Io(std::io::Error),
}

#[derive(Clone)]
struct Entry {
    id: String,
    name: String,
    reach: Reach,
}

impl Added {
    /// Whether they were read, and whether what seals them refused last.
    pub(super) fn state(&self) -> (bool, bool) {
        (self.loaded, self.refused.is_some())
    }

    /// Each as the fleet lists it.
    pub(super) fn listed(&self) -> impl Iterator<Item = Computer> + '_ {
        self.computers.iter().map(|entry| {
            entry
                .reach
                .clone()
                .computer(entry.id.clone(), entry.name.clone(), Source::Added)
        })
    }
}

/// `text` as an invitation, or why it is none: every way one fails to
/// decode, a setup string pasted in its place included.
fn reach(text: &str) -> Result<Reach, CtlError> {
    Reach::parse(text)
        .map_err(|failure| CtlError::new(ErrorCode::InvalidInvitation, failure.message))
}

/// `{"version":1,"computers":[{"id","name","invitation"}]}`, sealed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    computers: Vec<StoredEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEntry {
    id: String,
    name: String,
    invitation: String,
}

fn valid_name(name: &str) -> Result<String, CtlError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(CtlError::invalid_argument(
            "a computer's name is 1 to 128 characters",
        ));
    }
    Ok(name.to_string())
}

/// 128 random bits as lowercase hex, as remembered computers' ids are.
fn new_id() -> Result<String, CtlError> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CtlError::internal("no random bytes for an id"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What the ops that change the added computers answer while they cannot
/// be read now.
fn unavailable() -> CtlError {
    CtlError::new(
        ErrorCode::AgentComputersUnavailable,
        "the computers added for agents cannot be opened now: this computer's keychain refused (locked, or access denied). Nothing was changed",
    )
}

type SealerRef<'a> = &'a (dyn pb_mapper::desktop::trust::Sealer + Send + Sync);

fn read_sealed(sealer: Option<SealerRef<'_>>, path: &Path) -> Result<Vec<Entry>, Unread> {
    let Some(sealer) = sealer else {
        return Ok(Vec::new());
    };
    let sealed = match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > LIMIT => return Err(Unread::Unreadable),
        Ok(_) => std::fs::read(path).map_err(Unread::Io)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Unread::Io(error)),
    };
    decode(&open(sealer, &sealed)?).ok_or(Unread::Unreadable)
}

/// What `sealer` opens of `sealed`. A failure means the data cannot be
/// decrypted only while the sealer works, which a seal of its own shows: a
/// Keychain that is locked or denied, or DPAPI failing, fails that too and
/// is asked again later. One that seals opens `sealed` once more, as what
/// refused the first time (a prompt answered since) may have passed.
fn open(sealer: SealerRef<'_>, sealed: &[u8]) -> Result<Vec<u8>, Unread> {
    let refused = match sealer.open(sealed) {
        Ok(plain) => return Ok(plain),
        Err(error) => error,
    };
    if sealer.seal(PROBE).is_err() {
        return Err(Unread::Refused(refused));
    }
    sealer.open(sealed).map_err(|_| Unread::Unreadable)
}

/// The computers `plain` lists; none when it is not what this build writes.
fn decode(plain: &[u8]) -> Option<Vec<Entry>> {
    let stored: Stored = serde_json::from_slice(plain).ok()?;
    if stored.version != VERSION || stored.computers.len() > MAX_ADDED {
        return None;
    }
    stored
        .computers
        .into_iter()
        .map(|entry| {
            if !valid_id(&entry.id) {
                return None;
            }
            Some(Entry {
                name: valid_name(&entry.name).ok()?,
                reach: reach(&entry.invitation).ok()?,
                id: entry.id,
            })
        })
        .collect()
}

/// The added computers, read now unless they were. A file that can never
/// be read as them is left as it is and the list starts empty: the next
/// change replaces it. One the file system does not hand over, or whose
/// sealer refuses now, is read again later (after a refusal, by a status
/// read only once its wait has passed), and no change is saved over it
/// meanwhile.
pub(super) async fn load(
    handle: &PbMapperHandle,
    added: &mut Added,
    attempt: Attempt,
) -> Result<(), CtlError> {
    if added.loaded {
        return Ok(());
    }
    if attempt == Attempt::WhenDue
        && added
            .refused
            .as_ref()
            .is_some_and(|refused| Instant::now() < refused.again)
    {
        return Err(unavailable());
    }
    let cu = Arc::clone(&handle.computer_use);
    let path = handle.state.lock().await.desktop_config_dir().join(FILE);
    let read = crate::desktop::blocking(move || {
        let sealing = cu.seals.at(&path);
        read_sealed(
            sealing.as_ref().map(|sealing| sealing as SealerRef<'_>),
            &path,
        )
    })
    .await?;
    match read {
        Ok(computers) => added.computers = computers,
        Err(Unread::Unreadable) => {
            tracing::warn!(event = "computer_use_computers_unreadable");
        }
        Err(Unread::Refused(error)) => {
            tracing::warn!(event = "computer_use_computers_refused", %error);
            let refused = added.refused.get_or_insert_with(|| Refused {
                again: Instant::now(),
                backoff: RetryBackoff::new(REFUSED_FIRST, REFUSED_MAX),
            });
            refused.again = Instant::now() + refused.backoff.next_delay();
            return Err(unavailable());
        }
        Err(Unread::Io(error)) => {
            tracing::warn!(event = "computer_use_computers_not_read", %error);
            return Err(CtlError::io(error.to_string()));
        }
    }
    added.refused = None;
    added.loaded = true;
    Ok(())
}

/// Whether what seals the added computers refused them, and they have not
/// been read since: STATUS's `added` is `unavailable` meanwhile.
pub(super) async fn refused(handle: &PbMapperHandle) -> bool {
    let added = handle.computer_use.computers.lock().await;
    !added.loaded && added.refused.is_some()
}

/// `computers` saved, where they are kept at all.
async fn save(handle: &PbMapperHandle, computers: &[Entry]) -> Result<(), CtlError> {
    if !handle.computer_use.seals.any() {
        return Ok(());
    }
    let stored = Stored {
        version: VERSION,
        computers: computers
            .iter()
            .map(|entry| StoredEntry {
                id: entry.id.clone(),
                name: entry.name.clone(),
                invitation: entry.reach.encode(),
            })
            .collect(),
    };
    let plain =
        serde_json::to_vec(&stored).map_err(|error| CtlError::internal(error.to_string()))?;
    let cu = Arc::clone(&handle.computer_use);
    let path = handle.state.lock().await.desktop_config_dir().join(FILE);
    crate::desktop::blocking(move || {
        let Some(sealer) = cu.seals.at(&path) else {
            return Ok(());
        };
        // Refused now as it may be on a read: the same answer, nothing saved.
        let sealed = sealer.seal(&plain).map_err(|error| {
            tracing::warn!(event = "computer_use_computers_not_sealed", %error);
            unavailable()
        })?;
        crate::desktop::trust::write_private(&path, &sealed)
    })
    .await?
}

/// Changes the added computers with `change`, saved before they are kept.
async fn change(
    handle: &PbMapperHandle,
    change: impl FnOnce(&mut Vec<Entry>) -> Result<(), CtlError>,
) -> Result<(), CtlError> {
    {
        let mut added = handle.computer_use.computers.lock().await;
        load(handle, &mut added, Attempt::Now).await?;
        let mut computers = added.computers.clone();
        change(&mut computers)?;
        save(handle, &computers).await?;
        added.computers = computers;
    }
    refresh(handle).await;
    live::emit(Origin::Ui);
    Ok(())
}

/// `computer_use_add`: a `pbc1.` or a `pbd1.`.
pub(super) async fn add(
    handle: &PbMapperHandle,
    invitation: &str,
    name: Option<String>,
) -> Result<(), CtlError> {
    insert(handle, reach(invitation)?, name).await
}

/// `computer_use_add_session`: the computer the live viewer session
/// reached, by the invitation that passed its certificate pin.
pub(super) async fn add_session(
    handle: &PbMapperHandle,
    name: Option<String>,
) -> Result<(), CtlError> {
    let connected = handle
        .desktop
        .connected()
        .ok_or_else(|| CtlError::not_found("no remote desktop session is connected"))?;
    if connected.invitation.format() == pb_mapper::desktop::InvitationFormat::Owner {
        return Err(CtlError::invalid_argument(
            "use a separate agent invitation for this desktop",
        ));
    }
    insert(handle, Reach::Desktop(connected.invitation), name).await
}

async fn insert(
    handle: &PbMapperHandle,
    reach: Reach,
    name: Option<String>,
) -> Result<(), CtlError> {
    let name = valid_name(name.as_deref().unwrap_or(reach.machine().0))?;
    let id = new_id()?;
    // Listed already as this computer or a remembered one is listed too.
    let mut listed: Vec<Reach> = Vec::new();
    if let Some(this) = handle.computer_use.this.lock().clone() {
        listed.extend(this.computer.map(Reach::Computer));
    }
    for remembered in crate::desktop_computers::remembered(handle).await {
        listed.push(Reach::Desktop(remembered.invitation));
    }
    change(handle, |computers| {
        if computers
            .iter()
            .map(|entry| &entry.reach)
            .chain(&listed)
            .any(|known| known.same_controller(&reach))
        {
            return Err(CtlError::already_exists(
                "agents may already use this computer",
            ));
        }
        if computers.len() >= MAX_ADDED {
            return Err(CtlError::invalid_argument(format!(
                "at most {MAX_ADDED} computers are added for agents"
            )));
        }
        computers.push(Entry { id, name, reach });
        Ok(())
    })
    .await
}

/// Why `id` is not one the list may change: this computer and the
/// remembered ones belong elsewhere.
fn not_added(handle: &PbMapperHandle, id: &str) -> CtlError {
    let listed = handle.computer_use.fleet.list();
    match listed.iter().find(|computer| computer.id == id) {
        Some(computer) if computer.source == Source::This => CtlError::invalid_argument(
            "this computer is listed while agents may use it: turn that off instead",
        ),
        Some(computer) if computer.source == Source::Remembered => CtlError::invalid_argument(
            "a remembered computer is kept on the Remote desktop page: change it there",
        ),
        _ => CtlError::not_found("no such computer"),
    }
}

/// `computer_use_remove`, of an added computer.
pub(super) async fn remove(handle: &PbMapperHandle, id: &str) -> Result<(), CtlError> {
    change(handle, |computers| {
        let before = computers.len();
        computers.retain(|entry| entry.id != id);
        if computers.len() == before {
            return Err(not_added(handle, id));
        }
        Ok(())
    })
    .await
}

/// `computer_use_rename`, of an added computer.
pub(super) async fn rename(
    handle: &PbMapperHandle,
    id: &str,
    name: String,
) -> Result<(), CtlError> {
    let name = valid_name(&name)?;
    change(handle, |computers| {
        let entry = computers
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| not_added(handle, id))?;
        entry.name = name;
        Ok(())
    })
    .await
}
