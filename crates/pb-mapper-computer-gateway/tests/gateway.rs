//! The gateway end to end over a real relay: a scripted computer service
//! with its desktop, and a machine that shares only its desktop, worked by
//! agents through REST and MCP on loopback, and nothing else let in.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::Engine;
use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy, RegisterOptions};
use pb_mapper_computer_agent::Via;
use pb_mapper_computer_gateway::{
    Computer, Fleet, Gateway, GatewayOptions, Source, generate_token,
};
use pb_mapper_computer_host::{
    BackendInfo, ComputerBackend, ComputerHost, ComputerOptions, Picture,
};
use pb_mapper_computer_proto::{
    CaptureMeta, DisplayInfo, Failure, FailureKind, FocusRequest, ImageFormat, InputRequest,
    LaunchReply, LaunchRequest, Permissions, Point, Rect, ScreenshotRequest, UiActReply,
    UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};
use pb_mapper_desktop_host::{Backend, Display, Host, HostIdentity, HostOptions, Input};
use pb_mapper_testkit::{Relay, admin_credential};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PNG: &[u8] = b"not really a png";

/// A computer of one 2000x1000 display whose screenshots are `PNG`.
struct Scripted;

impl ComputerBackend for Scripted {
    fn info(&mut self) -> BackendInfo {
        BackendInfo {
            os_version: "test".into(),
            displays: vec![DisplayInfo {
                id: 1,
                name: "main".into(),
                bounds: Rect::new(0.0, 0.0, 2000.0, 1000.0),
                scale: 1.0,
                primary: true,
            }],
            permissions: Permissions::default(),
            accessibility: true,
        }
    }
    fn screenshot(&mut self, _: &ScreenshotRequest) -> Result<Picture, Failure> {
        Ok(Picture {
            meta: CaptureMeta {
                width: 100,
                height: 50,
                origin: Point::new(0.0, 0.0),
                scale: 0.05,
                display: Some(1),
            },
            format: ImageFormat::Png,
            bytes: PNG.to_vec(),
        })
    }
    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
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
        Err(Failure::unsupported("no tree here"))
    }
    fn ui_act(&mut self, _: &UiActRequest) -> Result<UiActReply, Failure> {
        Err(Failure::unsupported("no tree here"))
    }
}

/// A desktop of one 1920x1080 display, whose pictures are a JPEG header of
/// 1600x900, all the agent reads.
struct Desktop;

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
    fn capture(&mut self) -> pb_mapper_desktop_host::Result<Vec<u8>> {
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x03, 0x84, 0x06, 0x40, 0x03,
        ];
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        Ok(jpeg)
    }
    fn input(&mut self, _: &Input) -> pb_mapper_desktop_host::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

fn relay_only() -> ConnectOptions {
    ConnectOptions {
        path: PathPolicy::RelayOnly,
        ..Default::default()
    }
}

/// A machine sharing its desktop as `desktop:<name>` and, with
/// `computer`, serving computer use as `computer:<name>` under the same
/// identity.
struct Machine {
    desktop: Host,
    computer: Option<ComputerHost>,
}

impl Machine {
    async fn start(client: &Client, name: &str, computer: bool) -> Self {
        let identity = HostIdentity::generate().unwrap();
        let mut options = HostOptions::new(format!("desktop:{name}"));
        options.allow_control = true;
        options.allow_direct = false;
        let desktop = Host::builder(options)
            .identity(identity.clone())
            .backend(|| Ok(Desktop))
            .start(client)
            .await
            .unwrap();
        let computer = if computer {
            let mut options = ComputerOptions::new(format!("computer:{name}"));
            options.desktop_service = Some(desktop.invitation().service.clone());
            options.register = RegisterOptions {
                allow_direct: false,
                ..Default::default()
            };
            let mut host = ComputerHost::start_with(client, &identity, options, || Ok(Scripted))
                .await
                .unwrap();
            host.with_desktop(desktop.invitation().encode());
            Some(host)
        } else {
            None
        };
        Self { desktop, computer }
    }

