//! The computer service and its desktop fallback end to end, over a real
//! relay: a scripted computer backend and a synthetic desktop share one
//! identity, and the agent's driver works them as it would a real machine.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy, RegisterOptions};
use pb_mapper_computer_agent::{Driver, Target, Tier, Via};
use pb_mapper_computer_host::{
    BackendInfo, ComputerBackend, ComputerHost, ComputerOptions, Picture,
};
use pb_mapper_computer_mcp as mcp;
use pb_mapper_computer_proto::{
    Action, CaptureMeta, DisplayInfo, ExecRequest, Failure, FailureKind, FocusRequest, ImageFormat,
    InputRequest, LaunchReply, LaunchRequest, MouseButton, Permissions, Point, ReadFileRequest,
    Rect, ScreenshotRequest, UiActReply, UiActRequest, UiAction, UiNode, UiTree, UiTreeRequest,
    WindowInfo, WindowsRequest, WriteFileRequest,
};
use pb_mapper_desktop_host::{Backend, Display, Host, HostIdentity, HostOptions, Input};
use pb_mapper_testkit::{Relay, admin_credential};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// What the scripted computer saw, and whether it is behind UAC.
#[derive(Default)]
struct Seen {
    actions: Mutex<Vec<Action>>,
    /// The elements accessibility was asked to act on.
    acted: Mutex<Vec<String>>,
    secure: AtomicBool,
}

struct Scripted(Arc<Seen>);

fn secure() -> Failure {
    Failure::new(FailureKind::SecureDesktop, "UAC owns the screen")
}

impl ComputerBackend for Scripted {
    fn info(&mut self) -> BackendInfo {
        BackendInfo {
            os_version: "test".into(),
            displays: vec![DisplayInfo {
                id: 1,
                name: "main".into(),
                bounds: Rect::new(0.0, 0.0, 1920.0, 1080.0),
                scale: 1.0,
                primary: true,
            }],
            permissions: Permissions::default(),
            accessibility: true,
        }
    }
    fn screenshot(&mut self, _: &ScreenshotRequest) -> Result<Picture, Failure> {
        if self.0.secure.load(Ordering::Acquire) {
            return Err(secure());
        }
        // Half of the right half of the screen, at half its size.
        Ok(Picture {
            meta: CaptureMeta {
                width: 100,
                height: 50,
                origin: Point::new(1000.0, 0.0),
                scale: 0.5,
                display: Some(1),
            },
            format: ImageFormat::Png,
            bytes: b"not really a png".to_vec(),
        })
    }
    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
        if self.0.secure.load(Ordering::Acquire) {
            return Err(secure());
        }
        self.0
            .actions
            .lock()
            .unwrap()
            .extend(request.actions.iter().cloned());
        Ok(request.actions.len() as u32)
    }
    fn windows(&mut self, _: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        Ok(Vec::new())
    }
    fn focus(&mut self, _: &FocusRequest) -> Result<(), Failure> {
        Ok(())
    }
    fn launch(&mut self, _: &LaunchRequest) -> Result<LaunchReply, Failure> {
        Ok(LaunchReply { pid: None })
    }
    fn ui_tree(&mut self, _: &UiTreeRequest) -> Result<UiTree, Failure> {
        let node = |index: usize, name: &str, bounds: Rect| UiNode {
            id: format!("s1:{index}"),
            depth: 0,
            role: "button".into(),
            name: name.into(),
            value: None,
            bounds: Some(bounds),
            enabled: true,
            focused: false,
            actions: vec![UiAction::Press],
        };
        Ok(UiTree {
            snapshot: 1,
            window: None,
            nodes: vec![
                node(0, "Pressable", Rect::new(0.0, 0.0, 10.0, 10.0)),
                node(1, "Drawn", Rect::new(100.0, 200.0, 40.0, 20.0)),
            ],
            truncated: false,
        })
    }
    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure> {
        self.0.acted.lock().unwrap().push(request.element.clone());
        match request.element.as_str() {
            "s1:0" => Ok(UiActReply {
                route: "AXPress".into(),
                value: None,
            }),
            // A tree the host no longer keeps.
            "s0:0" => Err(Failure::new(FailureKind::Stale, "read the tree again")),
            _ => Err(Failure::unsupported("this control draws itself")),
        }
    }
}

/// A desktop of one 1920x1080 display that records its input.
struct Desktop(Arc<Mutex<Vec<Input>>>);

