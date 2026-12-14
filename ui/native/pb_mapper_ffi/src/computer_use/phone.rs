//! Android: agents may use this phone through the app's accessibility
//! service (`pb-mapper-computer-android`).
//!
//! The host follows its own switch, not the screen share: an agent sees the
//! phone through the accessibility service's screenshots and works it
//! through its gestures, so the owner need not share the screen for it. It
//! is published as `computer:<name>` under the phone's kept identity for
//! agents (`desktop::phone`), so the invitation an agent was given stays
//! good whether or not the screen is shared. That identity is not the
//! shared screen's: an invitation to watch the screen, which carries that
//! one's fingerprint and token, opens nothing here.
//!
//! - **The screen is not shared**: the host stands alone, through the relay
//!   the app is set to.
//! - **The screen is shared**: the host goes beside the desktop host,
//!   through its relay session, and while that host allows control the
//!   invitation carries its `pbd1.`, so an agent falls back to the remote
//!   desktop where the native path refuses.
//!
//! Either way it is `computer:` and the phone's own name
//! (`phone::default_name`), whatever the owner calls the shared screen: the
//! name is part of the invitation.
//!
//! The host is started again only when what it serves changes: the name,
//! the identity, the relay session, the commands and files switches, or the
//! desktop invitation it carries. A host that could not start is tried
//! again whenever the relay settings are saved or the desktop host changes.
//! Until the accessibility service is on, STATUS's `host.accessibility` is
//! false, the GUI calls say how to turn it on, and the shell and files
//! still work. No gateway and no added computers: the agents run elsewhere.
//!
//! `computer_use_status`, `_set_host` and `_restore` are served; every
//! other op is `UNSUPPORTED`.

use super::Request;
use crate::ctl::Origin;
use crate::desktop::{DesktopShare, DesktopState, HostRelay, RelayIdentity, blocking, phone};
use crate::error::{CtlError, ErrorCode, sdk_error};
use crate::events::{self, ChangeKind};
use crate::state::{ComputerUseConfig, DEFAULT_GATEWAY_PORT, PbMapperState, process_credential};
use pb_mapper::desktop::{HostIdentity, access::ControlLimits};
use pb_mapper_client::sdk::{Client, RegisterOptions};
use pb_mapper_computer_host::{ComputerHost, ComputerOptions, StartError};
use pb_mapper_computer_proto::FailureKind;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Computer use on this phone: its host, and what status shows of it.
///
/// On a phone the host belongs to the process, not to the handle that
/// started it. Android may tear down the app's window and its handle (the
/// app swiped away from Recents) while the accessibility service keeps the
/// process and the host alive; the handle the app makes when it opens again
/// must find that host, show it, and stop it when the owner says so, not
/// start a second one beside a host nothing can turn off.
///
/// The handle left behind is never destroyed, and still holds the settings
/// as they were when its window went. So only the newest handle moves the
/// host ([`Self::current`]): an older one's hooks find nothing to do.
pub(crate) struct ComputerUse {
    hosted: std::sync::Arc<Hosted>,
    /// Which of the handles over `hosted` this is, counted from 1.
    generation: u64,
}

#[derive(Default)]
struct Hosted {
    lane: tokio::sync::Mutex<Lane>,
    view: parking_lot::Mutex<View>,
    /// The newest handle's generation.
    newest: std::sync::atomic::AtomicU64,
}

impl ComputerUse {
    /// The same pool as the desktop while the screen is shared. A
    /// standalone phone host also needs to accept live limit changes.
    #[cfg(target_os = "android")]
    pub(crate) async fn operators(
        &self,
        handle: &crate::handle::PbMapperHandle,
        limits: Option<ControlLimits>,
    ) -> Result<Option<pb_mapper::desktop::access::Roster>, CtlError> {
        let lane = self.hosted.lane.lock().await;
        if !self.current() {
            return Err(CtlError::invalid_argument("the phone has a newer window"));
        }
        let Some(running) = &lane.running else {
            return Ok(None);
        };
        if let Some(limits) = limits {
            let mut state = handle.state.lock().await;
            running
                .host
                .set_control_limits_with(limits, || {
                    state
                        .save_control_limits(limits)
                        .map_err(|e| std::io::Error::other(e.to_string()))
                })
                .map_err(|e| CtlError::io(e.to_string()))?;
        }
        Ok(Some(running.host.operators()))
    }

