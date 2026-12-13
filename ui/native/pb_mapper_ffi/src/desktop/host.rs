//! The local host this app owns: start, restore, restart and its remembered
//! trust.
use super::background::{
    Background, enable_host, query_background, stop_background, with_relay_match,
};
use super::{blocking, credential_namespace, err, host_err, trust};
use crate::{
    ctl::Origin, error::CtlError, events, handle::PbMapperHandle, state::process_credential,
};
use pb_mapper::{
    Client,
    desktop::{self, Access, DisplaySelection, Host, HostChanges, HostOptions, StopReason},
};
#[cfg(any(target_os = "macos", windows, target_os = "android"))]
use pb_mapper_client::sdk::RelayTransport;
#[cfg(any(target_os = "macos", windows, target_os = "android"))]
use pb_mapper_core::checksum::Credential;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The least time between two of the host's change events. However often
/// it changes (a viewer pausing and resuming over and over, say), the window
/// hears it at most this often, and of the last change at most this late.
const CHANGE_EVENT_GAP: Duration = Duration::from_millis(100);

/// What the host lifecycle lock guards: the host this app runs, and its
/// identity beside it.
#[derive(Default)]
pub(super) struct HostSlot {
    pub(super) host: Option<Host>,
    /// Retained, even an ephemeral local key, while its host lives, so
    /// ownership can move to the service unchanged.
    pub(super) identity: Option<LocalIdentity>,
}
impl HostSlot {
    /// `host`, started or restarted, as this app's own, which tells the
    /// window when its status changes.
    fn hold(&mut self, host: Host, identity: LocalIdentity) {
        forward_changes(host.changes(), CHANGE_EVENT_GAP, || {
            events::emit(events::ChangeKind::DesktopHost, None, Origin::Internal);
        });
        self.host = Some(host);
        self.identity = Some(identity);
    }
}

/// What computer use shares with this app's own desktop host: its
/// identity, its invitation, its live control policy, how it is published,
/// and the relay session it is published through.
#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
#[cfg_attr(
    target_os = "linux",
    expect(
        dead_code,
        reason = "only the computer-use host, on macOS and Windows, reads more than its control"
    )
)]
pub(crate) struct LocalShare {
    #[cfg_attr(
        target_os = "android",
        expect(
            dead_code,
            reason = "a phone's agents answer under an identity of their own, not the shared screen's"
        )
    )]
    pub(crate) identity: desktop::HostIdentity,
    pub(crate) invitation: desktop::Invitation,
    pub(crate) control_allowed: bool,
    pub(crate) allow_direct: bool,
    pub(crate) lan_first: bool,
    #[cfg(any(target_os = "macos", windows, target_os = "android"))]
    pub(crate) relay: HostRelay,
}

/// The relay session a local host is published through: its client, and
/// what tells it from another.
#[cfg(any(target_os = "macos", windows, target_os = "android"))]
#[derive(Clone)]
pub(crate) struct HostRelay {
    pub(crate) client: Client,
    pub(crate) identity: RelayIdentity,
}

/// What tells one relay session from another: the relay, the credential
/// (its namespace and key; a rotated key is another session) and the
/// carrier. A restart on another display or under another service takes
/// the client the settings name then, and what shares the host's identity
/// follows it there.
#[cfg(any(target_os = "macos", windows, target_os = "android"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RelayIdentity {
    relay: String,
    credential: Credential,
    transport: RelayTransport,
}

#[cfg(any(target_os = "macos", windows, target_os = "android"))]
impl HostRelay {
    /// `client`, made from `credential`.
    pub(crate) fn new(client: Client, credential: Credential) -> Self {
        let identity = RelayIdentity {
            relay: client.server().to_string(),
            credential,
            transport: client.relay_transport(),
        };
        Self { client, identity }
    }
}

/// How this computer's desktop is shared, as computer use sees it.
#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
pub(crate) enum DesktopShare {
    /// By this app's own host.
    Local(Box<LocalShare>),
    /// By the Windows background service, or the desktop is its to share.
    Background,
    /// Not at all.
    Nothing,
}

