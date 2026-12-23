//! Host authorization over both services of a single shared computer.
use super::*;

/// A full room must not prevent an owner from retiring the same grant's
/// native work and stills. A spectator retains video but cannot do either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_owner_can_take_over_both_services_in_a_full_room() {
    use pb_mapper_computer_proto::{InputReply, Request};
    use pb_mapper_desktop_proto::{
        Invitation, VideoCodec,
        access::{Action as Manage, Command, Outcome, Phase, Role},
    };
    use pb_mapper_desktop_viewer::{ConnectError, Viewer, ViewerConfig};

    let machine = with_identity(
        "computer-owner",
        Vec::new(),
        HostIdentity::generate_paired().unwrap(),
    )
    .await;
    let client = Client::from_credential(
        machine._relay.addr().to_string(),
        admin_credential(),
        true,
        None,
    );
    let host = &machine.desktop;
    let guest = host.invitation();
    let owner = host.issue_invitation(Role::Owner).unwrap();
    let other = host.issue_invitation(Role::Owner).unwrap();
    let agent = host.issue_invitation(Role::Agent).unwrap();
    let current = Command {
        action: Manage::Status,
        expected: 0,
        request: 0,
    };
    let fake = Invitation::decode_viewer(&guest.encode().replacen("pbd1.", "pbo1.", 1)).unwrap();
    assert!(matches!(
        Viewer::manage(&client, &fake, relay_only(), current).await,
        Err(ConnectError::Denied)
    ));
    assert_eq!(
        machine.driver.info().await.unwrap_err().kind,
        FailureKind::PermissionDenied
    );
    let mut native = machine.computer.invitation().clone();
    native.token = agent.token_text();
    native.desktop = Some(agent.encode());
    let driver = Arc::new(Driver::new(client.clone(), relay_only(), Some(native), None).unwrap());
    let picture = driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    let config = ViewerConfig::new(vec![VideoCodec::Jpeg]);
    let mut guests = Vec::new();
    for _ in 0..3 {
        guests.push(
            Viewer::connect(&client, guest, relay_only(), config.clone())
                .await
                .unwrap(),
        );
    }
    guests[0].request_control(true).unwrap();
    let status = Viewer::manage(&client, &owner, relay_only(), current)
        .await
        .unwrap();
    assert_eq!(status.access.phase, Phase::Agent);

    // A passive viewer sees the same applied point as the host on both
    // paths, including a resized desktop capture and a cropped native one.
    use pb_mapper_computer_proto::activity::{Kind, Source};
    let mut observed = guests[0].watch(Duration::from_millis(25));
    for (capture, source, x, y, pixel) in [
        (
            Some(picture.capture),
            Source::Desktop,
            815.0,
            450.0,
            (978, 540),
        ),
        (None, Source::Native, 10.0, 4.0, (1020, 8)),
    ] {
        let capture = match capture {
            Some(id) => id,
            None => {
                driver
                    .screenshot(Default::default(), Via::Native)
                    .await
                    .unwrap()
                    .capture
            }
        };
        driver
            .click(Target::Pixel { x, y }, MouseButton::Left, 1, Some(capture))
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(5),
            observed.wait_for(|s| {
                s.agent_activity
                    .is_some_and(|a| a.source == source && a.kind == Kind::Click)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let marker = guests[0].view().agent_activity.unwrap();
        assert_eq!(marker.participant, status.access.agent);
        let at = marker.position.unwrap();
        assert_eq!((at.x, at.y), pixel);
        assert_eq!(guests[0].view().peer_count, 0);
        if source == Source::Native {
            assert_eq!(
                driver.session_state().agent_activity.unwrap().position,
                Some(at)
            );
        }
    }
    machine.seen.actions.lock().unwrap().clear();
    #[cfg(unix)]
    driver
        .spawn(pb_mapper_computer_proto::SpawnRequest {
            command: "sleep 30".into(),
            shell: pb_mapper_computer_proto::Shell::Sh,
            ..Default::default()
        })
        .await
        .unwrap();
    let pending = driver.clone();
    let typing = tokio::spawn(async move {
        pending
            .remote()
            .unwrap()
            .call::<InputReply>(
                &Request::Input(InputRequest {
                    actions: vec![
                        Action::Button {
                            button: MouseButton::Left,
                            down: true,
                        },
                        Action::Wait { ms: 10_000 },
                        Action::Type {
                            text: "must never run".into(),
                        },
                    ],
                }),
                &[],
                Duration::from_secs(30),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        while machine.seen.actions.lock().unwrap().is_empty()
            || host.status().viewers.len() != 4
            || !host
                .status()
                .viewers
                .iter()
                .any(|viewer| viewer.control_requested)
            || guests[0].status().access.is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!guests[0].status().control_allowed);
    let takeover = Command {
        action: Manage::TakeOver,
        expected: status.access.revision,
        request: 17,
    };
    let (a, b) = tokio::join!(
        Viewer::manage(&client, &owner, relay_only(), takeover),
        Viewer::manage(&client, &other, relay_only(), takeover)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let (winner, applied, lost) = if a.outcome == Outcome::Conflict {
        (&other, b, a)
    } else {
        (&owner, a, b)
    };
    assert_eq!(lost.outcome, Outcome::Conflict);
    assert_eq!(applied.outcome, Outcome::Applied, "{applied:?}");
    assert!(applied.access.controls());
    #[cfg(unix)]
    assert_eq!(applied.access.tasks.unwrap().cancelled, 1);
    assert_eq!(
        Viewer::manage(&client, winner, relay_only(), takeover)
            .await
            .unwrap()
            .outcome,
        Outcome::Applied
    );
    assert!(typing.await.unwrap().is_err());
    assert_eq!(
        *machine.seen.actions.lock().unwrap(),
        [
            Action::Button {
                button: MouseButton::Left,
                down: true
            },
            Action::Button {
                button: MouseButton::Left,
                down: false
            },
        ]
    );
    assert_eq!(
        driver
            .screenshot(Default::default(), Via::Auto)
            .await
            .unwrap_err()
            .kind,
        FailureKind::Revoked
    );
    assert!(matches!(
        Viewer::connect_stills(&client, &agent, relay_only()).await,
        Err(ConnectError::Denied)
    ));
    let viewer = Viewer::connect(&client, winner, relay_only(), config)
        .await
        .unwrap();
    viewer.request_control(true).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !viewer.status().controlling
            || guests
                .iter()
                .any(|g| g.status().access.is_none_or(|a| a.phase != Phase::Owner))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(host.status().viewers.len(), 4);
    assert!(
        guests
            .iter()
            .all(|viewer| viewer.view().agent_activity.is_none())
    );
    assert!(host.issue_invitation(Role::Agent).is_err());
    let released = Viewer::manage(
        &client,
        winner,
        relay_only(),
        Command {
            action: Manage::Release,
            expected: applied.access.revision,
            request: 18,
        },
    )
    .await
    .unwrap();
    assert_eq!(released.outcome, Outcome::Applied);
    let next = host.issue_invitation(Role::Agent).unwrap();
    assert_ne!(next.encode(), agent.encode());

    // The OS refuses a release. A second agent cannot start and no
    // owner can type until the claimant explicitly acknowledges cleanup.
    let mut native = machine.computer.invitation().clone();
    native.token = next.token_text();
    let second = Driver::new(client.clone(), relay_only(), Some(native), None).unwrap();
    second
        .remote()
        .unwrap()
        .call::<InputReply>(
            &Request::Input(InputRequest {
                actions: vec![Action::Button {
                    button: MouseButton::Left,
                    down: true,
                }],
            }),
            &[],
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    machine.seen.secure.store(true, Ordering::Release);
    let revision = Viewer::manage(&client, winner, relay_only(), current)
        .await
        .unwrap()
        .access
        .revision;
    let claim = Command {
        action: Manage::TakeOver,
        expected: revision,
        request: 19,
    };
    let failed = Viewer::manage(&client, winner, relay_only(), claim)
        .await
        .unwrap();
    assert_eq!(failed.outcome, Outcome::Unconfirmed);
    assert!(!failed.access.controls());
    assert!(host.issue_invitation(Role::Agent).is_err());
    let ack = Command {
        action: Manage::Release,
        expected: failed.access.revision,
        request: 20,
    };
    let recovered = Viewer::manage(&client, winner, relay_only(), ack)
        .await
        .unwrap();
    assert_eq!(recovered.access.phase, Phase::Watching);
    assert_eq!(
        Viewer::manage(&client, winner, relay_only(), claim)
            .await
            .unwrap()
            .outcome,
        Outcome::Unconfirmed
    );
    assert!(host.issue_invitation(Role::Agent).is_ok());
    second.close().await;
    driver.close().await;
    viewer.stop().await.unwrap();
    for guest in guests {
        guest.stop().await.unwrap();
    }
    machine.stop().await;
}

fn present(viewer: &pb_mapper_desktop_viewer::Viewer) -> tokio::task::JoinHandle<()> {
    use pb_mapper_desktop_viewer::Pull;
    let sink = viewer.video_sink().attach().unwrap();
    tokio::task::spawn_blocking(move || {
        loop {
            match sink.next(Duration::from_millis(200), 4 << 20) {
                Pull::Unit(unit) => {
                    sink.presented(unit.generation, unit.frame_id);
                }
                Pull::Closed => break,
                _ => {}
            }
        }
    })
}

/// `viewer`'s status once `ready`. Read rather than watched: `fresh` moves
/// with every frame, so a watch never wakes for it, and a picture presented
/// after the last change would be waited for in vain.
async fn until(
    viewer: &pb_mapper_desktop_viewer::Viewer,
    ready: impl Fn(&pb_mapper_desktop_viewer::ViewerStatus) -> bool,
) -> pb_mapper_desktop_viewer::ViewerStatus {
    loop {
        let status = viewer.status();
        if ready(&status) {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Ordinary sharing has no handover. Both video viewers and both native
/// agents retain their own point, even after another source moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_and_agents_control_an_ordinary_share_together() {
    use pb_mapper_desktop_proto::{VideoCodec, access::OperatorKind};
    use pb_mapper_desktop_viewer::{Viewer, ViewerConfig};

    let machine = machine("computer-together", Vec::new()).await;
    let client = Client::from_credential(
        machine._relay.addr().to_string(),
        admin_credential(),
        true,
        None,
    );
    let other = Driver::new(
        client.clone(),
        relay_only(),
        Some(machine.computer.invitation().clone()),
        None,
    )
    .unwrap();
    let join = async || {
        let viewer = Viewer::connect(
            &client,
            machine.desktop.invitation(),
            relay_only(),
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await
        .unwrap();
        let video = present(&viewer);
        until(&viewer, |s| s.control_allowed && s.fresh).await;
        viewer.request_control(true).unwrap();
        until(&viewer, |s| s.controlling && s.fresh).await;
        (viewer, video)
    };
    tokio::time::timeout(Duration::from_secs(12), async {
        let (first, a) = join().await;
        let (second, b) = join().await;
        let mut changes = second.watch(Duration::from_millis(20));
        for (viewer, x, agent) in [
            (&first, 100, machine.driver.as_ref()),
            (&second, 200, &other),
        ] {
            viewer
                .input(viewer.view().generation, &[Input::Move { x, y: 300 }])
                .unwrap();
            let shot = agent
                .screenshot(Default::default(), Via::Native)
                .await
                .unwrap();
            agent
                .click(
                    Target::Pixel {
                        x: f64::from(x) / 10.0,
                        y: 20.0,
                    },
                    MouseButton::Left,
                    1,
                    Some(shot.capture),
                )
                .await
                .unwrap();
        }
        let snapshot = changes
            .wait_for(|s| {
                s.operators.as_ref().is_some_and(|v| {
                    v.roster.operators.len() == 4
                        && v.roster
                            .operators
                            .iter()
                            .all(|op| op.connected && op.position.is_some())
                })
            })
            .await
            .unwrap();
        let view = snapshot.operators.as_ref().unwrap();
        let mut positions: Vec<_> = view
            .roster
            .operators
            .iter()
            .map(|op| {
                let point = op.position.unwrap();
                (op.kind == OperatorKind::Agent, point.x, point.y)
            })
            .collect();
        positions.sort_unstable();
        assert_eq!(
            positions,
            [
                (false, 100, 300),
                (false, 200, 300),
                (true, 1020, 40),
                (true, 1040, 40)
            ]
        );
        assert!(first.status().controlling && snapshot.controlling);
        drop(snapshot);
        first.request_control(false).unwrap();
        other.close().await;
        drop(
            changes
                .wait_for(|s| {
                    s.controlling
                        && s.operators
                            .as_ref()
                            .is_some_and(|v| v.roster.operators.len() == 2)
                })
                .await
                .unwrap(),
        );
        first.stop().await.unwrap();
        second.stop().await.unwrap();
        a.await.unwrap();
        b.await.unwrap();
    })
    .await
    .unwrap();
    machine.stop().await;
}

/// The human's first real event interrupts the other GUI lane. The
/// same connections survive, but old coordinates and unfinished input
/// never do. Focus loss, a secure screen and owner departure close a turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_input_requires_a_new_turn_and_a_new_picture() {
    use pb_mapper_computer_proto::{Captured, InputReply, Request};
    use pb_mapper_desktop_proto::{
        VideoCodec,
        access::{Action as Manage, Command, Outcome, PauseReason, Role},
    };
    use pb_mapper_desktop_viewer::{Pull, Viewer, ViewerConfig};

    let machine = with_identity(
        "computer-shared",
        Vec::new(),
        HostIdentity::generate_paired().unwrap(),
    )
    .await;
    let client = Client::from_credential(
        machine._relay.addr().to_string(),
        admin_credential(),
        true,
        None,
    );
    let owner = machine.desktop.issue_invitation(Role::Owner).unwrap();
    let agent = machine.desktop.issue_invitation(Role::Agent).unwrap();
    let viewer = Viewer::connect(
        &client,
        &owner,
        relay_only(),
        ViewerConfig::new(vec![VideoCodec::Jpeg]),
    )
    .await
    .unwrap();
    let video = present(&viewer);
    let mut native = machine.computer.invitation().clone();
    native.token = agent.token_text();
    native.desktop = Some(agent.encode());
    let driver = Arc::new(Driver::new(client.clone(), relay_only(), Some(native), None).unwrap());
    let mut changes = viewer.watch(Duration::from_millis(25));
    let manage = async |action, expected| {
        let receipt = Viewer::manage(
            &client,
            &owner,
            relay_only(),
            Command {
                action,
                expected,
                request: expected,
            },
        )
        .await
        .unwrap();
        assert_eq!(receipt.outcome, Outcome::Applied, "{receipt:?}");
        receipt.access.revision
    };
    // Applied advances the revision. Before sending input, also wait for
    // the desktop thread to release the previous turn's held input.
    let active = |revision| {
        move |s: &pb_mapper_desktop_viewer::ViewerStatus| {
            s.access
                .filter(|a| a.revision == revision && a.controls())
                .and_then(|a| a.collaboration)
                .is_some_and(|c| c.paused.is_none() && !c.draining)
        }
    };
    let paused = |reason| {
        move |s: &pb_mapper_desktop_viewer::ViewerStatus| {
            s.access
                .and_then(|a| a.collaboration)
                .is_some_and(|c| c.paused == Some(reason) && !c.draining)
        }
    };
    tokio::time::timeout(Duration::from_secs(25), async {
        let revision = until(&viewer, |s| s.fresh && s.access.is_some())
            .await
            .access
            .unwrap()
            .revision;
        // Hidden owners cannot start supervised input via a separate
        // management connection. Resume video before authorizing a turn.
        viewer.pause();
        while !machine.desktop.status().viewer.is_some_and(|v| v.paused) {
            tokio::task::yield_now().await;
        }
        let hidden = Viewer::manage(
            &client,
            &owner,
            relay_only(),
            Command {
                action: Manage::Share { seconds: 120 },
                expected: revision,
                request: 67,
            },
        )
        .await
        .unwrap();
        assert_eq!(hidden.outcome, Outcome::Conflict);
        viewer.resume();
        until(&viewer, |s| s.fresh).await;
        let shared = manage(Manage::Share { seconds: 120 }, revision).await;
        drop(changes.wait_for(active(shared)).await.unwrap());
        viewer.request_control(true).unwrap();
        until(&viewer, |s| s.fresh && s.controlling).await;
        // Sharing is unavailable to a supervised agent. Even when it
        // is the first native call, refusing it must leave the approved
        // turn intact for the screenshot and input below.
        assert!(matches!(
            driver.exchange().unwrap().snapshot(None).await,
            Err(pb_mapper_exchange::Error::Refused(
                pb_mapper_exchange::Refusal::NoControl
            ))
        ));
        let status = Viewer::manage(
            &client,
            &owner,
            relay_only(),
            Command {
                action: Manage::SharedStatus,
                expected: 0,
                request: 0,
            },
        )
        .await
        .unwrap();
        assert_eq!(status.access.revision, shared);
        assert!(
            status
                .access
                .collaboration
                .is_some_and(|turn| turn.paused.is_none())
        );
        let before = driver
            .screenshot(Default::default(), Via::Native)
            .await
            .unwrap();
        let (captured, _) = driver
            .remote()
            .unwrap()
            .call::<Captured>(
                &Request::Screenshot(Default::default()),
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let pending = driver.clone();
        let press = |down| Action::Button {
            button: MouseButton::Left,
            down,
        };
        let typing = tokio::spawn(async move {
            pending
                .remote()
                .unwrap()
                .call::<InputReply>(
                    &Request::InputAt {
                        target: captured.target.unwrap(),
                        input: InputRequest {
                            actions: vec![
                                press(true),
                                Action::Wait { ms: 10_000 },
                                Action::Type {
                                    text: "never append this".into(),
                                },
                            ],
                        },
                    },
                    &[],
                    Duration::from_secs(15),
                )
                .await
        });
        while machine.seen.actions.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        viewer
            .input(viewer.view().generation, &[Input::Move { x: 411, y: 202 }])
            .unwrap();
        let paused_at = changes
            .wait_for(paused(PauseReason::Input))
            .await
            .unwrap()
            .access
            .unwrap()
            .revision;
        assert_eq!(
            typing.await.unwrap().unwrap_err().into_failure().kind,
            FailureKind::Partial
        );
        assert_eq!(
            *machine.seen.actions.lock().unwrap(),
            [press(true), press(false)]
        );
        while !machine
            .desktop_input
            .lock()
            .unwrap()
            .iter()
            .any(|i| matches!(i, Input::Move { x: 411, y: 202 }))
        {
            tokio::task::yield_now().await;
        }
        let click = async |id| {
            driver
                .click(
                    Target::Pixel { x: 20.0, y: 10.0 },
                    MouseButton::Left,
                    1,
                    Some(id),
                )
                .await
        };
        assert_eq!(
            click(before.capture).await.unwrap_err().kind,
            FailureKind::ControlDenied
        );
        let resumed = manage(Manage::Resume, paused_at).await;
        drop(changes.wait_for(active(resumed)).await.unwrap());
        assert_eq!(
            click(before.capture).await.unwrap_err().kind,
            FailureKind::Stale
        );
        let fresh = driver
            .screenshot(Default::default(), Via::Native)
            .await
            .unwrap();
        click(fresh.capture).await.unwrap();
        machine.seen.focus_changed.store(true, Ordering::Release);
        assert_eq!(
            click(fresh.capture).await.unwrap_err().kind,
            FailureKind::Stale
        );
        assert_eq!(machine.seen.actions.lock().unwrap().len(), 3);
        let focus = changes
            .wait_for(paused(PauseReason::Focus))
            .await
            .unwrap()
            .access
            .unwrap()
            .revision;
        let resumed = manage(Manage::Resume, focus).await;
        drop(changes.wait_for(active(resumed)).await.unwrap());
        machine.seen.secure.store(true, Ordering::Release);
        assert_eq!(
            driver
                .screenshot(Default::default(), Via::Native)
                .await
                .unwrap_err()
                .kind,
            FailureKind::SecureDesktop
        );
        let secure = changes
            .wait_for(paused(PauseReason::SecureDesktop))
            .await
            .unwrap()
            .access
            .unwrap()
            .revision;
        machine.seen.secure.store(false, Ordering::Release);
        manage(Manage::Share { seconds: 1 }, secure).await;
        let expired = changes
            .wait_for(paused(PauseReason::Expired))
            .await
            .unwrap()
            .access
            .unwrap()
            .revision;
        let shared = manage(Manage::Share { seconds: 120 }, expired).await;
        drop(changes.wait_for(active(shared)).await.unwrap());
        // Even with a fresh observation, the owner's departure below
        // must stop writes on both services.
        driver
            .screenshot(Default::default(), Via::Native)
            .await
            .unwrap();
        // The other input lane is in a modified drag when the owner
        // leaves. Both the key and the button must be released.
        let stills = Viewer::connect_stills(&client, &agent, relay_only())
            .await
            .unwrap();
        let frames = stills.video_sink().attach().unwrap();
        let mut events = stills.watch(Duration::from_millis(25));
        stills.request_control(true).unwrap();
        drop(events.wait_for(|s| s.controlling).await.unwrap());
        stills.request_still().unwrap();
        let Pull::Unit(frame) = frames.next(Duration::from_secs(5), 4 << 20) else {
            panic!("missing still")
        };
        assert!(frames.presented(frame.generation, frame.frame_id));
        drop(events.wait_for(|s| s.controlling && s.fresh).await.unwrap());
        stills
            .input(
                frame.generation,
                &[
                    Input::Move { x: 40, y: 70 },
                    Input::Key {
                        key: pb_mapper_desktop_host::Key::Shift,
                        down: true,
                    },
                    Input::Button {
                        button: pb_mapper_desktop_host::Button::Left,
                        down: true,
                        drag_start: true,
                    },
                    Input::Move { x: 400, y: 240 },
                ],
            )
            .unwrap();
        while machine.seen.desktop_pressed.load(Ordering::Acquire) != 3 {
            tokio::task::yield_now().await;
        }
        viewer.stop().await.unwrap();
        video.await.unwrap();
        let guest = Viewer::connect(
            &client,
            machine.desktop.invitation(),
            relay_only(),
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await
        .unwrap();
        let mut observe = guest.watch(Duration::from_millis(25));
        drop(
            observe
                .wait_for(paused(PauseReason::Disconnected))
                .await
                .unwrap(),
        );
        assert_eq!(
            driver.keys("enter".into()).await.unwrap_err().kind,
            FailureKind::ControlDenied
        );
        assert_eq!(machine.seen.desktop_pressed.load(Ordering::Acquire), 0);
        stills.stop().await.unwrap();
        guest.stop().await.unwrap();
    })
    .await
    .unwrap();
    driver.close().await;
    machine.stop().await;
}

/// Two independent agents share positions across the native and desktop
/// paths, but never share capacity, input batches, targets or jobs. Revoking
/// one must release its held button and leave the other's capture usable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multiple_agents_share_positions_but_keep_separate_authority() {
    use pb_mapper_computer_proto::{Captured, InputReply, Request};
    use pb_mapper_desktop_proto::{
        Invitation, VideoCodec,
        access::{ControlLimits, OperatorView, Outcome, Role},
    };
    use pb_mapper_desktop_viewer::{Viewer, ViewerConfig};

    let machine = with_identity(
        "computer-multi",
        Vec::new(),
        HostIdentity::generate_paired().unwrap(),
    )
    .await;
    let client = Client::from_credential(
        machine._relay.addr().to_string(),
        admin_credential(),
        true,
        None,
    );
    let host = &machine.desktop;
    let limits = ControlLimits {
        total: 2,
        humans: 1,
        agents: 2,
    };
    host.set_control_limits(limits).unwrap();
    let (one, first) = host.issue_numbered(Role::Agent).unwrap();
    let (two, second) = host.issue_numbered(Role::Agent).unwrap();
    assert_ne!(one, two);
    assert!(host.issue_numbered(Role::Agent).is_err());
    assert!(
        host.set_control_limits(ControlLimits { total: 1, ..limits })
            .is_err()
    );
    let agent = |grant: &Invitation| {
        let mut native = machine.computer.invitation().clone();
        native.token = grant.token_text();
        native.desktop = Some(grant.encode());
        Driver::new(client.clone(), relay_only(), Some(native), None).unwrap()
    };
    let left = agent(&first);
    let right = agent(&second);
    let spectator = Viewer::connect(
        &client,
        host.invitation(),
        relay_only(),
        ViewerConfig::new(vec![VideoCodec::Jpeg]),
    )
    .await
    .unwrap();
    let mut changes = spectator.watch(Duration::from_millis(20));
    let wait = Duration::from_secs(8);
    let shot = right
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    right
        .click(
            Target::Pixel { x: 800.0, y: 450.0 },
            MouseButton::Left,
            1,
            Some(shot.capture),
        )
        .await
        .unwrap();
    let observe = async |d: &Driver| {
        d.remote()
            .unwrap()
            .call::<Captured>(&Request::Screenshot(Default::default()), &[], wait)
            .await
            .unwrap()
            .0
            .target
            .unwrap()
    };
    let a = observe(&left).await;
    let b = observe(&right).await;
    let input = async |d: &Driver, target, actions| {
        d.remote()
            .unwrap()
            .call::<InputReply>(
                &Request::InputAt {
                    target,
                    input: InputRequest { actions },
                },
                &[],
                wait,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.into_failure().kind)
    };
    let click = || {
        vec![Action::Click {
            at: Some(Point::new(50.0, 60.0)),
            button: MouseButton::Left,
            count: 1,
        }]
    };
    assert_eq!(input(&right, a, click()).await, Err(FailureKind::Stale));
    #[cfg(unix)]
    {
        let job = left
            .spawn(pb_mapper_computer_proto::SpawnRequest {
                command: "sleep 30".into(),
                shell: pb_mapper_computer_proto::Shell::Sh,
                ..Default::default()
            })
            .await
            .unwrap()
            .job;
        assert!(right.jobs().await.unwrap().jobs.is_empty());
        assert_eq!(left.jobs().await.unwrap().jobs[0].job, job);
    }
    let press = |down| Action::Button {
        button: MouseButton::Left,
        down,
    };
    input(
        &left,
        a,
        vec![
            Action::Move {
                at: Point::new(90.0, 120.0),
            },
            press(true),
        ],
    )
    .await
    .unwrap();
    assert_eq!(input(&right, b, click()).await, Err(FailureKind::Busy));
    let both = |v: &OperatorView| {
        let at = |id| {
            v.roster
                .operators
                .iter()
                .find(|m| m.participant == id && m.connected)
                .and_then(|m| m.position)
                .map(|p| (p.x, p.y))
        };
        v.roster.limits == limits
            && v.roster.operators.len() == 2
            && at(one) == Some((90, 120))
            && at(two) == Some((960, 540))
    };
    tokio::time::timeout(
        wait,
        changes.wait_for(|s| s.operators.as_ref().is_some_and(both)),
    )
    .await
    .unwrap()
    .unwrap();
    for (driver, number) in [(&left, one), (&right, two)] {
        let view = driver.operators().await.unwrap();
        assert_eq!(view.me, Some(number));
        assert!(both(&view));
        assert!(both(&driver.session_state().operators.unwrap().view));
    }
    input(&left, a, vec![press(false)]).await.unwrap();
    // The physical pointer belongs to the first agent now. A relative
    // click by the second goes back to its own desktop position.
    input(
        &right,
        b,
        vec![Action::Click {
            at: None,
            button: MouseButton::Left,
            count: 1,
        }],
    )
    .await
    .unwrap();
    assert!(matches!(machine.seen.actions.lock().unwrap().last(),
        Some(Action::Click { at: Some(p), .. }) if *p == Point::new(960.0, 540.0)));
    input(&left, a, vec![press(true)]).await.unwrap();
    assert_eq!(host.revoke_agent(one).await.unwrap(), Outcome::Applied);
    assert_eq!(
        machine.seen.actions.lock().unwrap().last(),
        Some(&press(false))
    );
    input(&right, b, click()).await.unwrap();
    let after = right.operators().await.unwrap();
    assert_eq!(after.roster.operators.len(), 1);
    assert_eq!(after.roster.operators[0].participant, two);
    assert_eq!(
        agent(&first).info().await.unwrap_err().kind,
        FailureKind::Revoked
    );
    let (three, _) = host.issue_numbered(Role::Agent).unwrap();
    assert_ne!(three, one);
    left.close().await;
    right.close().await;
    spectator.stop().await.unwrap();
    machine.stop().await;
}