    /// The next handle over `hosted`, which takes it over from the ones
    /// before it.
    fn over(hosted: &std::sync::Arc<Hosted>) -> Self {
        use std::sync::atomic::Ordering;
        Self {
            hosted: std::sync::Arc::clone(hosted),
            generation: hosted.newest.fetch_add(1, Ordering::AcqRel) + 1,
        }
    }

    /// Whether this is the newest handle: the one whose window, settings
    /// and relay client are the app's now.
    fn current(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.hosted.newest.load(Ordering::Acquire) == self.generation
    }
}

impl Default for ComputerUse {
    #[cfg(target_os = "android")]
    fn default() -> Self {
        static PROCESS: std::sync::LazyLock<std::sync::Arc<Hosted>> =
            std::sync::LazyLock::new(Default::default);
        Self::over(&PROCESS)
    }
    /// Where this is only tested, each handle has its own.
    #[cfg(not(target_os = "android"))]
    fn default() -> Self {
        Self::over(&Default::default())
    }
}

#[derive(Default)]
struct Lane {
    running: Option<Running>,
    /// Hosts started so far.
    #[cfg(test)]
    starts: u32,
}

struct Running {
    beside_screen: bool,
    host: ComputerHost,
    desired: Desired,
}

/// What the host serves, as whom and through which relay session: a change
/// of any starts it again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Desired {
    service: String,
    /// The certificate it answers with: the agents' own.
    fingerprint: [u8; 32],
    /// The desktop host's `pbd1.`, which the invitation carries.
    desktop: Option<String>,
    shell: bool,
    files: bool,
    allow_direct: bool,
    lan_first: bool,
    relay: RelayIdentity,
}

/// A host to start: what it serves, and what it is started with.
struct Wanted {
    desired: Desired,
    identity: HostIdentity,
    client: Client,
    /// The desktop service sharing this screen, which `info` reports.
    desktop_service: Option<String>,
}

#[derive(Clone, Default, PartialEq)]
struct View {
    running: bool,
    service: Option<String>,
    invitation: Option<String>,
    error: Option<(ErrorCode, String)>,
}

/// What the phone's host reads of the app.
pub(super) struct App<'a> {
    pub(super) computer_use: &'a ComputerUse,
    pub(super) desktop: &'a DesktopState,
    pub(super) state: &'a tokio::sync::Mutex<PbMapperState>,
}

pub(super) async fn serve(app: &App<'_>, request: Request) -> Result<Value, CtlError> {
    match request {
        Request::Status {} => {}
        Request::SetHost {
            enabled,
            shell,
            files,
        } => set(app, enabled, shell, files).await?,
        Request::Restore {} => {
            apply(app).await;
            emit();
        }
        Request::SetGateway { .. }
        | Request::ResetToken {}
        | Request::Add { .. }
        | Request::AddSession { .. }
        | Request::Remove { .. }
        | Request::Rename { .. }
        | Request::LegacyVideo { .. }
        | Request::Check { .. }
        | Request::Tools { .. }
        | Request::Tool { .. }
        | Request::Activity { .. }
        | Request::StopSteps { .. }
        | Request::Preview { .. } => {
            return Err(CtlError::unsupported(
                "a phone serves agents but runs none: add it in the app on a computer",
            ));
        }
    }
    Ok(status(app).await)
}

fn emit() {
    events::emit(ChangeKind::ComputerUse, None, Origin::Ui);
}

/// `computer_use_set_host`: the settings, and the host as they say. A host
/// that fails to start leaves the settings as they were.
async fn set(app: &App<'_>, enabled: bool, shell: bool, files: bool) -> Result<(), CtlError> {
    let previous = {
        let mut state = app.state.lock().await;
        let previous = state.computer_use();
        state.save_computer_use(ComputerUseConfig {
            host: enabled,
            shell,
            files,
            ..previous.clone()
        })?;
        previous
    };
    if let Some(failure) = apply(app).await {
        {
            let mut state = app.state.lock().await;
            let restored = ComputerUseConfig {
                host: previous.host,
                shell: previous.shell,
                files: previous.files,
                ..state.computer_use()
            };
            if let Err(error) = state.save_computer_use(restored) {
                tracing::warn!(event = "computer_use_settings_not_restored", %error);
            }
        }
        apply(app).await;
        emit();
        return Err(failure);
    }
    emit();
    Ok(())
}