#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
impl HostSlot {
    fn share(&self, background: bool) -> DesktopShare {
        match (self.host.as_ref(), self.identity.as_ref()) {
            (Some(host), Some(_local)) => DesktopShare::Local(Box::new(LocalShare {
                identity: host.identity().clone(),
                invitation: host.invitation().clone(),
                control_allowed: host.status().control_allowed,
                allow_direct: host.options().allow_direct,
                lan_first: host.options().lan_first,
                #[cfg(any(target_os = "macos", windows, target_os = "android"))]
                relay: _local.relay.clone(),
            })),
            _ if background => DesktopShare::Background,
            _ => DesktopShare::Nothing,
        }
    }
}

#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "android"
))]
impl super::DesktopState {
    /// How the desktop is shared now, once a lifecycle call under way ends.
    pub(crate) async fn share(&self) -> DesktopShare {
        let slot = self.host.lock().await;
        slot.share(self.background_owns())
    }

    /// The same without waiting: `None` while a lifecycle call holds the
    /// host. For the status the gateway's platforms answer; a phone's
    /// status reads no share.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn share_now(&self) -> Option<DesktopShare> {
        let slot = self.host.try_lock().ok()?;
        Some(slot.share(self.background_owns()))
    }

    /// Whether the background service shares this desktop, or holds it to.
    fn background_owns(&self) -> bool {
        self.background
            .lock()
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.enabled || snapshot.configured)
    }
}

/// Calls `emit` after each change `changes` wakes for, never twice within
/// `gap`: what changed meanwhile is one more call after it. Ends once the
/// host and what it ran are gone; it never keeps the host alive. This is
/// what spares the window a status poll while no viewer is connected.
pub(super) fn forward_changes(
    mut changes: HostChanges,
    gap: Duration,
    emit: impl Fn() + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while changes.changed().await {
            emit();
            tokio::time::sleep(gap).await;
        }
    })
}

