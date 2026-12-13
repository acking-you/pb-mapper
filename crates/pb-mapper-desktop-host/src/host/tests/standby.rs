//! Standby sessions at the host: no slot and no keyframe until one takes its pair's place.
use super::*;

/// A one-pixel H.264 desktop that counts the IDRs it was asked for, and
/// whose display offers two modes: the one it was changed to, and how often
/// it was asked to put the display back.
#[derive(Default)]
struct Modes {
    keyframes: AtomicU32,
    current: Mutex<Option<crate::Mode>>,
    restores: AtomicU32,
}

const ORIGINAL: crate::Mode = crate::Mode {
    width: 20,
    height: 20,
};

const SMALLER: crate::Mode = crate::Mode {
    width: 10,
    height: 10,
};

struct ModesBackend(Arc<Modes>);

impl crate::Backend for ModesBackend {
    fn display(&mut self) -> Result<crate::Display> {
        let mode = self.0.current.lock().unwrap_or(ORIGINAL);
        Ok(crate::Display {
            id: 1,
            name: "modes".into(),
            x: 0,
            y: 0,
            width: mode.width,
            height: mode.height,
        })
    }
    fn describe(&mut self, _: bool) -> Result<crate::Description> {
        Ok(crate::Description {
            display: self.display()?,
            caps: BackendCaps {
                display_modes: true,
                ..BackendCaps::default()
            },
        })
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn capture_video(
        &mut self,
        _: &crate::DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        _: crate::VideoRate,
    ) -> Result<Option<crate::EncodedFrame>> {
        if keyframe {
            self.0.keyframes.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Some(crate::EncodedFrame {
            format: crate::VideoFormat {
                codec,
                width: 10,
                height: 10,
                keyframe,
                ..crate::VideoFormat::default()
            },
            bytes: vec![1],
        }))
    }
    fn input(&mut self, _: &crate::Input) -> Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
    fn display_modes(&mut self, _: &crate::DesktopContext) -> Result<Option<crate::ModeList>> {
        Ok(Some(crate::ModeList {
            current: self.0.current.lock().unwrap_or(ORIGINAL),
            original: ORIGINAL,
            supported: vec![ORIGINAL, SMALLER],
        }))
    }
    fn set_display_mode(&mut self, _: &crate::DesktopContext, mode: crate::Mode) -> Result<()> {
        *self.0.current.lock() = Some(mode);
        Ok(())
    }
    fn restore_display_mode(&mut self) -> Result<bool> {
        self.0.restores.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .0
            .current
            .lock()
            .take()
            .is_some_and(|mode| mode != ORIGINAL))
    }
}

/// A host of `ModesBackend` that allows control, on a relay of its own.
async fn modes_host(name: &str) -> (pb_mapper_testkit::Relay, Client, Host, Arc<Modes>) {
    let relay = pb_mapper_testkit::Relay::start(name).await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let modes = Arc::new(Modes::default());
    let backend = modes.clone();
    let mut options = options();
    options.allow_control = true;
    let host = Host::builder(options)
        .identity(HostIdentity::generate_paired().unwrap())
        .backend(move || Ok(ModesBackend(backend.clone())))
        .start(&client)
        .await
        .unwrap();
    (relay, client, host, modes)
}

fn standby_capabilities() -> Vec<String> {
    vec![
        crate::protocol::CAPABILITY_STANDBY.to_owned(),
        crate::protocol::CAPABILITY_DISPLAY_MODE.to_owned(),
    ]
}

/// The ticket an `Accepted` carries, if any.
fn ticket(answer: &HostMessage) -> Option<String> {
    match answer {
        HostMessage::Accepted { ticket, .. } => ticket.clone(),
        other => panic!("{other:?}"),
    }
}