/// The host as the settings, the relay and the desktop host say now:
/// stopped, left as it is, or started; why a start failed.
pub(super) async fn apply(app: &App<'_>) -> Option<CtlError> {
    let mut lane = app.computer_use.hosted.lane.lock().await;
    // A handle whose window is gone holds settings as they were then: the
    // host is the newest handle's to move.
    if !app.computer_use.current() {
        return None;
    }
    let share = app.desktop.share().await;
    let (settings, lan_first, limits, directory, client) = {
        let state = app.state.lock().await;
        let settings = state.computer_use();
        let client = settings.host.then(|| state.relay_client());
        let config = state.get_config_status();
        (
            settings,
            config.lan_first,
            config.control_limits,
            state.desktop_config_dir(),
            client,
        )
    };
    let mut failure = None;
    let wanted = match client {
        Some(client) => match wanted(&share, &settings, lan_first, limits, directory, client).await
        {
            Ok(wanted) => Some(wanted),
            Err(error) => {
                failure = Some(error);
                None
            }
        },
        None => None,
    };
    let serving = lane.running.as_ref().map(|running| &running.desired);
    // A restarted screen may keep its name and invitation. Follow its new
    // operator pool even if that screen currently allows only watching.
    let new_room = match (&share, &lane.running) {
        (DesktopShare::Local(local), Some(running)) => {
            !running.host.shares_operators(&local.identity)
        }
        (_, Some(running)) => running.beside_screen,
        _ => false,
    };
    if new_room || serving != wanted.as_ref().map(|wanted| &wanted.desired) {
        if let Some(running) = lane.running.take()
            && let Err(error) = running.host.stop().await
        {
            tracing::warn!(event = "computer_use_host_stop_failed", %error);
        }
        if let Some(wanted) = wanted {
            match start(wanted).await {
                Ok(running) => {
                    lane.running = Some(running);
                    #[cfg(test)]
                    {
                        lane.starts += 1;
                    }
                }
                Err(error) => failure = Some(error),
            }
        }
    }
    if let Some(error) = &failure {
        tracing::warn!(event = "computer_use_host_not_started", %error);
    }
    let view = match &lane.running {
        Some(running) => {
            if let DesktopShare::Local(local) = &share
                && local.control_allowed
            {
                running.host.follow_exchange(local.exchange.clone());
            } else {
                running.host.follow_exchange(Default::default());
            }
            let invitation = running.host.invitation();
            View {
                running: true,
                service: Some(invitation.service.clone()),
                invitation: Some(invitation.encode()),
                error: None,
            }
        }
        None => View {
            error: failure
                .as_ref()
                .map(|error| (error.code(), error.to_string())),
            ..View::default()
        },
    };
    *app.computer_use.hosted.view.lock() = view;
    failure
}

/// The host the settings ask for: beside the desktop host while the screen
/// is shared, alone otherwise.
async fn wanted(
    share: &DesktopShare,
    settings: &ComputerUseConfig,
    lan_first: bool,
    limits: ControlLimits,
    directory: PathBuf,
    client: Result<Client, CtlError>,
) -> Result<Wanted, CtlError> {
    // The agents' own identity, never the shared screen's: whoever holds an
    // invitation to the screen holds its certificate's fingerprint and its
    // token, and must not be able to make the agents' invitation of them.
    // The name is the phone's, which the screen's certificate gives.
    let mut identities = blocking(move || phone::identities(&directory)).await??;
    let name = phone::default_name(&identities.screen)?;
    let (fingerprint, _) = identities
        .agents
        .grant()
        .map_err(|error| CtlError::io(error.to_string()))?;
    let desired = |desktop, allow_direct, lan_first, relay| Desired {
        service: format!("computer:{name}"),
        fingerprint,
        desktop,
        shell: settings.shell,
        files: settings.files,
        allow_direct,
        lan_first,
        relay,
    };
    if let DesktopShare::Local(local) = share {
        identities
            .agents
            .share_operators(&local.identity)
            .map_err(|e| CtlError::io(e.to_string()))?;
        return Ok(Wanted {
            desired: desired(
                local.control_allowed.then(|| local.invitation.encode()),
                local.allow_direct,
                local.lan_first,
                local.relay.identity.clone(),
            ),
            identity: identities.agents,
            client: local.relay.client.clone(),
            desktop_service: Some(local.invitation.service.clone()),
        });
    }
    identities
        .agents
        .operators()
        .set_limits(limits)
        .map_err(|e| CtlError::io(e.to_string()))?;
    let relay = HostRelay::new(client?, process_credential()?);
    Ok(Wanted {
        desired: desired(None, true, lan_first, relay.identity),
        identity: identities.agents,
        client: relay.client,
        desktop_service: None,
    })
}

