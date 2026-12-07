//! The computers agents may use: this one while its computer-use host
//! runs, the remote desktop's remembered ones (the Windows vault), and
//! those added for agents by invitation. Added ones are kept sealed in a
//! file of their own (Keychain on macOS, DPAPI on Windows); where nothing
//! seals them they last for the session. While what seals them refuses
//! (locked, denied), they are left as they are and no change is saved over
//! them. Also the fleet's relay, and the check and preview ops.

use super::live;
use crate::ctl::Origin;
use crate::error::{CtlError, ErrorCode};
use crate::handle::PbMapperHandle;
use base64::Engine;
use pb_mapper::desktop::Invitation;
use pb_mapper_client::sdk::{ConnectOptions, PathPolicy};
use pb_mapper_computer_gateway::{Check, Computer, Source, Tier};
use pb_mapper_computer_proto::{ComputerInvitation, Failure, FailureKind, ImageFormat};
use pb_mapper_core::timeout::RetryBackoff;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE: &str = "computer-use-computers.sealed";
/// Fifty computers and their invitations fit many times over.
const LIMIT: u64 = 256 * 1024;
const MAX_ADDED: usize = 50;
const VERSION: u32 = 1;
/// A preview's longest side unless asked otherwise, and its bounds.
const PREVIEW_SIZE: u32 = 640;
const PREVIEW_SIZES: std::ops::RangeInclusive<u32> = 64..=1568;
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
enum Attempt {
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

/// Every way an invitation fails to decode, a setup string pasted in its
/// place included: the message says which.
fn invalid_invitation(failure: impl std::fmt::Display) -> CtlError {
    CtlError::new(ErrorCode::InvalidInvitation, failure.to_string())
}

/// What an added computer was given by.
#[derive(Clone)]
enum Reach {
    Computer(ComputerInvitation),
    Desktop(Invitation),
}

impl Reach {
    fn parse(text: &str) -> Result<Self, CtlError> {
        let text = text.trim();
        if text.starts_with("pbc1.") {
            let computer = ComputerInvitation::decode(text).map_err(invalid_invitation)?;
            if let Some(desktop) = computer.desktop.as_deref() {
                Invitation::decode(desktop).map_err(invalid_invitation)?;
            }
            return Ok(Self::Computer(computer));
        }
        Invitation::decode(text)
            .map(Self::Desktop)
            .map_err(invalid_invitation)
    }

    fn encode(&self) -> String {
        match self {
            Self::Computer(computer) => computer.encode(),
            Self::Desktop(desktop) => desktop.encode(),
        }
    }