/// The running local host's identity and settings: what a restart on another
/// display or under another service, and the background handoff, start from.
#[derive(Clone)]
pub(super) struct LocalIdentity {
    pub(super) scope: trust::Scope,
    pub(super) identity: desktop::HostIdentity,
    pub(super) settings: trust::Settings,
    pub(super) remembered: bool,
    /// The relay session the host is published through, which the
    /// computer-use host follows.
    #[cfg(any(target_os = "macos", windows, target_os = "android"))]
    pub(super) relay: HostRelay,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostStart {
    pub(super) service: String,
    pub(super) display_id: u32,
    pub(super) allow_control: bool,
    #[serde(default)]
    pub(super) relay_only: bool,
    #[serde(default)]
    pub(super) privileged: bool,
    #[serde(default)]
    pub(super) remember: bool,
    #[serde(default)]
    pub(super) auto_start: bool,
    #[serde(default)]
    pub(super) background: bool,
}

/// What a local host starts from.
pub(super) enum Start {
    /// `host_start`: the settings the owner just chose.
    Fresh(HostStart),
    /// `host_restore`: the remembered ones.
    Restore,
}

pub(super) async fn disable_legacy_startup(handle: &PbMapperHandle) -> Result<(), CtlError> {
    let directory = handle.state.lock().await.desktop_config_dir();
    blocking(move || {
        if let Some(mut saved) = trust::load(&directory)? {
            saved.settings.auto_start = false;
            trust::save(&directory, &saved)?;
        }
        Ok::<_, CtlError>(())
    })
    .await?
}

pub(super) async fn revoke_trust_with_background(
    handle: &PbMapperHandle,
    background: impl std::future::Future<Output = Result<Background, CtlError>>,
) -> Result<(), CtlError> {
    // The handoff and its revocation share one lifecycle lock. In particular,
    // observe/revoke the service only after an in-flight Configure has finished;
    // the UI's cached owner is not authoritative here.
    let state = &handle.desktop;
    let mut slot = state.host.lock().await;
    if let Some(host) = slot.host.as_ref() {
        host.set_control_allowed(false);
    }
    let directory = handle.state.lock().await.desktop_config_dir();
    let retired = match revoke_trust(directory.clone()).await {
        Ok(()) => retire_identity(directory).await,
        Err(failure) => Err(failure),
    };
    // Retire pending automatic setup before deleting the service grant, so a
    // later startup cannot recreate access from a leftover local identity.
    let revoked = match retired {
        Ok(()) => background
            .await
            .map(|snapshot| state.cache_background(snapshot)),
        Err(failure) => Err(failure),
    };
    // Its viewer hears that access was withdrawn, and does not reconnect.
    let stopped = if let Some(host) = slot.host.take() {
        host.stop_with(StopReason::Revoked).await.map_err(err)
    } else {
        Ok(())
    };
    slot.identity = None;
    host_gone();
    stopped?;
    revoked?;
    Ok(())
}

/// Revoking retires what invitations were made from. A computer's host
/// identity is its remembered grant, already forgotten; a phone keeps its
/// own, its shared screen's and its agents', and both go here.
#[cfg(not(target_os = "android"))]
async fn retire_identity(_: PathBuf) -> Result<(), CtlError> {
    Ok(())
}
#[cfg(target_os = "android")]
async fn retire_identity(directory: PathBuf) -> Result<(), CtlError> {
    blocking(move || super::phone::forget(&directory)).await?
}

/// The remembered grant, read off the runtime.
pub(super) async fn load_trust(directory: PathBuf) -> Result<Option<trust::Saved>, CtlError> {
    blocking(move || trust::load(&directory)).await?
}

/// `saved` remembered, written off the runtime.
pub(super) async fn save_trust(directory: PathBuf, saved: trust::Saved) -> Result<(), CtlError> {
    blocking(move || trust::save(&directory, &saved)).await?
}

/// The remembered grant forgotten, off the runtime.
pub(super) async fn revoke_trust(directory: PathBuf) -> Result<(), CtlError> {
    blocking(move || trust::revoke(&directory)).await?
}

/// `host` once `persisted`, its remembered grant if it has one, is saved.
/// A grant the file system refuses stops the host, which is not to run
/// unremembered; a save that panicked returns at once.
async fn persist_or_stop(
    host: Host,
    persisted: Option<trust::Saved>,
    directory: &Path,
) -> Result<Host, CtlError> {
    if let Some(saved) = persisted {
        let directory = directory.to_owned();
        let stored = blocking(move || trust::save(&directory, &saved)).await?;
        if let Err(failure) = stored {
            let _ = host.stop().await;
            return Err(failure);
        }
    }
    Ok(host)
}

/// `trust_status`: the remembered grant, and whether it is for the relay and
/// namespace the settings name.
pub(super) async fn trust_status(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let (directory, relay) = {
        let state = handle.state.lock().await;
        (
            state.desktop_config_dir(),
            state.get_config_status().server_address,
        )
    };
    let saved = load_trust(directory).await?;
    let namespace = credential_namespace();
    let matches = saved.as_ref().is_some_and(|saved| {
        namespace.is_some_and(|namespace| saved.matches_relay(&relay, namespace))
    });
    // The invitation resumes sharing without setup, so only a grant
    // for this relay and namespace offers one.
    let saved = match saved {
        Some(saved) => {
            let invitation = if matches {
                let service = saved.settings.service.clone();
                Some(saved.identity().invitation(service).map_err(err)?.encode())
            } else {
                None
            };
            Some(saved.metadata(invitation))
        }
        None => None,
    };
    Ok(json!({"supported": trust::supported(), "saved": saved, "matches_relay": matches}))
}

/// `host_status`: this app's host and the background service's.
pub(super) async fn host_status(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    // Each host says whether it is published where the settings
    // name (`matches_relay`), and where it is (`server`).
    let relay = state.relay_scope(&handle.state).await;
    let background = state
        .background_status(handle.runtime.handle())
        .map(|snapshot| with_relay_match(&snapshot, relay.as_ref()));
    // A lifecycle call (a display switch, a rename, a helper action
    // waiting on UAC) holds the host lock, but must never delay a
    // status poll. `busy` says the host is then unknown, not absent.
    // The invitation stays beside the status, so nothing that
    // serialises a status carries the secret.
    let (host, busy) = match state.host.try_lock() {
        Ok(slot) => (
            slot.host.as_ref().map(|host| {
                let invitation = host.invitation();
                let mut value = json!({
                    "status": host.status(),
                    "paired": host.identity().is_paired(),
                    "service": invitation.service,
                    "invitation": invitation.encode(),
                });
                // Set beside the host, under the lock held here.
                if let Some(scope) = slot.identity.as_ref().map(|local| &local.scope) {
                    value["server"] = json!(scope.relay);
                    let matches_relay = relay
                        .as_ref()
                        .map(|current| current.holds(&scope.relay, Some(scope.namespace)));
                    value["matches_relay"] = json!(matches_relay);
                }
                value
            }),
            false,
        ),
        Err(_) => (None, true),
    };
    Ok(json!({"host": host, "busy": busy, "background": background}))
}

/// `host_restore`: the remembered grant again, through the service when it
/// is the service's.
pub(super) async fn host_restore(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let directory = handle.state.lock().await.desktop_config_dir();
    if let Some(saved) = load_trust(directory)
        .await?
        .filter(|saved| saved.settings.background)
    {
        let mut slot = handle.desktop.host.lock().await;
        return enable_host(
            handle,
            &mut slot,
            saved.settings.service,
            saved.settings.display_id,
            saved.settings.allow_control,
            false,
        )
        .await;
    }
    start_local(handle, Start::Restore).await
}

/// `host_stop`: this app's host, and unless the app is exiting, the
/// background service's too.
pub(super) async fn host_stop(handle: &PbMapperHandle, on_exit: bool) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let mut slot = state.host.lock().await;
    let stopped = if let Some(host) = slot.host.take() {
        host.stop().await.map_err(err)
    } else {
        Ok(())
    };
    slot.identity = None;
    host_gone();
    if on_exit {
        // The system service owns its host. Closing this UI only
        // releases the temporary host owned by this FFI handle.
        stopped?;
        return Ok(json!({}));
    }
    let disabled_startup = disable_legacy_startup(handle).await;
    let background_stopped = stop_background(state).await;
    stopped?;
    disabled_startup?;
    background_stopped?;
    Ok(json!({}))
}