async fn start(wanted: Wanted) -> Result<Running, CtlError> {
    let Wanted {
        desired,
        identity,
        client,
        desktop_service,
    } = wanted;
    let mut options = ComputerOptions::new(desired.service.clone());
    options.shell = desired.shell;
    options.files = desired.files;
    let beside_screen = desktop_service.is_some();
    options.desktop_service = desktop_service;
    options.register = RegisterOptions {
        allow_direct: desired.allow_direct,
        lan_first: desired.lan_first,
        ..Default::default()
    };
    let mut host = serve_phone(&client, &identity, options)
        .await
        .map_err(start_error)?;
    if let Some(desktop) = &desired.desktop {
        host.with_desktop(desktop.clone());
    }
    Ok(Running {
        beside_screen,
        host,
        desired,
    })
}

/// The host over this phone's accessibility service.
#[cfg(target_os = "android")]
async fn serve_phone(
    client: &Client,
    identity: &HostIdentity,
    options: ComputerOptions,
) -> Result<ComputerHost, StartError> {
    ComputerHost::start(client, identity, options).await
}

/// Where this module is only tested the native backend is another OS's:
/// the phone's own serves, over a bridge no service attached to.
#[cfg(not(target_os = "android"))]
async fn serve_phone(
    client: &Client,
    identity: &HostIdentity,
    options: ComputerOptions,
) -> Result<ComputerHost, StartError> {
    ComputerHost::start_with(
        client,
        identity,
        options,
        pb_mapper_computer_android::AndroidComputer::new,
    )
    .await
}

fn start_error(error: StartError) -> CtlError {
    let message = error.to_string();
    match error {
        StartError::Register(error) => sdk_error(error),
        StartError::NotReady => CtlError::timeout(message),
        StartError::InvalidService(_) => CtlError::invalid_argument(message),
        StartError::Identity(_) | StartError::Listen(_) => CtlError::io(message),
        StartError::Backend(failure) if failure.kind == FailureKind::PermissionDenied => {
            CtlError::new(ErrorCode::PermissionMissing, message)
        }
        StartError::Backend(_) => CtlError::io(message),
    }
}

/// STATUS, in the shape every platform answers.
async fn status(app: &App<'_>) -> Value {
    let settings = app.state.lock().await.computer_use();
    let view = app.computer_use.hosted.view.lock().clone();
    let (error, error_code) = match &view.error {
        Some((code, message)) => (json!(message), json!(code)),
        None => (Value::Null, Value::Null),
    };
    json!({
        "supported": {"host": true, "gateway": false, "remember": false},
        "host": {
            "enabled": settings.host,
            "running": view.running,
            "service": view.service,
            "invitation": view.invitation,
            "shell": settings.shell,
            "files": settings.files,
            "blocked": null,
            "accessibility": pb_mapper_computer_android::service_on(),
            "error": error,
            "error_code": error_code,
        },
        "gateway": {"enabled": false, "running": false, "port": DEFAULT_GATEWAY_PORT,
            "url": null, "mcp_url": null, "token": null, "error": null, "error_code": null},
        "computers": [],
        "added": "available",
    })
}

/// The app's own hooks, where a phone's host is the app's computer use.
#[cfg(target_os = "android")]
mod hooks {
    use super::{App, ComputerUse, DesktopState, PbMapperState, Request, apply, emit, serve};
    use crate::error::CtlError;
    use crate::handle::PbMapperHandle;
    use serde_json::Value;