    async fn stop(self) {
        if let Some(computer) = self.computer {
            computer.stop().await.unwrap();
        }
        self.desktop.stop().await.unwrap();
    }
}

/// An HTTP answer.
struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("{} {}", self.status, String::from_utf8_lossy(&self.body)))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

/// One request on a connection of its own, as written, then its answer.
async fn raw(addr: SocketAddr, request: &[u8]) -> Answer {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    // The server may answer and close before reading a body it refuses.
    let _ = stream.write_all(request).await;
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    let at = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("an answer head");
    let head = String::from_utf8_lossy(&answer[..at]).to_string();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("a status");
    Answer {
        status,
        head,
        body: answer[at + 4..].to_vec(),
    }
}

/// A request with `headers` and a JSON body, if any.
async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Answer {
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&body);
    raw(addr, request.as_bytes()).await
}

/// A client of the gateway at `addr` holding `token`.
struct Agent {
    addr: SocketAddr,
    host: String,
    bearer: String,
}

impl Agent {
    fn new(gateway: &Gateway, token: &str) -> Self {
        Self {
            addr: gateway.addr(),
            host: gateway.addr().to_string(),
            bearer: format!("Bearer {token}"),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        let headers = [
            ("host", self.host.as_str()),
            ("authorization", &self.bearer),
        ];
        send(self.addr, "GET", path, &headers, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Answer {
        let headers = [
            ("host", self.host.as_str()),
            ("authorization", &self.bearer),
        ];
        send(self.addr, "POST", path, &headers, Some(body)).await
    }

    /// A JSON-RPC message to `/mcp` in `session`.
    async fn mcp(&self, session: Option<&str>, message: Value) -> Answer {
        let mut headers = vec![
            ("host", self.host.as_str()),
            ("authorization", self.bearer.as_str()),
            ("accept", "application/json, text/event-stream"),
        ];
        if let Some(session) = session {
            headers.push(("mcp-session-id", session));
        }
        send(self.addr, "POST", "/mcp", &headers, Some(message)).await
    }
}

fn image_bytes(image: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(image["data"].as_str().unwrap())
        .unwrap()
}

async fn fleet_of(client: Client, computers: Vec<Computer>) -> Arc<Fleet> {
    let fleet = Arc::new(Fleet::new());
    fleet.set_relay(client, relay_only()).await;
    fleet.replace(computers).await;
    fleet
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_holding_the_token_work_computers_over_rest_and_mcp() {
    let relay = Relay::start("gateway-native").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let machine = Machine::start(&client, "gw-native", true).await;
    let invitation = machine.computer.as_ref().unwrap().invitation().clone();
    let fleet = fleet_of(
        client,
        vec![Computer {
            id: "box".into(),
            name: "Build box".into(),
            source: Source::Added,
            computer: Some(invitation),
            desktop: None,
        }],
    )
    .await;
    let token = generate_token().unwrap();
    let mut options = GatewayOptions::new(0, token.clone());
    options.max_body = 64 * 1024;
    let gateway = Gateway::start(Arc::clone(&fleet), options).await.unwrap();
    let addr = gateway.addr();
    assert!(addr.ip().is_loopback());
    let agent = Agent::new(&gateway, &token);
    let host = addr.to_string();

    // Health needs no token; everything else does, and only this one.
    let health = send(addr, "GET", "/health", &[("host", &host)], None).await;
    assert_eq!(
        (health.status, health.json()["ok"].clone()),
        (200, json!(true))
    );
    let anonymous = send(addr, "GET", "/v1/computers", &[("host", &host)], None).await;
    assert_eq!(anonymous.status, 401);
    assert_eq!(anonymous.header("www-authenticate"), Some("Bearer"));
    let forged = Agent::new(&gateway, &generate_token().unwrap());
    assert_eq!(forged.get("/v1/computers").await.status, 401);
    assert_eq!(
        forged
            .mcp(
                None,
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
            )
            .await
            .status,
        401
    );

    // A name rebound to loopback, another port, or a page elsewhere is
    // refused, token or not; a loopback page is not.
    let bearer = format!("Bearer {token}");
    let refused = |headers: Vec<(&'static str, String)>| {
        let bearer = bearer.clone();
        async move {
            let mut all: Vec<(&str, &str)> = vec![("authorization", bearer.as_str())];
            all.extend(headers.iter().map(|(name, value)| (*name, value.as_str())));
            send(addr, "GET", "/v1/computers", &all, None).await.status
        }
    };
    let port = addr.port();
    assert_eq!(
        refused(vec![("host", format!("evil.example:{port}"))]).await,
        403
    );
    assert_eq!(
        refused(vec![(
            "host",
            format!("localhost:{}", port.wrapping_add(1))
        )])
        .await,
        403
    );
    let with_origin =
        |origin: &'static str| vec![("host", host.clone()), ("origin", origin.to_string())];
    assert_eq!(refused(with_origin("http://evil.example")).await, 403);
    assert_eq!(refused(with_origin("null")).await, 403);
    assert_eq!(refused(with_origin("http://localhost:3000")).await, 200);
    assert_eq!(
        refused(vec![("host", format!("localhost:{port}"))]).await,
        200
    );

    // REST: the fleet, the tools without a computer argument, a call by id
    // and one by name.
    let listed = agent.get("/v1/computers").await.json();
    assert_eq!(
        listed["computers"],
        json!([{"id": "box", "name": "Build box", "source": "added", "native": true, "desktop": true, "connected": false}])
    );
    let tools = agent.get("/v1/tools").await.json();
    let screenshot = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "screenshot")
        .unwrap();
    assert!(
        screenshot["inputSchema"]["properties"]
            .get("computer")
            .is_none()
    );
    let shot = agent
        .post(
            "/v1/computers/box/tools/screenshot",
            json!({"max_size": 1568}),
        )
        .await;
    assert_eq!(shot.status, 200, "{}", String::from_utf8_lossy(&shot.body));
    let shot = shot.json();
    assert_eq!(shot["ok"], true);
    assert_eq!(
        (&shot["result"]["tier"], &shot["result"]["capture"]),
        (&json!("native"), &json!(1))
    );
    assert_eq!(shot["images"][0]["mime"], "image/png");
    assert_eq!(image_bytes(&shot["images"][0]), PNG);
    assert!(shot["text"].as_str().unwrap().contains("capture 1"));
    let click = agent
        .post(
            "/v1/computers/Build%20box/tools/click",
            json!({"x": 10, "y": 4, "capture": 1}),
        )
        .await;
    assert_eq!(
        click.status,
        200,
        "{}",
        String::from_utf8_lossy(&click.body)
    );
    assert_eq!(click.json()["result"]["tier"], "native");
    // Failures say their kind, under a status that matches it. Pixels that
    // name no capture are one: another agent's may be this computer's latest.
    for pixels in [
        json!({"x": 5000, "y": 1, "capture": 1}),
        json!({"x": 10, "y": 4}),
    ] {
        let refused = agent.post("/v1/computers/box/tools/click", pixels).await;
        assert_eq!(refused.status, 400);
        assert_eq!(refused.json()["error"]["kind"], "invalid_request");
    }
    let nobody = agent
        .post("/v1/computers/nobody/tools/screenshot", json!({}))
        .await;
    assert_eq!(
        (nobody.status, nobody.json()["error"]["kind"].clone()),
        (404, json!("not_found"))
    );
    assert_eq!(
        agent
            .post("/v1/computers/box/tools/teleport", json!({}))
            .await
            .status,
        404
    );
    assert_eq!(agent.get("/v1/computers/box/check").await.status, 405);
    assert_eq!(
        agent.get("/v1/computers").await.json()["computers"][0]["connected"],
        true
    );
    let check = agent
        .post("/v1/computers/box/check", json!({}))
        .await
        .json();
    assert_eq!(
        (&check["path"], &check["native"]["ok"]),
        (&json!("native"), &json!(true))
    );
    assert_eq!(check["desktop"]["ok"], true);
    // A body past the limit is refused before it is read.
    let oversized = raw(
        addr,
        format!(
            "POST /v1/computers/box/tools/write_file HTTP/1.1\r\nhost: {host}\r\nauthorization: {bearer}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            128 * 1024
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(oversized.status, 413);

    // MCP: a session from initialize, the fleet's tools, calls naming the
    // computer, a notification, and no event stream.
    let init = agent
        .mcp(
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        )
        .await;
    assert_eq!(init.status, 200);
    assert_eq!(init.json()["result"]["protocolVersion"], "2025-06-18");
    let id = init.header("mcp-session-id").unwrap().to_string();
    let session = Some(id.as_str());
    let initialized = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
    assert_eq!((initialized.status, initialized.body.len()), (202, 0));
    let listed = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await
        .json();
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "list_computers");
    assert!(
        tools[1..]
            .iter()
            .all(|tool| tool["inputSchema"]["required"][0] == "computer")
    );
    let computers = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_computers"}}),
        )
        .await
        .json();
    assert!(
        computers["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("box · Build box · added")
    );
    let shot = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "screenshot", "arguments": {"computer": "Build box"}}}),
        )
        .await
        .json();
    assert_eq!(shot["result"]["isError"], false);
    assert_eq!(shot["result"]["content"][0]["type"], "image");
    assert!(
        shot["result"]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("capture 2")
    );
    let unnamed = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "screenshot", "arguments": {}}}),
        )
        .await
        .json();
    assert_eq!(unnamed["result"]["isError"], true);
    let stale = agent
        .mcp(
            Some("not-a-session"),
            json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}),
        )
        .await;
    assert_eq!(stale.status, 404);
    let stream = send(
        addr,
        "GET",
        "/mcp",
        &[("host", &host), ("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(stream.status, 405);
    let ended = send(
        addr,
        "DELETE",
        "/mcp",
        &[
            ("host", &host),
            ("authorization", &bearer),
            ("mcp-session-id", id.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(ended.status, 204);
    let after = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 7, "method": "ping"}),
        )
        .await;
    assert_eq!(after.status, 404);

    // A new token refuses the old one at once.
    let renewed = generate_token().unwrap();
    gateway.set_token(renewed.clone()).unwrap();
    assert_eq!(agent.get("/v1/computers").await.status, 401);
    assert_eq!(
        Agent::new(&gateway, &renewed)
            .get("/v1/computers")
            .await
            .status,
        200
    );

    gateway.stop().await;
    fleet.close().await;
    machine.stop().await;
}

/// A machine that shares only its desktop is reached from its `pbd1.`: its
/// computer service does not answer, so pictures and input come through
/// the remote desktop, and a check says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_desktop_invitation_alone_is_worked_through_the_remote_desktop() {
    let relay = Relay::start("gateway-desktop").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let machine = Machine::start(&client, "gw-desk", false).await;
    let fleet = fleet_of(
        client.clone(),
        vec![Computer {
            id: "desk".into(),
            name: "Desk".into(),
            source: Source::Remembered,
            computer: None,
            desktop: Some(machine.desktop.invitation().clone()),
        }],
    )
    .await;
    let token = generate_token().unwrap();
    let gateway = Gateway::start(Arc::clone(&fleet), GatewayOptions::new(0, token.clone()))
        .await
        .unwrap();
    let agent = Agent::new(&gateway, &token);

    let listed = agent.get("/v1/computers").await.json();
    assert_eq!(
        (
            &listed["computers"][0]["native"],
            &listed["computers"][0]["desktop"]
        ),
        (&json!(false), &json!(true))
    );
    // A call of no tool reaches no computer: it is not connected after it.
    let nothing = agent
        .mcp(
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "nope", "arguments": {"computer": "desk"}}}),
        )
        .await
        .json();
    assert_eq!(nothing["result"]["isError"], true);
    assert_eq!(
        agent.get("/v1/computers").await.json()["computers"][0]["connected"],
        false
    );
    let shot = agent
        .post("/v1/computers/desk/tools/screenshot", json!({}))
        .await;
    assert_eq!(shot.status, 200, "{}", String::from_utf8_lossy(&shot.body));
    let shot = shot.json();
    assert_eq!(shot["result"]["tier"], "desktop");
    assert!(shot["result"]["fallback"].is_string(), "{shot}");
    assert_eq!(
        (&shot["result"]["width"], &shot["result"]["height"]),
        (&json!(1600), &json!(900))
    );
    assert_eq!(shot["images"][0]["mime"], "image/jpeg");
    // Input in the picture's pixels goes through the desktop too.
    let click = agent
        .post(
            "/v1/computers/desk/tools/click",
            json!({"x": 800, "y": 450, "capture": 1}),
        )
        .await;
    assert_eq!(
        click.status,
        200,
        "{}",
        String::from_utf8_lossy(&click.body)
    );
    assert_eq!(click.json()["result"]["tier"], "desktop");
    // Its remote desktop session is live now.
    assert_eq!(
        agent.get("/v1/computers").await.json()["computers"][0]["connected"],
        true
    );

    let check = agent
        .post("/v1/computers/desk/check", json!({}))
        .await
        .json();
    assert_eq!(check["path"], "desktop", "{check}");
    assert_eq!(
        (&check["native"]["ok"], &check["desktop"]["ok"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(check["native"]["error"]["kind"], "unreachable");

    // What no call used for a while is let go of, the session with the
    // control it held; the next call connects again.
    fleet.release_idle(Duration::ZERO).await;
    assert_eq!(
        agent.get("/v1/computers").await.json()["computers"][0]["connected"],
        false
    );
    let again = agent
        .post("/v1/computers/desk/tools/screenshot", json!({}))
        .await
        .json();
    assert_eq!(again["result"]["tier"], "desktop", "{again}");

    // Another machine's computer service under the name this desktop
    // implies is not this desktop's: it refuses, and the desktop serves.
    let stranger = ComputerHost::start_with(
        &client,
        &HostIdentity::generate().unwrap(),
        ComputerOptions::new("computer:gw-desk"),
        || Ok(Scripted),
    )
    .await
    .unwrap();
    let desk = |id: &str| Computer {
        id: id.into(),
        name: "Desk".into(),
        source: Source::Added,
        computer: None,
        desktop: Some(machine.desktop.invitation().clone()),
    };
    fleet.replace(vec![desk("desk-again")]).await;
    let shot = agent
        .post("/v1/computers/desk-again/tools/screenshot", json!({}))
        .await;
    assert_eq!(shot.status, 200, "{}", String::from_utf8_lossy(&shot.body));
    assert_eq!(shot.json()["result"]["tier"], "desktop");
    stranger.stop().await.unwrap();

    // A call still holding the driver of a computer taken out of the fleet
    // reaches it no more, by either path, though the machine still serves.
    let held = fleet.driver("desk-again").unwrap();
    fleet.replace(Vec::new()).await;
    let let_go = held
        .screenshot(ScreenshotRequest::default(), Via::Auto)
        .await;
    assert_eq!(
        let_go.err().map(|failure| failure.kind),
        Some(FailureKind::Unreachable)
    );
    assert!(!held.connected());

    gateway.stop().await;
    fleet.close().await;
    machine.stop().await;
}