impl Backend for Desktop {
    fn display(&mut self) -> pb_mapper_desktop_host::Result<Display> {
        Ok(Display {
            id: 1,
            name: "Test display".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        })
    }
    /// A JPEG header of a 1600x900 picture, which is all the agent reads.
    fn capture(&mut self) -> pb_mapper_desktop_host::Result<Vec<u8>> {
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x03, 0x84, 0x06, 0x40, 0x03,
        ];
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        Ok(jpeg)
    }
    fn input(&mut self, input: &Input) -> pb_mapper_desktop_host::Result<()> {
        self.0.lock().unwrap().push(input.clone());
        Ok(())
    }
    fn release(&mut self) {}
}

struct Machine {
    _relay: Relay,
    computer: ComputerHost,
    desktop: Host,
    seen: Arc<Seen>,
    desktop_input: Arc<Mutex<Vec<Input>>>,
    driver: Arc<Driver>,
}

fn relay_only() -> ConnectOptions {
    ConnectOptions {
        path: PathPolicy::RelayOnly,
        ..Default::default()
    }
}

async fn machine(label: &str, forward: Vec<u16>) -> Machine {
    with_identity(label, forward, HostIdentity::generate().unwrap()).await
}

async fn with_identity(label: &str, forward: Vec<u16>, identity: HostIdentity) -> Machine {
    let relay = Relay::start(label).await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);

    let desktop_input = Arc::new(Mutex::new(Vec::new()));
    let mut desktop_options = HostOptions::new(format!("desktop:{label}"));
    desktop_options.allow_control = true;
    desktop_options.allow_direct = false;
    let recorded = Arc::clone(&desktop_input);
    let desktop = Host::builder(desktop_options)
        .identity(identity)
        .backend(move || Ok(Desktop(Arc::clone(&recorded))))
        .start(&client)
        .await
        .unwrap();

    let seen = Arc::new(Seen::default());
    let mut options = ComputerOptions::new(format!("computer:{label}"));
    options.forward = forward;
    options.desktop_service = Some(desktop.invitation().service.clone());
    options.register = RegisterOptions {
        allow_direct: false,
        ..Default::default()
    };
    let scripted = Arc::clone(&seen);
    let mut computer = ComputerHost::start_with(&client, desktop.identity(), options, move || {
        Ok(Scripted(scripted))
    })
    .await
    .unwrap();
    computer.with_desktop(desktop.invitation().encode());

    let driver = Driver::new(
        client,
        relay_only(),
        Some(computer.invitation().clone()),
        None,
    )
    .unwrap();
    Machine {
        _relay: relay,
        computer,
        desktop,
        seen,
        desktop_input,
        driver: Arc::new(driver),
    }
}