    fn app(handle: &PbMapperHandle) -> App<'_> {
        App {
            computer_use: &handle.computer_use,
            desktop: &handle.desktop,
            state: &handle.state,
        }
    }

    pub(crate) async fn call(handle: &PbMapperHandle, request: Request) -> Result<Value, CtlError> {
        serve(&app(handle), request).await
    }

    /// The desktop host started, stopped or changed its control: the host
    /// goes beside it, or stands alone again.
    pub(crate) async fn desktop_host_changed(handle: &PbMapperHandle) {
        apply(&app(handle)).await;
        emit();
    }

    /// Agents keep the phone through an op that takes a viewer's control
    /// away: they have a switch of their own.
    pub(crate) async fn withdrawing<T>(_: &PbMapperHandle, op: impl Future<Output = T>) -> T {
        op.await
    }

    pub(crate) async fn computers_changed(_: &PbMapperHandle) {}

    /// The relay settings were saved: a host on another relay session moves,
    /// one that could not start is tried again, and one the save left where
    /// it is stays.
    pub(crate) async fn relay_changed(handle: &PbMapperHandle) {
        apply(&app(handle)).await;
        emit();
    }

    /// The owner or Android ended the screen share, and the desktop host
    /// stopped with it: the host that went beside it stands alone again.
    pub(crate) async fn screen_share_ended(
        computer_use: &ComputerUse,
        desktop: &DesktopState,
        state: &tokio::sync::Mutex<PbMapperState>,
    ) {
        let app = App {
            computer_use,
            desktop,
            state,
        };
        apply(&app).await;
        emit();
    }
}