/// A pair's session gets a ticket only when its viewer listed `standby`.
/// A standby that presents it, after the token, gets no ticket and no slot:
/// it shows in no status, causes no keyframe and is sent no picture. A
/// ticket no pair holds is denied, even beside the right token, and so is
/// the right ticket beside a wrong token; a pair holds one standby at most.
/// A resumed standby takes its pair's place: its first unit is an IDR, and
/// the session it replaced ends without a word. The ticket goes with the
/// place, for the next standby.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standby_takes_no_slot_and_no_keyframe_until_it_takes_its_pairs_place() {
    let (_relay, client, host, modes) = modes_host("desktop-standby").await;
    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let h264 = || vec![VideoCodec::H264];

    let (plain, answer) = authenticate(&client, &invitation, token.clone(), h264()).await;
    assert_eq!(ticket(&answer), None);
    drop(plain);
    until(|| host.status().viewer.is_none()).await;

    let (live, answer) = authenticate_with(
        &client,
        &invitation,
        token.clone(),
        h264(),
        standby_capabilities(),
    )
    .await;
    let pair = ticket(&answer).unwrap();
    assert_eq!(pair.len(), 43, "{pair}");
    let live = Scripted::start(live);
    until(|| !live.videos().is_empty()).await;
    let standby_as = |token: String, ticket: &str| {
        authenticate_as(
            &client,
            &invitation,
            token,
            h264(),
            standby_capabilities(),
            Some(ticket.to_owned()),
        )
    };

    let (standby, answer) = standby_as(token.clone(), &pair).await;
    assert_eq!(ticket(&answer), None);
    let standby = Scripted::start(standby);
    let keyframes = modes.keyframes.load(Ordering::SeqCst);
    let (_, answer) = standby_as(token.clone(), &pair).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Busy));
    let (_, answer) = standby_as(token.clone(), &"A".repeat(43)).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));
    let (_, answer) = standby_as("A".repeat(token.len()), &pair).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(host.status().viewers.len(), 1);
    assert!(standby.videos().is_empty());
    assert!(standby.last_state().is_some());
    assert_eq!(modes.keyframes.load(Ordering::SeqCst), keyframes);
    let units = live.videos().len();
    until(|| live.videos().len() > units).await;

    standby.send(ViewerMessage::Resume {});
    until(|| !standby.videos().is_empty()).await;
    assert!(standby.videos()[0], "{:?}", standby.videos());
    until(|| live.closed()).await;
    assert!(!live.stopped());
    assert_eq!(host.status().viewers.len(), 1);
    assert!(modes.keyframes.load(Ordering::SeqCst) > keyframes);

    // The ticket went with the place.
    let (next, answer) = standby_as(token, &pair).await;
    assert_eq!(ticket(&answer), None);
    // The matching ticket is still only half the authorization. A guest
    // cannot stand by for an agent. Taking over that agent ends both links
    // without ending the other pair, even though it shares the room.
    use pb_mapper_desktop_access::{Action, Command, Outcome, Role};
    let owner = host.issue_invitation(Role::Owner).unwrap();
    let agent = host.issue_invitation(Role::Agent).unwrap();
    let stills = || {
        vec![
            crate::protocol::CAPABILITY_STANDBY.to_owned(),
            crate::protocol::CAPABILITY_STILLS.to_owned(),
            crate::protocol::CAPABILITY_ACCESS.to_owned(),
        ]
    };
    let (primary, answer) =
        authenticate_with(&client, &agent, agent.token_text(), vec![], stills()).await;
    let agent_pair = ticket(&answer).unwrap();
    let primary = Scripted::start(primary);
    let backup = |token| {
        authenticate_as(
            &client,
            &agent,
            token,
            vec![],
            stills(),
            Some(agent_pair.clone()),
        )
    };
    let (_, answer) = backup(invitation.token_text()).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));
    let (secondary, answer) = backup(agent.token_text()).await;
    assert_eq!(ticket(&answer), None);
    let secondary = Scripted::start(secondary);
    until(|| {
        primary.last_state().is_some_and(|s| s.access.is_some()) && secondary.last_state().is_some()
    })
    .await;
    // This old primary speaks scoped_control only. It must still appear
    // to newer observers as the connected owner of its reserved pointer.
    let access = primary.last_state().unwrap().access.unwrap();
    until(|| {
        host.operators()
            .operators
            .iter()
            .any(|m| m.participant == access.participant && m.connected)
    })
    .await;
    let revision = access.revision;
    let receipt = pb_mapper_desktop_viewer::Viewer::manage(
        &client,
        &owner,
        ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        },
        Command {
            action: Action::TakeOver,
            expected: revision,
            request: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(receipt.outcome, Outcome::Applied);
    until(|| primary.closed() && secondary.closed()).await;
    assert_eq!(host.status().viewers.len(), 1);
    assert!(!standby.closed());
    let (_, answer) = backup(agent.token_text()).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));
    drop((next, standby, live));
    host.stop().await.unwrap();
}