/// `host_permission`: whether a viewer may take control, of this app's host
/// or else the background service's.
pub(super) async fn host_permission(
    handle: &PbMapperHandle,
    allow_control: bool,
) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let slot = state.host.lock().await;
    let Some(host) = slot.host.as_ref() else {
        #[cfg(windows)]
        {
            let snapshot = query_background().await?;
            if snapshot.enabled {
                let snapshot = desktop::privileged::background::set_control_allowed(allow_control)
                    .await
                    .map_err(err)?;
                state.cache_background(snapshot.into());
                return Ok(json!({}));
            }
        }
        return Err(err("desktop is not shared"));
    };
    if !allow_control {
        host.set_control_allowed(false);
    }
    if let Some(scope) = slot
        .identity
        .as_ref()
        .filter(|local| local.remembered)
        .map(|local| local.scope.clone())
    {
        let service = host.invitation().service.clone();
        blocking(move || {
            let mut saved = trust::load(&scope.directory)?
                .ok_or_else(|| err("remembered trust was revoked"))?;
            if !saved.matches(&scope) || saved.settings.service != service {
                return Err(err("remembered trust changed; restart sharing"));
            }
            saved.settings.allow_control = allow_control;
            trust::save(&scope.directory, &saved)
        })
        .await??;
    }
    host.set_control_allowed(allow_control);
    Ok(json!({}))
}

/// `host_restore_display_mode`: put back the display mode a viewer changed,
/// of this app's host or else the background service's.
pub(super) async fn host_restore_display_mode(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let slot = state.host.lock().await;
    if let Some(host) = slot.host.as_ref() {
        return Ok(json!({"restored": host.restore_display_mode()}));
    }
    #[cfg(windows)]
    if state
        .background
        .lock()
        .snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.enabled)
    {
        let snapshot = desktop::privileged::background::restore_display_mode()
            .await
            .map_err(err)?;
        state.cache_background(snapshot.into());
        return Ok(json!({"restored": true}));
    }
    Err(err("desktop is not shared"))
}

/// `host_end_session`: end the viewer's session and keep sharing, on this
/// app's host or else the background service's.
pub(super) async fn host_end_session(handle: &PbMapperHandle) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let slot = state.host.lock().await;
    if let Some(host) = slot.host.as_ref() {
        host.end_session();
        return Ok(json!({}));
    }
    // The background host the UI shows: the service ends its session
    // and keeps sharing.
    #[cfg(windows)]
    if state
        .background
        .lock()
        .snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.enabled)
    {
        let snapshot = desktop::privileged::background::end_session()
            .await
            .map_err(err)?;
        state.cache_background(snapshot.into());
        return Ok(json!({}));
    }
    Err(err("desktop is not shared"))
}