#[cfg(target_os = "android")]
pub(crate) use hooks::{
    call, computers_changed, desktop_host_changed, relay_changed, screen_share_ended, withdrawing,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use crate::test_support::{TempRoot, test_handle};
    use pb_mapper_computer_proto::ComputerInvitation;
    use pb_mapper_core::test_support::{PROCESS_CREDENTIAL_TEST_LOCK, TEST_ADMIN_KEY};

    /// The settings with no credential in them: nothing reaches a relay.
    const NO_KEY: &str = "";

    /// The phone's host as STATUS shows it.
    fn host(status: &Value) -> &Value {
        &status["host"]
    }

    /// The host stands alone under the agents' identity, is left running by
    /// a save that changes nothing it serves, started again when what it
    /// serves changes, and tried again once settings it could not start
    /// under are put right.
    #[test]
    fn the_phones_host_starts_only_when_what_it_serves_changes() {
        let _credential = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
        let root = TempRoot::new("phone-computer-use");
        let handle = test_handle(root.path());
        let computer_use = ComputerUse::default();
        let app = App {
            computer_use: &computer_use,
            desktop: &handle.desktop,
            state: &handle.state,
        };
        handle.runtime.block_on(async {
            let relay = &pb_mapper_testkit::Relay::start("phone-computer-use").await;
            // The relay settings saved as the window saves them: over what
            // is saved, computer use's own switches among it.
            let save = |key: &'static str| async move {
                let mut state = app.state.lock().await;
                let saved = state.get_config_status();
                let config = AppConfig {
                    server_address: relay.addr().to_string(),
                    msg_header_key: key.into(),
                    ..saved
                };
                state.update_config(config).unwrap();
            };
            let starts = || async { app.computer_use.hosted.lane.lock().await.starts };
            let on = |files| Request::SetHost {
                enabled: true,
                shell: false,
                files,
            };

            // The settings hold no credential yet: the switch stays off,
            // and nothing is published.
            save(NO_KEY).await;
            assert!(serve(&app, on(false)).await.is_err());
            let off = serve(&app, Request::Status {}).await.unwrap();
            assert_eq!(host(&off)["enabled"], false);
            assert_eq!(host(&off)["accessibility"], false);

            save(TEST_ADMIN_KEY).await;
            let status = serve(&app, on(false)).await.unwrap();
            assert_eq!(host(&status)["running"], true);
            let service = host(&status)["service"].as_str().unwrap().to_string();
            assert!(service.starts_with("computer:android-"), "{service}");
            let text = host(&status)["invitation"].as_str().unwrap();
            let invitation = ComputerInvitation::decode(text).unwrap();
            assert_eq!(invitation.service, service);
            // The screen is not shared: no desktop to fall back to.
            assert_eq!(invitation.desktop, None);
            assert_eq!(starts().await, 1);

            // The same settings saved again, and the hooks that follow a
            // save and a desktop op, leave the agents' sessions alone.
            save(TEST_ADMIN_KEY).await;
            assert!(apply(&app).await.is_none());
            assert_eq!(starts().await, 1);

            // What it serves changed: started again, under the same name.
            let status = serve(&app, on(true)).await.unwrap();
            assert_eq!(host(&status)["service"], service);
            assert_eq!(starts().await, 2);

            // The settings lose their credential: the host stops and says
            // why; put right, it starts without the switch being touched.
            save(NO_KEY).await;
            assert!(apply(&app).await.is_some());
            let status = serve(&app, Request::Status {}).await.unwrap();
            assert_eq!(host(&status)["running"], false);
            assert_eq!(host(&status)["enabled"], true);
            assert!(host(&status)["error"].is_string());
            save(TEST_ADMIN_KEY).await;
            assert!(apply(&app).await.is_none());
            let status = serve(&app, Request::Status {}).await.unwrap();
            assert_eq!(host(&status)["running"], true);
            assert_eq!(host(&status)["service"], service);

            // Beside a shared screen its owner renamed, the host keeps the
            // phone's own name, so an agent's invitation stays good as
            // sharing starts and stops; it carries that screen's invitation
            // while its viewers may control it.
            let (settings, directory, client) = {
                let state = app.state.lock().await;
                let client = state.relay_client().unwrap();
                (state.computer_use(), state.desktop_config_dir(), client)
            };
            let identities = phone::identities(&directory).unwrap();
            let identity = identities.screen.clone();
            let shared = identity.invitation("desktop:my-phone".into()).unwrap();
            let share = |control_allowed| {
                DesktopShare::Local(Box::new(crate::desktop::LocalShare {
                    exchange: Default::default(),
                    identity: identity.clone(),
                    invitation: shared.clone(),
                    control_allowed,
                    allow_direct: true,
                    lan_first: true,
                    relay: HostRelay::new(client.clone(), process_credential().unwrap()),
                }))
            };
            let beside = |control| {
                let (share, directory, client) =
                    (share(control), directory.clone(), client.clone());
                let settings = &settings;
                async move {
                    wanted(
                        &share,
                        settings,
                        true,
                        ControlLimits::default(),
                        directory,
                        Ok(client),
                    )
                    .await
                    .unwrap()
                }
            };
            let controlled = beside(true).await;
            assert_eq!(controlled.desired.service, service);
            assert_eq!(controlled.desired.desktop, Some(shared.encode()));
            assert_eq!(
                controlled.desktop_service.as_deref(),
                Some("desktop:my-phone")
            );
            assert_eq!(beside(false).await.desired.desktop, None);
            // Whoever holds the screen's invitation holds neither the
            // agents' certificate nor their token, shared or not: the
            // agents' host refuses it.
            assert_ne!(invitation.fingerprint, shared.fingerprint);
            assert_ne!(controlled.desired.fingerprint, shared.fingerprint);
            let (_, viewers_token) = identities.screen.grant().unwrap();
            assert!(identities.agents.token_matches(&invitation.token));
            assert!(!identities.agents.token_matches(&viewers_token));
            assert!(!identities.screen.token_matches(&invitation.token));

            let off = Request::SetHost {
                enabled: false,
                shell: false,
                files: true,
            };
            let status = serve(&app, off).await.unwrap();
            assert_eq!(host(&status)["running"], false);
            let unsupported = serve(&app, Request::ResetToken {}).await.unwrap_err();
            assert_eq!(unsupported.code(), ErrorCode::Unsupported);

            // The app's window is made again: a new handle over the same
            // host. The handle left behind, whatever its settings still
            // say, neither starts the host nor stops it; the new one does.
            let newer = ComputerUse::over(&computer_use.hosted);
            let newest = App {
                computer_use: &newer,
                desktop: &handle.desktop,
                state: &handle.state,
            };
            let started = starts().await;
            let stale = serve(&app, on(false)).await.unwrap();
            assert_eq!(host(&stale)["running"], false);
            assert_eq!(starts().await, started);
            assert!(apply(&newest).await.is_none());
            assert_eq!(starts().await, started + 1);
            let off = Request::SetHost {
                enabled: false,
                shell: false,
                files: false,
            };
            serve(&app, off).await.unwrap();
            let status = serve(&newest, Request::Status {}).await.unwrap();
            assert_eq!(host(&status)["running"], true);
            assert!(apply(&newest).await.is_none());
            let status = serve(&newest, Request::Status {}).await.unwrap();
            assert_eq!(host(&status)["running"], false);
        });
    }
}