impl Machine {
    async fn stop(self) {
        self.driver.close().await;
        self.computer.stop().await.unwrap();
        self.desktop.stop().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_native_path_serves_gui_shell_files_and_forwarding() {
    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = socket.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    let machine = machine("computer-native", vec![port]).await;
    let driver = &machine.driver;

    let info = driver.info().await.unwrap();
    assert!(info.features.gui && info.features.shell && info.features.files);
    assert_eq!(info.features.forward, vec![port]);
    assert_eq!(
        info.desktop_service.as_deref(),
        Some("desktop:computer-native")
    );

    // A pixel of the picture lands on the screen point under it.
    let shot = driver
        .screenshot(ScreenshotRequest::default(), Via::Auto)
        .await
        .unwrap();
    assert_eq!(
        (shot.tier, shot.width, shot.height),
        (Tier::Native, 100, 50)
    );
    assert!(shot.fallback.is_none());
    driver
        .click(
            Target::Pixel { x: 10.0, y: 4.0 },
            MouseButton::Left,
            2,
            None,
        )
        .await
        .unwrap();
    // Outside the picture is refused before anything moves.
    assert!(
        driver
            .click(
                Target::Pixel { x: 100.0, y: 0.0 },
                MouseButton::Left,
                1,
                None
            )
            .await
            .is_err()
    );

    // An element accessibility can press is pressed; one it cannot is
    // clicked at its centre.
    driver.ui_tree(UiTreeRequest::default()).await.unwrap();
    let pressed = driver
        .click(Target::Element("s1:0".into()), MouseButton::Left, 1, None)
        .await
        .unwrap();
    assert!(pressed.route.starts_with("accessibility"), "{pressed:?}");
    let clicked = driver
        .click(Target::Element("s1:1".into()), MouseButton::Left, 1, None)
        .await
        .unwrap();
    assert!(clicked.fallback.is_some(), "{clicked:?}");
    assert_eq!(
        *machine.seen.actions.lock().unwrap(),
        vec![
            Action::Click {
                at: Some(Point::new(1020.0, 8.0)),
                button: MouseButton::Left,
                count: 2
            },
            Action::Click {
                at: Some(Point::new(120.0, 210.0)),
                button: MouseButton::Left,
                count: 1
            },
        ]
    );

    // A double click on an element is two clicks at its centre, without a
    // press first.
    machine.seen.actions.lock().unwrap().clear();
    let acted = machine.seen.acted.lock().unwrap().len();
    driver
        .click(Target::Element("s1:0".into()), MouseButton::Left, 2, None)
        .await
        .unwrap();
    assert_eq!(
        *machine.seen.actions.lock().unwrap(),
        vec![Action::Click {
            at: Some(Point::new(5.0, 5.0)),
            button: MouseButton::Left,
            count: 2
        }]
    );
    assert_eq!(machine.seen.acted.lock().unwrap().len(), acted);
    // Text for an element of a tree the host dropped is refused, not typed
    // wherever that element used to be.
    let stale = driver
        .type_text("secret".into(), Some("s0:0".into()))
        .await
        .unwrap_err();
    assert_eq!(stale.kind, FailureKind::Stale, "{stale}");
    assert_eq!(machine.seen.actions.lock().unwrap().len(), 1);

    // The shell and files of the host's user.
    let echoed = driver
        .exec(ExecRequest {
            command: "echo computer-use".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(echoed.exit_code, Some(0), "{echoed:?}");
    assert_eq!(echoed.stdout.trim(), "computer-use");
    // A long command holds up no other work: once it runs, a file read is
    // answered while it still does.
    let marker = std::env::temp_dir().join(format!("pb-computer-e2e-busy-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let busy = {
        let driver = Arc::clone(&machine.driver);
        let command = if cfg!(windows) {
            format!(
                "Set-Content -LiteralPath '{}' -Value busy; Start-Sleep -Seconds 6",
                marker.display()
            )
        } else {
            format!("echo busy > '{}' && sleep 6", marker.display())
        };
        tokio::spawn(async move {
            driver
                .exec(ExecRequest {
                    command,
                    ..Default::default()
                })
                .await
        })
    };
    for _ in 0..500 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, bytes) = driver
        .read_file(ReadFileRequest {
            path: marker.display().to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("busy"));
    assert!(!busy.is_finished(), "the read waited for the long command");
    assert_eq!(busy.await.unwrap().unwrap().exit_code, Some(0));
    let _ = std::fs::remove_file(&marker);
    let path = std::env::temp_dir()
        .join(format!("pb-computer-e2e-{}", std::process::id()))
        .join("note.txt")
        .display()
        .to_string();
    driver
        .write_file(
            WriteFileRequest {
                path: path.clone(),
                append: false,
                create_dirs: true,
            },
            "第一行\n".as_bytes(),
        )
        .await
        .unwrap();
    let (read, bytes) = driver
        .read_file(ReadFileRequest {
            path: path.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(read.eof);
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), "第一行\n");

    // A forwarded port is a plain byte stream, as ssh's ProxyCommand needs;
    // any other port is refused.
    let remote = driver.remote().unwrap();
    let mut forwarded = remote.forward(port).await.unwrap();
    forwarded
        .stream
        .write_all(b"SSH-2.0-test\r\n")
        .await
        .unwrap();
    let mut line = [0u8; 14];
    forwarded.stream.read_exact(&mut line).await.unwrap();
    assert_eq!(&line, b"SSH-2.0-test\r\n");
    let refused = remote
        .forward(port.wrapping_add(1))
        .await
        .err()
        .unwrap()
        .into_failure();
    assert_eq!(refused.kind, FailureKind::Disabled);
    drop(forwarded);
    let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    machine.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_desktop_falls_back_to_the_remote_desktop() {
    let machine = machine("computer-uac", Vec::new()).await;
    let driver = &machine.driver;
    machine.seen.secure.store(true, Ordering::Release);

    let shot = driver
        .screenshot(ScreenshotRequest::default(), Via::Auto)
        .await
        .unwrap();
    assert_eq!(shot.tier, Tier::Desktop);
    assert!(
        shot.fallback.as_deref().unwrap().contains("secure_desktop"),
        "{:?}",
        shot.fallback
    );
    assert_eq!(
        (shot.format, shot.width, shot.height),
        (ImageFormat::Jpeg, 1600, 900)
    );
    // The middle of the picture is the middle of the shared display.
    let (x, y) = (f64::from(shot.width) / 2.0, f64::from(shot.height) / 2.0);
    let report = driver
        .click(Target::Pixel { x, y }, MouseButton::Left, 1, None)
        .await
        .unwrap();
    assert_eq!(report.tier, Tier::Desktop);
    // Keys without coordinates fall back at once, with the reason.
    let typed = driver.keys("ctrl+a".into()).await.unwrap();
    assert_eq!(typed.tier, Tier::Desktop);
    assert!(typed.fallback.is_some());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let inputs = machine.desktop_input.lock().unwrap().clone();
        let moved = inputs.iter().any(|input| {
            matches!(input, Input::Move { x, y } if x.abs_diff(960) <= 2 && y.abs_diff(540) <= 2)
        });
        let pressed = inputs
            .iter()
            .any(|input| matches!(input, Input::Button { down: true, .. }));
        let keyed = inputs
            .iter()
            .any(|input| matches!(input, Input::Key { .. } | Input::PhysicalKey { .. }));
        if moved && pressed && keyed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the desktop saw {inputs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Nothing reached the computer service while it was behind UAC.
    assert!(machine.seen.actions.lock().unwrap().is_empty());

    // Out of UAC, the computer service serves again.
    machine.seen.secure.store(false, Ordering::Release);
    let shot = driver
        .screenshot(ScreenshotRequest::default(), Via::Auto)
        .await
        .unwrap();
    assert_eq!(shot.tier, Tier::Native);
    machine.stop().await;
}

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
            800.0,
            450.0,
            (960, 540),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_token_is_refused() {
    let machine = machine("computer-forged", Vec::new()).await;
    let mut forged = machine.computer.invitation().clone();
    forged.token = "A".repeat(43);
    forged.desktop = None;
    let relay = machine._relay.addr().to_string();
    let client = Client::from_credential(relay, admin_credential(), true, None);
    // Connections that never finish a handshake, as many as the host takes
    // controllers, leave a controller's place free.
    let service = machine.computer.invitation().service.clone();
    let mut idle = Vec::new();
    for _ in 0..8 {
        idle.push(
            client
                .connect_tcp(service.clone(), relay_only())
                .await
                .unwrap(),
        );
    }
    let intruder = Driver::new(client, relay_only(), Some(forged), None).unwrap();
    let refused = intruder.info().await.unwrap_err();
    assert_eq!(refused.kind, FailureKind::PermissionDenied, "{refused}");
    machine.driver.info().await.unwrap();
    drop(idle);
    machine.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mcp_server_lists_and_calls_tools() {
    let machine = machine("computer-mcp", Vec::new()).await;
    let (client_end, server_end) = tokio::io::duplex(1 << 20);
    let (server_read, server_write) = tokio::io::split(server_end);
    let serving = tokio::spawn(mcp::serve_on(
        Arc::clone(&machine.driver),
        BufReader::new(server_read),
        server_write,
    ));
    let (client_read, mut client_write) = tokio::io::split(client_end);
    let mut replies = BufReader::new(client_read).lines();
    let mut ask = async |message: serde_json::Value| {
        client_write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        let line = replies.next_line().await.unwrap().unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let init = ask(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let tools = ask(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
    assert!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "screenshot")
    );
    let shot = ask(serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "screenshot", "arguments": {}}})).await;
    assert_eq!(shot["result"]["isError"], false);
    assert_eq!(shot["result"]["content"][0]["type"], "image");
    assert!(
        shot["result"]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("capture ")
    );
    let failed = ask(serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "click", "arguments": {"x": 5000, "y": 1}}})).await;
    assert_eq!(failed["result"]["isError"], true);
    let unknown =
        ask(serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "resources/list"})).await;
    assert_eq!(unknown["error"]["code"], -32601);
    // End of input ends the server.
    client_write.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("the server ends with its input")
        .unwrap()
        .unwrap();
    machine.stop().await;
}