/// A host this UI owns, unless the service already owns this desktop.
pub(super) async fn start_local(handle: &PbMapperHandle, start: Start) -> Result<Value, CtlError> {
    // Serialize both owners before loading configuration or talking to the
    // service. A concurrent Stop cannot finish and then be undone by this start.
    let mut slot = handle.desktop.host.lock().await;
    if slot.host.is_some() {
        return Err(err("desktop is already shared"));
    }
    let background = handle.desktop.cache_background(query_background().await?);
    if background.configured {
        return Err(err(match start {
            Start::Fresh(_) => {
                "this desktop belongs to the background service; enable it to reuse its invitation"
            }
            Start::Restore => {
                "use the configured background host instead of restoring local sharing"
            }
        }));
    }
    // Read under the same lock as the relay settings the trust scope records,
    // so the two cannot disagree. The client is the window's cached one.
    let (directory, config, client) = {
        let state = handle.state.lock().await;
        (
            state.desktop_config_dir(),
            state.get_config_status(),
            state.relay_client()?,
        )
    };
    let credential = process_credential()?;
    let scope = trust::Scope {
        directory,
        relay: config.server_address.clone(),
        namespace: credential.key_id(),
    };
    let (mut settings, remember, saved) = match start {
        Start::Fresh(start) => {
            if start.auto_start && !start.remember {
                return Err(err(
                    "automatic sharing requires explicitly remembered trust",
                ));
            }
            let saved = if start.remember {
                load_trust(scope.directory.clone()).await?
            } else {
                None
            };
            let settings = trust::Settings {
                service: start.service,
                display_id: start.display_id,
                allow_control: start.allow_control,
                relay_only: start.relay_only,
                privileged: start.privileged,
                auto_start: start.auto_start,
                background: false,
            };
            (settings, start.remember, saved)
        }
        Start::Restore => {
            let saved = load_trust(scope.directory.clone())
                .await?
                .ok_or_else(|| err("no remembered desktop trust"))?;
            if !saved.matches(&scope) {
                return Err(err(
                    "saved desktop belongs to another relay or namespace; restore the original connection settings first",
                ));
            }
            (saved.settings.clone(), true, Some(saved))
        }
    };
    if remember && !trust::supported() {
        return Err(err("remembered hosting is not available on this platform"));
    }
    let identity = if remember
        && let Some(saved) = saved
            .as_ref()
            .filter(|saved| saved.matches(&scope) && saved.settings.service == settings.service)
    {
        saved.identity().clone()
    } else {
        let directory = scope.directory.clone();
        blocking(move || fresh_identity(&directory)).await??
    };
    own_name(&mut settings, &identity)?;
    let persisted = remember.then(|| trust::Saved::new(&scope, settings.clone(), &identity));
    let local_identity = LocalIdentity {
        scope,
        identity: identity.clone(),
        settings,
        remembered: remember,
        #[cfg(any(target_os = "macos", windows, target_os = "android"))]
        relay: HostRelay::new(client.clone(), credential),
    };
    // Before the host takes the consent: one that ends while it starts
    // stops the host as soon as it is held.
    follow_share(handle)?;
    let host = launch(
        &client,
        &local_identity.settings,
        config.lan_first,
        identity,
    )
    .await
    .inspect_err(|_| host_gone())?;
    let host = persist_or_stop(host, persisted, &local_identity.scope.directory)
        .await
        .inspect_err(|_| host_gone())?;
    let invitation = host.invitation().encode();
    slot.hold(host, local_identity);
    Ok(json!({"invitation": invitation}))
}

/// The identity of a host nothing remembered: a new one, except on a phone,
/// which keeps one for its shared screen (`phone`).
#[cfg(not(target_os = "android"))]
fn fresh_identity(_: &Path) -> Result<desktop::HostIdentity, CtlError> {
    desktop::HostIdentity::generate().map_err(err)
}
#[cfg(target_os = "android")]
fn fresh_identity(directory: &Path) -> Result<desktop::HostIdentity, CtlError> {
    Ok(super::phone::identities(directory)?.screen)
}

