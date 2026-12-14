//! The gateway end to end over a real relay: a scripted computer service
//! with its desktop, worked by agents through REST and MCP on loopback, and
//! nothing else let in.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::Engine;
use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy, RegisterOptions};
use pb_mapper_computer_gateway::{
    Computer, Fleet, Gateway, GatewayOptions, Source, generate_token,
};
use pb_mapper_computer_host::{
    BackendInfo, ComputerBackend, ComputerHost, ComputerOptions, Picture,
};
use pb_mapper_computer_proto::{
    Action, CaptureMeta, DisplayInfo, Failure, FocusRequest, ImageFormat, InputRequest,
    LaunchReply, LaunchRequest, Permissions, Point, Rect, ScreenshotRequest, UiActReply,
    UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};
use pb_mapper_desktop_host::{
    Backend, BackendCaps, Description, Display, Host, HostIdentity, HostOptions, HostOs, Input, Key,
};
use pb_mapper_testkit::{Relay, admin_credential};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PNG: &[u8] = b"not really a png";

/// A computer of one 2000x1000 display whose screenshots are `PNG`.
struct Scripted {
    inputs: Arc<Mutex<Vec<Action>>>,
    miss_next: bool,
}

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
        if std::mem::take(&mut self.miss_next) {
            return Err(Failure::new(
                pb_mapper_computer_proto::FailureKind::Timeout,
                "scripted frame timeout",
            ));
        }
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
        let mut inputs = self.inputs.lock().unwrap();
        self.miss_next = inputs.is_empty();
        if matches!(request.actions.first(),Some(Action::Type{text}) if text == "denied") {
            return Err(Failure::unsupported("no text input here"));
        }
        inputs.extend_from_slice(&request.actions);
        Ok(request.actions.len() as u32)
    }
    fn windows(&mut self, _: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        Ok(vec![WindowInfo {
            id: 42,
            pid: 10,
            focused: true,
            bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
            app: String::new(),
            process: String::new(),
            title: String::new(),
        }])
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
struct Desktop(Option<tokio::sync::mpsc::UnboundedSender<Key>>);

impl Backend for Desktop {
    fn describe(&mut self, _: bool) -> pb_mapper_desktop_host::Result<Description> {
        let mut caps = BackendCaps::default();
        if self.0.is_some() {
            caps.os = Some(HostOs::Android);
        }
        Ok(Description {
            display: self.display()?,
            caps,
        })
    }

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
    fn input(&mut self, event: &Input) -> pb_mapper_desktop_host::Result<()> {
        if let Some(tx) = &self.0
            && let Input::Key { key, down: true } = event
        {
            let _ = tx.send(*key);
        }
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

/// A desktop and its computer service under the same identity.
struct Machine {
    inputs: Arc<Mutex<Vec<Action>>>,
    desktop: Host,
    computer: ComputerHost,
}

impl Machine {
    async fn start(client: &Client, name: &str, connect: ConnectOptions) -> Self {
        let allow_direct = connect.path == PathPolicy::Auto;
        let identity = HostIdentity::generate().unwrap();
        let mut options = HostOptions::new(format!("desktop:{name}"));
        options.allow_control = true;
        options.allow_direct = allow_direct;
        let desktop = Host::builder(options)
            .identity(identity)
            .backend(|| Ok(Desktop(None)))
            .start(client)
            .await
            .unwrap();
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let computer = {
            let mut options = ComputerOptions::new(format!("computer:{name}"));
            options.desktop_service = Some(desktop.invitation().service.clone());
            options.register = RegisterOptions {
                allow_direct,
                ..Default::default()
            };
            let inputs = inputs.clone();
            let mut host =
                ComputerHost::start_with(client, desktop.identity(), options, move || {
                    Ok(Scripted {
                        inputs,
                        miss_next: false,
                    })
                })
                .await
                .unwrap();
            host.follow_exchange(desktop.exchange_source());
            host.with_desktop(desktop.invitation().encode());
            host
        };
        Self {
            desktop,
            computer,
            inputs,
        }
    }

    async fn stop(self) {
        self.computer.stop().await.unwrap();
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
    session: Option<String>,
}

impl Agent {
    fn new(gateway: &Gateway, token: &str) -> Self {
        Self {
            addr: gateway.addr(),
            host: gateway.addr().to_string(),
            bearer: format!("Bearer {token}"),
            session: None,
        }
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        let mut headers = vec![
            ("host", self.host.as_str()),
            ("authorization", self.bearer.as_str()),
        ];
        if let Some(session) = &self.session {
            headers.push(("pb-mapper-session-id", session));
        }
        headers
    }

    async fn get(&self, path: &str) -> Answer {
        let headers = self.headers();
        send(self.addr, "GET", path, &headers, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Answer {
        let headers = self.headers();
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

async fn fleet_of(client: Client, options: ConnectOptions, computers: Vec<Computer>) -> Arc<Fleet> {
    let fleet = Arc::new(Fleet::new());
    fleet.set_relay(client, options).await;
    fleet.replace(computers).await;
    fleet
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_holding_the_token_work_computers_over_rest_and_mcp() {
    let relay = Relay::start("gateway-native").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let machine = Machine::start(&client, "gw-native", relay_only()).await;
    let invitation = machine.computer.invitation().clone();
    let fleet = fleet_of(
        client,
        relay_only(),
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
    let mut agent = Agent::new(&gateway, &token);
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

    // A name rebound to loopback, or a page elsewhere, is refused, token or
    // not; a loopback page is not.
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
    let with_origin =
        |origin: &'static str| vec![("host", host.clone()), ("origin", origin.to_string())];
    assert_eq!(refused(with_origin("http://evil.example")).await, 403);
    assert_eq!(refused(with_origin("http://localhost:3000")).await, 200);

    // REST: the fleet, the tools without a computer argument, a call by id
    // and one by name.
    let listed = agent.get("/v1/computers").await.json();
    assert_eq!(
        listed["computers"],
        json!([{"id": "box", "name": "Build box", "source": "added", "native": true, "desktop": true, "connected": false}])
    );
    let passive = "/v1/computers/box/session-state";
    assert_eq!(forged.get(passive).await.status, 401);
    assert_eq!(agent.get(passive).await.json()["state"], "idle");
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
    // The schema says what a call is refused without.
    let pointer = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "move_pointer")
        .unwrap();
    assert_eq!(
        pointer["inputSchema"]["required"],
        json!(["x", "y", "capture"])
    );
    let shot = agent
        .post(
            "/v1/computers/box/tools/screenshot",
            json!({"max_size": 1568}),
        )
        .await;
    assert_eq!(shot.status, 200, "{}", String::from_utf8_lossy(&shot.body));
    agent.session = Some(shot.header("pb-mapper-session-id").unwrap().to_owned());
    let shot = shot.json();
    assert_eq!(shot["result"]["fresh"], true);
    assert_eq!(shot["ok"], true);
    assert_eq!(shot["result"]["tier"], "native");
    let active = agent.get(passive).await.json();
    let native = &active["participants"][0];
    assert_eq!(native["tier"], "native");
    assert_eq!(native["path"], "relay");
    assert!(native["attempt"].is_string());
    // Ids are the process's, not this computer's: read, never assumed.
    let capture = shot["result"]["capture"].as_u64().unwrap();
    assert_eq!(shot["images"][0]["mime"], "image/png");
    assert_eq!(image_bytes(&shot["images"][0]), PNG);
    assert!(
        shot["text"]
            .as_str()
            .unwrap()
            .contains(&format!("capture {capture}"))
    );
    // A successful write survives a failed observation. Neither a
    // second session nor a duplicate ID can submit that click again.
    let pixels =
        json!({"x": 10, "y": 4, "capture": capture, "action_id":"first","screenshot":true});
    let other = Agent::new(&gateway, &token);
    let click_path = "/v1/computers/box/tools/click";
    let refused = other.post(click_path, pixels.clone()).await.json();
    assert_eq!(refused["receipt"]["status"], "stale_capture");
    let click = agent
        .post("/v1/computers/Build%20box/tools/click", pixels.clone())
        .await;
    assert_eq!(
        click.status,
        200,
        "{}",
        String::from_utf8_lossy(&click.body)
    );
    assert_eq!(click.json()["result"]["tier"], "native");
    let accepted = &click.json()["result"];
    assert_eq!(accepted["receipt"]["status"], "accepted");
    assert_eq!(accepted["screenshot_error"]["kind"], "timeout");
    assert!(click.json()["images"].as_array().unwrap().is_empty());
    let duplicate = agent.post(click_path, pixels.clone()).await;
    assert_eq!(duplicate.status, 409);
    assert_eq!(duplicate.json()["receipt"]["status"], "accepted");
    assert_eq!(machine.inputs.lock().unwrap().len(), 1);
    // Failures say their kind, under a status that matches it. Pixels that
    // name no capture are one: another agent's may be this computer's latest.
    for pixels in [
        json!({"x": 5000, "y": 1, "capture": capture}),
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
    let computers = agent
        .mcp(
            session,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_computers"}}),
        )
        .await
        .json();
    assert_eq!(computers["result"]["isError"], false);
    let state = agent.mcp(session, json!({"jsonrpc": "2.0", "id": 30, "method": "tools/call", "params": {"name": "computer_session_state", "arguments": {"computer": "box"}}})).await.json();
    let observed: Value =
        serde_json::from_str(state["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(observed["participants"][0]["attempt"], native["attempt"]);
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
            .contains("capture ")
    );
    let mcp_click = async |capture: u64, id: &str| {
        agent
            .mcp(
                session,
                json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{
            "name":"click","arguments":{"computer":"box","x":10,"y":4,"capture":capture,
            "action_id":id,"verify":{"focused_window":42}}}}),
            )
            .await
            .json()
    };
    let foreign = mcp_click(capture, "foreign").await;
    assert_eq!(
        foreign["result"]["structuredContent"]["receipt"]["status"],
        "stale_capture"
    );
    let own = shot["result"]["structuredContent"]["capture"]
        .as_u64()
        .unwrap();
    let verified = mcp_click(own, "first").await;
    assert_eq!(
        verified["result"]["structuredContent"]["receipt"]["status"],
        "verified"
    );
    // Only passive reads between the last accepted action and idle eviction.
    let lookup = "/v1/computers/box/actions/first";
    for _ in 0..3 {
        assert_eq!(
            agent.get(lookup).await.json()["result"]["receipt"]["status"],
            "accepted"
        );
        assert_eq!(agent.get(passive).await.json()["state"], "connected");
    }
    fleet.release_idle(std::time::Duration::ZERO).await;
    assert_eq!(
        agent.get(lookup).await.json()["result"]["receipt"]["status"],
        "accepted"
    );
    assert_eq!(agent.get(passive).await.json()["state"], "idle");
    let stale = mcp_click(own, "after-idle").await;
    assert_eq!(
        stale["result"]["structuredContent"]["receipt"]["status"],
        "stale_capture"
    );
    assert_eq!(agent.get(passive).await.json()["state"], "idle");
    assert_eq!(machine.inputs.lock().unwrap().len(), 2);
    // A sequence runs in order, exactly once within a caller's receipt
    // history. An invalid plan sends nothing. A rejected write stops the rest.
    let steps = "/v1/computers/box/steps";
    let plan = json!({"action_id":"scroll-then-copy","screenshot":true,"steps":[
        {"op":"swipe","direction":"up"},
        {"op":"tap","x":0.5,"y":0.4},
        {"op":"shortcut","key":"copy"}
    ]});
    let done = agent.post(steps, plan.clone()).await.json();
    assert_eq!(done["result"]["completed"], 3, "{done}");
    assert_eq!(done["result"]["receipt"]["progress"]["completed"], 3);
    assert_eq!(image_bytes(&done["images"][0]), PNG);
    assert!(
        !agent.post(steps, plan).await.json()["ok"]
            .as_bool()
            .unwrap()
    );
    let invalid = agent
        .post(
            steps,
            json!({"steps":[{"op":"keys","chord":"enter"},
        {"op":"tap","x":2,"y":0.5}]}),
        )
        .await
        .json();
    assert_eq!(invalid["error"]["kind"], "invalid_request");
    let partial = agent.mcp(session,json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{
        "name":"run_steps","arguments":{"computer":"box","steps":[
            {"op":"keys","chord":"enter"},{"op":"type","text":"denied"},{"op":"keys","chord":"escape"}
        ]}}})).await.json();
    assert_eq!(
        partial["result"]["structuredContent"]["receipt"]["progress"],
        json!({
            "completed":1,"failed_step":2,"total":3,"cause":"unsupported"
        })
    );
    assert_eq!(
        partial["result"]["structuredContent"]["receipt"]["status"], "partial",
        "{partial}"
    );
    assert!(matches!(&machine.inputs.lock().unwrap()[2..],
        [Action::Drag{from,to,..}, Action::Click{..}, Action::Keys{chord}, Action::Keys{chord:last}]
        if from.y > to.y && chord == "primary+c" && last == "enter"));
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

    gateway.stop().await;
    fleet.close().await;
    machine.stop().await;
}

/// `localhost` names `[::1]` too: another program listening there at the
/// gateway's port would be sent agents' tokens. So the gateway does not
/// start while one does, and holds it itself once started. Without IPv6
/// loopback nothing can listen there, and 127.0.0.1 serves alone.
#[tokio::test]
async fn the_gateway_holds_both_loopback_addresses_at_its_port() {
    use std::net::Ipv6Addr;
    use tokio::net::TcpListener;

    let token = generate_token().unwrap();
    let start = |port| {
        Gateway::start(
            Arc::new(Fleet::new()),
            GatewayOptions::new(port, token.clone()),
        )
    };
    let Ok(squatter) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else {
        let gateway = start(0).await.unwrap();
        let health = send(gateway.addr(), "GET", "/health", &[], None).await;
        assert_eq!(health.status, 200);
        gateway.stop().await;
        return;
    };
    let port = squatter.local_addr().unwrap().port();
    assert!(
        start(port)
            .await
            .err()
            .is_some_and(|error| error.port_taken())
    );
    drop(squatter);

    let gateway = start(0).await.unwrap();
    let port = gateway.addr().port();
    let squat = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await;
    assert_eq!(
        squat.err().map(|error| error.kind()),
        Some(std::io::ErrorKind::AddrInUse)
    );
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    let host = format!("[::1]:{port}");
    let bearer = format!("Bearer {token}");
    let listed = send(
        v6,
        "GET",
        "/v1/computers",
        &[("host", &host), ("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(listed.status, 200);
    gateway.stop().await;
}

#[path = "gateway/exchange.rs"]
mod exchange;

#[tokio::test]
async fn android_navigation_uses_the_shared_screen_without_a_native_invitation() {
    let relay = Relay::start("gw-phone").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let mut options = HostOptions::new("desktop:gw-phone");
    options.allow_control = true;
    options.allow_direct = false;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let host = Host::builder(options)
        .identity(HostIdentity::generate().unwrap())
        .backend(move || Ok(Desktop(Some(tx.clone()))))
        .start(&client)
        .await
        .unwrap();
    let fleet = fleet_of(
        client,
        relay_only(),
        vec![Computer {
            id: "phone".into(),
            name: "Phone".into(),
            source: Source::Added,
            computer: None,
            desktop: Some(host.invitation().clone()),
        }],
    )
    .await;
    let token = generate_token().unwrap();
    let gateway = Gateway::start(fleet.clone(), GatewayOptions::new(0, token.clone()))
        .await
        .unwrap();
    let agent = Agent::new(&gateway, &token);
    let result = agent
        .post(
            "/v1/computers/phone/steps",
            json!({"steps":[
                {"op":"nav","key":"back"},
                {"op":"nav","key":"home"},
                {"op":"nav","key":"recents"}
            ],"screenshot":true}),
        )
        .await
        .json();
    assert_eq!(result["result"]["completed"], 3, "{result}");
    for expected in [Key::Escape, Key::Meta, Key::H, Key::Alt, Key::Tab] {
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .unwrap(),
            Some(expected)
        );
    }
    gateway.stop().await;
    fleet.close().await;
    host.stop().await.unwrap();
}