    /// The machine it reaches: its name and its certificate's fingerprint.
    fn machine(&self) -> (&str, [u8; 32]) {
        match self {
            Self::Computer(computer) => (
                computer.service.trim_start_matches("computer:"),
                computer.fingerprint,
            ),
            Self::Desktop(desktop) => (
                desktop.service.trim_start_matches("desktop:"),
                desktop.fingerprint,
            ),
        }
    }
}

impl Entry {
    fn computer(&self) -> Computer {
        let (computer, desktop) = match &self.reach {
            Reach::Computer(computer) => (Some(computer.clone()), None),
            Reach::Desktop(desktop) => (None, Some(desktop.clone())),
        };
        Computer {
            id: self.id.clone(),
            name: self.name.clone(),
            source: Source::Added,
            computer,
            desktop,
        }
    }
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
                reach: Reach::parse(&entry.invitation).ok()?,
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
async fn load(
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
    let read = crate::desktop::blocking(move || read_sealed(cu.sealer.as_deref(), &path)).await?;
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
    if handle.computer_use.sealer.is_none() {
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
        let Some(sealer) = cu.sealer.as_deref() else {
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
    insert(handle, Reach::parse(invitation)?, name).await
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
            .any(|known| known.machine() == reach.machine())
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

/// The fleet as it stands: this computer while it serves, the remembered
/// ones, then the added ones. Whether the list, or whether the added ones
/// could be read, reads otherwise now.
pub(super) async fn refresh(handle: &PbMapperHandle) -> bool {
    let cu = &handle.computer_use;
    let mut added = cu.computers.lock().await;
    let was = (added.loaded, added.refused.is_some());
    // Unread for now, the added ones are left out until they are.
    let _ = load(handle, &mut added, Attempt::WhenDue).await;
    let mut computers: Vec<Computer> = cu.this.lock().clone().into_iter().collect();
    for remembered in crate::desktop_computers::remembered(handle).await {
        computers.push(Computer {
            id: remembered.id,
            name: remembered.name,
            source: Source::Remembered,
            computer: None,
            desktop: Some(remembered.invitation),
        });
    }
    computers.extend(added.computers.iter().map(Entry::computer));
    let before = cu.fleet.list();
    cu.fleet.replace(computers).await;
    cu.fleet.list() != before || (added.loaded, added.refused.is_some()) != was
}

/// The fleet reaches computers through the relay the settings name, LAN
/// first as they say, made again only when they change.
pub(super) async fn sync_relay(handle: &PbMapperHandle) {
    let cu = &handle.computer_use;
    let mut last = cu.relay.lock().await;
    let (config, client) = {
        let state = handle.state.lock().await;
        (state.get_config_status(), state.relay_client())
    };
    let same = last.as_ref().is_some_and(|last| {
        last.same_relay(&config)
            && last.lan_first == config.lan_first
            && last.lan_transport == config.lan_transport
    });
    match client {
        Ok(_) if same => {}
        Ok(client) => {
            let connect = ConnectOptions {
                path: PathPolicy::Auto,
                lan_first: config.lan_first,
                lan_transport: config.lan_transport,
                ..Default::default()
            };
            cu.fleet.set_relay(client, connect).await;
            *last = Some(config);
        }
        Err(_) => {
            if last.take().is_some() {
                cu.fleet.clear_relay().await;
            }
        }
    }
}

/// The code a failure of `kind` answers with.
fn code_for(kind: FailureKind) -> ErrorCode {
    match kind {
        FailureKind::InvalidRequest | FailureKind::Stale => ErrorCode::InvalidArgument,
        FailureKind::NotFound => ErrorCode::NotFound,
        FailureKind::Unsupported => ErrorCode::Unsupported,
        FailureKind::PermissionDenied | FailureKind::Disabled | FailureKind::SecureDesktop => {
            ErrorCode::AccessDenied
        }
        FailureKind::Timeout => ErrorCode::Timeout,
        FailureKind::Unreachable => ErrorCode::ServerUnreachable,
        FailureKind::Busy => ErrorCode::HostBusy,
        FailureKind::Failed | FailureKind::Unknown => ErrorCode::Internal,
    }
}

fn failure_error(failure: Failure) -> CtlError {
    CtlError::new(code_for(failure.kind), failure.message)
}

fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Native => "native",
        Tier::Desktop => "desktop",
    }
}

fn check_json(check: &Check) -> Value {
    let native = match &check.native {
        Ok(info) => json!({"ok": true, "code": null, "message": null,
            "os": info.os, "hostname": info.hostname}),
        Err(failure) => json!({"ok": false, "code": code_for(failure.kind),
            "message": failure.message, "os": null, "hostname": null}),
    };
    let desktop = match &check.desktop {
        Ok(()) => json!({"ok": true, "code": null, "message": null}),
        Err(failure) => json!({"ok": false, "code": code_for(failure.kind),
            "message": failure.message}),
    };
    let path = check.path().map(tier_name).unwrap_or("none");
    json!({"path": path, "native": native, "desktop": desktop})
}

/// `computer_use_check`: which path to computer `id` works.
pub(super) async fn check(handle: &PbMapperHandle, id: &str) -> Result<Value, CtlError> {
    sync_relay(handle).await;
    refresh(handle).await;
    let check = handle
        .computer_use
        .fleet
        .check(id)
        .await
        .map_err(failure_error)?;
    Ok(check_json(&check))
}

/// `computer_use_preview`: a small picture of computer `id`'s screen.
pub(super) async fn preview(
    handle: &PbMapperHandle,
    id: &str,
    max_size: Option<u32>,
) -> Result<Value, CtlError> {
    sync_relay(handle).await;
    refresh(handle).await;
    let size = max_size
        .unwrap_or(PREVIEW_SIZE)
        .clamp(*PREVIEW_SIZES.start(), *PREVIEW_SIZES.end());
    let preview = handle
        .computer_use
        .fleet
        .preview(id, size)
        .await
        .map_err(failure_error)?;
    Ok(json!({
        "format": match preview.format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
        },
        "data": base64::engine::general_purpose::STANDARD.encode(&preview.bytes),
        "width": preview.width,
        "height": preview.height,
        "tier": tier_name(preview.tier),
    }))
}