/// A phone shared under no name is shared under its own, which its
/// identity gives. Named here, from the identity the host starts with, and
/// not by the window beforehand: the window may have read the name while
/// the vault was locked, when the identity was not yet the kept one.
#[cfg(not(target_os = "android"))]
fn own_name(_: &mut trust::Settings, _: &desktop::HostIdentity) -> Result<(), CtlError> {
    Ok(())
}
#[cfg(target_os = "android")]
fn own_name(
    settings: &mut trust::Settings,
    identity: &desktop::HostIdentity,
) -> Result<(), CtlError> {
    if settings.service.is_empty() {
        settings.service = format!("desktop:{}", super::phone::default_name(identity)?);
    }
    Ok(())
}

/// This app's host is gone. On a phone it rested on the screen-share
/// service, which is told to stop, so Android stops showing that the screen
/// is captured. A consent no host took yet is left to the next one.
#[cfg(not(target_os = "android"))]
fn host_gone() {}
#[cfg(target_os = "android")]
fn host_gone() {
    super::phone::release_screen_share();
}

/// This app's host is about to start. On a phone it stops when its owner
/// or Android ends the screen share under it, and computer use, which went
/// beside it, stands alone again. A screen share that a host of another
/// handle still rests on is not this host's to take: it is ended, and the
/// owner shares again.
#[cfg(not(target_os = "android"))]
fn follow_share(_: &PbMapperHandle) -> Result<(), CtlError> {
    Ok(())
}
#[cfg(target_os = "android")]
fn follow_share(handle: &PbMapperHandle) -> Result<(), CtlError> {
    if super::phone::end_stale_share() {
        return Err(CtlError::new(
            crate::error::ErrorCode::PermissionMissing,
            "an earlier screen share was still running and has been stopped: share again",
        ));
    }
    let computer_use = std::sync::Arc::downgrade(&handle.computer_use);
    let desktop = std::sync::Arc::downgrade(&handle.desktop);
    let state = std::sync::Arc::downgrade(&handle.state);
    let stopped = move || {
        let (computer_use, desktop, state) = (computer_use.clone(), desktop.clone(), state.clone());
        async move {
            if let (Some(computer_use), Some(desktop), Some(state)) =
                (computer_use.upgrade(), desktop.upgrade(), state.upgrade())
            {
                crate::computer_use::screen_share_ended(&computer_use, &desktop, &state).await;
            }
        }
    };
    super::phone::follow_screen_share(&handle.desktop, handle.runtime.handle(), stopped);
    Ok(())
}

/// A local host for `settings` under `identity`, through the helper when
/// privileged, with this computer's LAN-first as the config has it now.
async fn launch(
    client: &Client,
    settings: &trust::Settings,
    lan_first: bool,
    identity: desktop::HostIdentity,
) -> Result<Host, CtlError> {
    Host::builder(host_options(settings, lan_first))
        .identity(identity)
        .start(client)
        .await
        .map_err(host_err)
}

/// The SDK's options for the app's saved `settings`.
fn host_options(settings: &trust::Settings, lan_first: bool) -> HostOptions {
    let mut options = HostOptions::new(settings.service.clone());
    options.display = DisplaySelection::Id(settings.display_id);
    options.access = if settings.privileged {
        Access::Privileged
    } else {
        Access::Ordinary
    };
    options.allow_control = settings.allow_control;
    options.allow_direct = !settings.relay_only;
    options.lan_first = lan_first;
    options
}

/// A short-term invitation leaves only in this local reply. It is never
/// placed in the ordinary status, remembered computers or the agent fleet.
pub(super) async fn issue(
    handle: &PbMapperHandle,
    role: desktop::access::Role,
) -> Result<Value, CtlError> {
    let slot = handle.desktop.host.lock().await;
    if let Some(host) = &slot.host {
        let invitation = host.issue_invitation(role).map_err(err)?;
        return Ok(json!({"invitation": invitation.encode()}));
    }
    #[cfg(windows)]
    {
        let invitation = desktop::privileged::background::issue(role)
            .await
            .map_err(err)?;
        Ok(json!({"invitation": invitation}))
    }
    #[cfg(not(windows))]
    Err(err("desktop is not shared"))
}

