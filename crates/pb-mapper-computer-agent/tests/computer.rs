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
    focus_changed: AtomicBool,
    focus_on_press: AtomicBool,
    desktop_pressed: std::sync::atomic::AtomicU8,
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
    fn input_focus(&mut self) -> Result<Option<(u64, u32)>, Failure> {
        Ok(Some((
            u64::from(self.0.focus_changed.load(Ordering::Acquire)),
            1,
        )))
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
        if self.0.focus_on_press.load(Ordering::Acquire)
            && request
                .actions
                .iter()
                .any(|a| matches!(a, Action::Button { down: true, .. }))
        {
            self.0.focus_changed.store(true, Ordering::Release);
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
struct Desktop(Arc<Mutex<Vec<Input>>>, Arc<Seen>);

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
    fn focus_marker(
        &mut self,
        _: &pb_mapper_desktop_host::DesktopContext,
    ) -> pb_mapper_desktop_host::Result<Option<u64>> {
        Ok(Some(u64::from(
            self.1.focus_changed.load(Ordering::Acquire),
        )))
    }
    fn input(&mut self, input: &Input) -> pb_mapper_desktop_host::Result<()> {
        let (mask, down) = match input {
            Input::Button { down, .. } => (1, *down),
            Input::Key { down, .. } => (2, *down),
            _ => (0, false),
        };
        if down {
            self.1.desktop_pressed.fetch_or(mask, Ordering::Release);
        } else {
            self.1.desktop_pressed.fetch_and(!mask, Ordering::Release);
        }
        self.0.lock().unwrap().push(input.clone());
        Ok(())
    }
    fn release(&mut self) {
        self.1.desktop_pressed.store(0, Ordering::Release);
    }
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
    let seen = Arc::new(Seen::default());
    let pressed = seen.clone();
    let desktop = Host::builder(desktop_options)
        .identity(identity)
        .backend(move || Ok(Desktop(Arc::clone(&recorded), pressed.clone())))
        .start(&client)
        .await
        .unwrap();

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

    // A target-bound batch must stop when pressing changes the foreground.
    // Even without a paired grant, release the button and never type there.
    use pb_mapper_computer_proto::{Captured, InputReply, Request};
    let (captured, _) = remote
        .call::<Captured>(
            &Request::Screenshot(Default::default()),
            &[],
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    machine.seen.actions.lock().unwrap().clear();
    machine.seen.focus_on_press.store(true, Ordering::Release);
    let press = |down| Action::Button {
        button: MouseButton::Left,
        down,
    };
    let batch = Request::InputAt {
        target: captured.target.unwrap(),
        input: InputRequest {
            actions: vec![
                press(true),
                Action::Type {
                    text: "do not send".into(),
                },
                press(false),
            ],
        },
    };
    assert_eq!(
        remote
            .call::<InputReply>(&batch, &[], Duration::from_secs(5))
            .await
            .unwrap_err()
            .into_failure()
            .kind,
        FailureKind::Partial
    );
    assert_eq!(
        *machine.seen.actions.lock().unwrap(),
        [press(true), press(false)]
    );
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
    // A second caller can look without invalidating the first caller's
    // coordinates. Both can still use their own capture after control starts.
    let peer = driver.for_caller(pb_mapper_computer_agent::Caller::new());
    let other = peer
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    // The middle of the picture is the middle of the shared display.
    let (x, y) = (f64::from(shot.width) / 2.0, f64::from(shot.height) / 2.0);
    let report = driver
        .click(Target::Pixel { x, y }, MouseButton::Left, 1, None)
        .await
        .unwrap();
    assert_eq!(report.tier, Tier::Desktop);
    peer.click(
        Target::Pixel { x, y },
        MouseButton::Left,
        1,
        Some(other.capture),
    )
    .await
    .unwrap();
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

    // A different foreground, even at the same geometry, must still
    // invalidate the peer's coordinates before submitting input.
    machine.seen.focus_changed.store(true, Ordering::Release);
    driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    assert_eq!(
        peer.click(
            Target::Pixel { x, y },
            MouseButton::Left,
            1,
            Some(other.capture)
        )
        .await
        .unwrap_err()
        .kind,
        FailureKind::Stale
    );

    // Out of UAC, the computer service serves again.
    machine.seen.secure.store(false, Ordering::Release);
    let shot = driver
        .screenshot(ScreenshotRequest::default(), Via::Auto)
        .await
        .unwrap();
    assert_eq!(shot.tier, Tier::Native);

    // A newer observation on the other path cannot redirect a sequence,
    // even when the scroll uses the current pointer position.
    driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    mcp::call(
        driver,
        "run_steps",
        serde_json::json!({"capture": shot.capture, "steps": [
            {"op":"move", "x":0.5, "y":0.5},
            {"op":"scroll", "dy":1}
        ]}),
    )
    .await
    .unwrap();
    assert!(matches!(
        machine.seen.actions.lock().unwrap().as_slice(),
        [Action::Move { .. }, Action::Scroll { dy: 1, .. }]
    ));
    machine.stop().await;
}

#[path = "computer/access.rs"]
mod access;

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
