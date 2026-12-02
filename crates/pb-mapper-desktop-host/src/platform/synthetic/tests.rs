use super::*;
use crate::{
    Backend, DisplayModeError, DisplaySwitchError, Host, HostOptions, Input, ModeTarget,
    NoticeCode, StateReason, ViewerReason, ViewerStatus,
    launch::Launcher,
    modes::Journal,
    native::PlatformBackend,
    platform::fallback_caps,
    test_util::{Presenting, until},
};
use pb_mapper_client::sdk::Client;
use pb_mapper_testkit::{Relay, admin_credential};

/// One session streams, applies input at the display's own offset and
/// releases the keys it holds when it ends, physical ones too; text is
/// typed with one Enter per line break; the next session reports its
/// display lost as the viewer's reason. A pushing source is drained as it
/// wakes thread C, never polled.
async fn session<const PUSH: bool>(name: &str) {
    let relay = Relay::start(name).await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let probe = Probe::default();
    let grant = Arc::new(probe.clone());
    let backend = PlatformBackend::<Synthetic<PUSH>>::open(
        grant.clone(),
        &Probe::display(),
        Journal::default(),
    )
    .unwrap();
    assert_eq!(backend.drain_poll().is_none(), PUSH);
    drop(backend);
    let launch = Arc::new(Launcher::new(
        move || {
            PlatformBackend::<Synthetic<PUSH>>::open(
                grant.clone(),
                &Probe::display(),
                Journal::default(),
            )
        },
        fallback_caps::<Synthetic<PUSH>>(),
    ));
    let mut options = HostOptions::new(format!("desktop:{name}"));
    options.allow_control = true;
    options.allow_direct = false;
    let host = Host::builder(options)
        .launch(launch)
        .start(&client)
        .await
        .unwrap();

    let watching = Presenting::connect(&client, &host).await;
    let controlled = watching.control().await;
    for listed in ["physical_keys", "wheel_hires"] {
        assert!(controlled.capabilities.iter().any(|l| l == listed));
    }
    let shift = Input::Key {
        key: Key::Shift,
        down: true,
    };
    let point = Input::Move { x: 3, y: 4 };
    let (shift_left, a) = (0xE1, 0x04);
    let physical = |usage, down| Input::PhysicalKey { usage, down };
    let text = Input::Text {
        text: "a\r\nb".into(),
    };
    watching
        .viewer
        .input(
            controlled.generation,
            &[
                shift,
                point,
                physical(shift_left, true),
                physical(a, true),
                physical(a, false),
                text,
            ],
        )
        .unwrap();
    until(|| {
        let state = probe.0.lock();
        state.down == [Key::Shift] && state.pointer == Some((-1917, 4))
    })
    .await;
    until(|| probe.typed().len() == 8).await;
    assert_eq!(
        probe.typed(),
        [
            Typed::Key(Key::Shift, true),
            Typed::Physical(shift_left, true),
            Typed::Physical(a, true),
            Typed::Physical(a, false),
            Typed::Text("a".into()),
            Typed::Key(Key::Enter, true),
            Typed::Key(Key::Enter, false),
            Typed::Text("b".into()),
        ]
    );
    // A trackpad's travel and a wheel's notch reach the injector as the
    // viewer sent them, in 1/120 of a notch.
    let scroll = |vertical, continuous| Input::Scroll {
        horizontal: -5,
        vertical,
        continuous,
    };
    watching
        .viewer
        .input(
            controlled.generation,
            &[scroll(7, true), scroll(120, false)],
        )
        .unwrap();
    until(|| probe.scrolls().len() == 2).await;
    assert_eq!(probe.scrolls(), [(-5, 7, true), (-5, 120, false)]);
    if !PUSH {
        // The pointer takes another shape where the controller's own
        // move left it: the shape reaches the viewer all the same, and
        // the next one under a number of its own.
        let shown = |viewer: &crate::Viewer| {
            let view = viewer.view();
            viewer.cursor_shape(view.cursor_shape)
        };
        for kind in [crate::CursorKind::Ibeam, crate::CursorKind::Custom] {
            let shape = CursorShape::new(kind, 2, 2, (1, 0), vec![9; 16]).unwrap();
            probe.set_shape(shape.clone());
            until(|| shown(&watching.viewer).as_ref() == Some(&shape)).await;
        }
    }
    if PUSH {
        // Drained because the source woke thread C. Without the wake a
        // ready unit would wait for thread C's next deadline, its 16 ms
        // pointer sample at the latest: as often more than 8 ms after it
        // was ready as less. Woken, nine units in ten go within 8 ms of
        // being ready, room for a busy machine's scheduling.
        until(|| probe.0.lock().latencies.len() >= 20).await;
        let latencies = probe.0.lock().latencies.clone();
        let prompt = latencies
            .iter()
            .filter(|latency| **latency < Duration::from_millis(8))
            .count();
        assert!(prompt * 10 >= latencies.len() * 9, "{latencies:?}");
    }
    watching.stop().await;
    until(|| probe.released().len() == 2).await;
    let released = probe.released();
    assert!(
        released.contains(&Pressed::Key(Key::Shift))
            && released.contains(&Pressed::Physical(shift_left))
    );

    let watching = Presenting::connect(&client, &host).await;
    watching.until(|status| status.fresh).await;
    probe.lose(true);
    until(|| host.status().reason == Some(StateReason::DisplayLost)).await;
    watching.stop().await;
    host.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pulled_platform_streams_injects_releases_and_loses_its_display() {
    session::<false>("desktop-synthetic-pull").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pushed_platform_is_drained_when_it_wakes_thread_c() {
    session::<true>("desktop-synthetic-push").await;
}

/// A viewer that controls `host`.
async fn controlling(client: &Client, host: &Host) -> Presenting {
    let watching = Presenting::connect(client, host).await;
    watching.control().await;
    watching
}

/// The status once the display is `width` wide, presented in a
/// generation after `since`.
async fn shows(watching: &Presenting, width: u32, since: u64) -> ViewerStatus {
    watching
        .until(|status| {
            status.display.as_ref().is_some_and(|d| d.width == width)
                && status.video.is_some_and(|video| video.width == width)
                && status.generation > since
                && status.fresh
        })
        .await
}

/// The remote resolution, end to end on a synthetic display: a viewer
/// fits its display and sees the new size in a new generation, from an
/// IDR; a second change while the first settles is refused with a
/// notice, and a capture failure then is `DisplayChanging`. The owner's
/// re-grant keeps the mode; a revoke, the session's end and the owner's
/// Restore put it back; a mode the owner chose meanwhile is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_remote_resolution_changes_live_and_goes_back() {
    let _modes = DISPLAY_MODES.lock().await;
    let relay = Relay::start("desktop-synthetic-modes").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let (probe, modes) = Probe::with_modes();
    let (own, small) = (modes[0], modes[1]);
    let dir = pb_mapper_core::test_support::TempPath::new("desktop-modes-e2e");
    let journal = Journal::in_dir(Some(dir.to_path_buf()));
    let (grant, opened) = (Arc::new(probe.clone()), journal.clone());
    let (replayed, replaying) = (probe.clone(), journal.clone());
    let launch = Launcher::new(
        move || {
            PlatformBackend::<Synthetic<false>>::open(
                grant.clone(),
                &Probe::display(),
                opened.clone(),
            )
        },
        fallback_caps::<Synthetic<false>>(),
    )
    .recovering(move || {
        crate::modes::recover(&mut SynModes(replayed.clone()), &replaying)?;
        Ok(replaying.pending())
    });
    let mut options = HostOptions::new("desktop:synthetic-modes");
    options.allow_control = true;
    options.allow_direct = false;
    let host = Host::builder(options)
        .launch(Arc::new(launch))
        .start(&client)
        .await
        .unwrap();
    let resets = || probe.0.lock().resets;
    let shows_owners =
        |status: &ViewerStatus| status.display.as_ref().is_some_and(|d| d.width == 48);

    // Fit the viewer's display: a new generation at the new size.
    let watching = controlling(&client, &host).await;
    let before = watching.viewer.status();
    let listed = before.modes.clone().unwrap();
    assert_eq!(
        (listed.current, listed.supported.clone()),
        (own, modes.clone())
    );
    assert_eq!(
        watching
            .viewer
            .set_display_mode(ModeTarget::FitLocal(small)),
        Ok(small)
    );
    let fitted = shows(&watching, small.width, before.generation).await;
    assert_eq!(fitted.modes.unwrap().original, own);
    assert_eq!(host.status().display_mode.unwrap().current, small);

    // Too soon for another change: refused, and said so.
    assert_eq!(
        watching.viewer.set_display_mode(ModeTarget::Original),
        Ok(own)
    );
    watching
        .until(|status| {
            status
                .notice
                .as_ref()
                .is_some_and(|notice| notice.code == NoticeCode::DisplayModeFailed)
        })
        .await;
    // A capture failure while it settles is the display changing.
    probe.lose(true);
    until(|| host.status().reason == Some(StateReason::DisplayChanging)).await;
    watching
        .until(|status| status.reason == Some(ViewerReason::DisplayChanging))
        .await;
    probe.lose(false);
    let settled = watching.until(|status| status.fresh).await;

    // A re-grant ends control and keeps the mode; a revoke restores it.
    host.set_control_allowed(true);
    watching.until(|status| !status.controlling).await;
    assert_eq!((probe.current().width, resets()), (small.width, 0));
    watching.control().await;
    host.set_control_allowed(false);
    shows(&watching, own.width, settled.generation).await;
    assert_eq!(resets(), 1);
    assert_eq!(
        watching.viewer.set_display_mode(ModeTarget::Size(small)),
        Err(DisplayModeError::NotControlling)
    );

    // The owner picks another size meanwhile: never fought.
    host.set_control_allowed(true);
    watching.control().await;
    tokio::time::sleep(crate::modes::SETTLE).await;
    let generation = watching.viewer.status().generation;
    watching
        .viewer
        .set_display_mode(ModeTarget::Size(small))
        .unwrap();
    shows(&watching, small.width, generation).await;
    probe.0.lock().size = Some(Mode {
        width: 48,
        height: 36,
    });
    watching.until(shows_owners).await;
    watching.stop().await;
    until(|| host.status().viewer.is_none()).await;
    assert_eq!((probe.current().width, resets()), (48, 1));

    // The session's end puts the display back, and so does the owner.
    for owner in [false, true] {
        let watching = controlling(&client, &host).await;
        let generation = watching.viewer.status().generation;
        watching
            .viewer
            .set_display_mode(ModeTarget::Size(small))
            .unwrap();
        shows(&watching, small.width, generation).await;
        if owner {
            // The owner's Restore needs no control, but waits out the
            // settle window like any change. The host's card follows at
            // once, even while the viewer pauses.
            tokio::time::sleep(crate::modes::SETTLE).await;
            watching.viewer.pause();
            until(|| host.status().viewer.is_some_and(|viewer| viewer.paused)).await;
            assert!(host.restore_display_mode());
            until(|| host.status().display_mode.is_none()).await;
            assert_eq!(probe.current().width, 48);
            watching.viewer.resume();
            watching.until(shows_owners).await;
        }
        watching.stop().await;
        until(|| host.status().viewer.is_none()).await;
        until(|| probe.current().width == 48).await;
    }
    assert_eq!(resets(), 3);
    assert!(!journal.pending());
    host.stop().await.unwrap();
}

/// Another display, end to end on the synthetic platform: the viewer
/// reads both, is refused without control and, in control, shares the
/// other live, in a new generation at its size, the host's card
/// following, and comes back at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_viewer_shares_another_display_live() {
    let relay = Relay::start("desktop-synthetic-displays").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let grant = Arc::new(Probe::default());
    let launch = Launcher::new(
        move || {
            PlatformBackend::<Synthetic<false>>::open(
                grant.clone(),
                &Probe::display(),
                Journal::default(),
            )
        },
        fallback_caps::<Synthetic<false>>(),
    );
    let mut options = HostOptions::new("desktop:synthetic-displays");
    options.allow_control = true;
    options.allow_direct = false;
    let host = Host::builder(options)
        .launch(Arc::new(launch))
        .start(&client)
        .await
        .unwrap();
    let (first, second) = (Probe::display(), Probe::second());

    let watching = Presenting::connect(&client, &host).await;
    let before = watching.until(|status| status.fresh).await;
    assert_eq!(
        before.displays.as_deref(),
        Some(&[first.clone(), second.clone()][..])
    );
    assert_eq!(
        watching.viewer.select_display(second.id),
        Err(DisplaySwitchError::NotControlling)
    );
    watching.control().await;

    let generation = watching.viewer.status().generation;
    watching.viewer.select_display(second.id).unwrap();
    let switched = shows(&watching, second.width, generation).await;
    assert_eq!(switched.display.as_ref(), Some(&second));
    until(|| host.status().display.as_ref() == Some(&second)).await;

    watching.control().await;
    watching.viewer.select_display(first.id).unwrap();
    let back = shows(&watching, first.width, switched.generation).await;
    assert_eq!(back.display.as_ref(), Some(&first));
    watching.stop().await;
    host.stop().await.unwrap();
}