/// What `restart_host` changes of the running local host.
pub(super) enum HostChange {
    /// Local, explicit replacement of the former shared grant.
    Pair,
    /// `host_set_display`: the host resumes at once with the same
    /// invitation, so the viewer reconnects.
    Display(u32),
    /// `host_rename`: the renamed service is no longer what the viewer
    /// reaches.
    Service(String),
}
impl HostChange {
    /// How the viewer's session ends.
    fn reason(&self) -> StopReason {
        match self {
            Self::Pair => StopReason::Revoked,
            Self::Display(_) => StopReason::Restarting,
            Self::Service(_) => StopReason::HostStopped,
        }
    }

    fn apply(self, settings: &mut trust::Settings) {
        match self {
            Self::Pair => {}
            Self::Display(display_id) => settings.display_id = display_id,
            Self::Service(service) => settings.service = service,
        }
    }
}

/// `host_set_display` and `host_rename`: the running local host again, with
/// its identity, on another display or under another service.
pub(super) async fn restart_host(
    handle: &PbMapperHandle,
    change: HostChange,
) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let mut slot = state.host.lock().await;
    let pair = matches!(change, HostChange::Pair);
    if pair && !cfg!(any(target_os = "macos", windows, target_os = "linux")) {
        return Err(CtlError::invalid_argument(
            "separate invitations require a desktop host",
        ));
    }
    #[cfg(windows)]
    if pair && slot.host.is_none() {
        let snapshot = desktop::privileged::background::pair().await.map_err(err)?;
        let snapshot = state.cache_background(snapshot.into());
        return Ok(json!({"invitation":snapshot.invitation}));
    }
    // The service has no display switch or rename: a background host is
    // stopped and enabled again instead.
    if state.cache_background(query_background().await?).configured {
        return Err(CtlError::invalid_argument("stop the background host first"));
    }
    let (Some(host), Some(mut local)) = (slot.host.as_ref(), slot.identity.clone()) else {
        return Err(err("desktop is not shared"));
    };
    if pair {
        if host.identity().is_paired() {
            return Ok(json!({"invitation":host.invitation().encode()}));
        }
        local.identity = desktop::HostIdentity::generate_paired().map_err(err)?;
    }
    let mut settings = local.settings.clone();
    // The live policy, which "make view-only" may have changed since.
    settings.allow_control = host.status().control_allowed;
    let reason = change.reason();
    change.apply(&mut settings);
    // Check the new service before the running host goes.
    local
        .identity
        .invitation(settings.service.clone())
        .map_err(|failure| CtlError::invalid_argument(failure.to_string()))?;
    let (config, client) = {
        let state = handle.state.lock().await;
        (state.get_config_status(), state.relay_client()?)
    };
    let credential = process_credential()?;
    if config.server_address != local.scope.relay || credential.key_id() != local.scope.namespace {
        return Err(err(
            "the relay settings changed since sharing started; stop sharing and share again",
        ));
    }
    let mut persisted = local
        .remembered
        .then(|| trust::Saved::new(&local.scope, settings.clone(), &local.identity));
    // Rotate saved trust first. If writing it fails, keep the current
    // host and explicitly report that invitations were not changed.
    if pair && let Some(saved) = persisted.take() {
        save_trust(local.scope.directory.clone(), saved).await?;
    }
    let Some(host) = slot.host.take() else {
        return Err(err("desktop is not shared"));
    };
    slot.identity = None;
    // The same identity, source and live policy, on the relay client the
    // settings name now (a rotated key, another carrier); the old
    // registration goes before the new one.
    let options = host_options(&settings, config.lan_first);
    let host = if pair {
        host.stop_with(reason).await.map_err(host_err)?;
        launch(&client, &settings, config.lan_first, local.identity.clone()).await
    } else {
        host.restart_on(&client, reason, |restarted| *restarted = options)
            .await
            .map_err(host_err)
    }
    .inspect_err(|_| host_gone())?;
    let host = persist_or_stop(host, persisted, &local.scope.directory)
        .await
        .inspect_err(|_| host_gone())?;
    let invitation = host.invitation().encode();
    let local = LocalIdentity {
        settings,
        #[cfg(any(target_os = "macos", windows, target_os = "android"))]
        relay: HostRelay::new(client, credential),
        ..local
    };
    slot.hold(host, local);
    Ok(json!({"invitation": invitation}))
}
