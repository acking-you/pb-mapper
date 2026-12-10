//! A viewer and an agent against this phone, played inside the app: what
//! the emulator job (`PhoneEndToEndTest`) calls to run the Android host on
//! a real Android, where no test on another OS reaches.
//!
//! - `session` starts a relay on loopback, this phone's own desktop host on
//!   the screen share the test started, and a viewer that watches it as
//!   H.264, takes control, taps and may type; then a second viewer without
//!   a decoder, which is sent JPEG stills. Thread C, the bridge, the JNI,
//!   the app's two services and Android's own capture, encoder and
//!   gestures all run as they do for a real viewer; only the network is
//!   loopback. A session that is to `stay` keeps its controlling viewer
//!   until `leave`, which the test calls once the phone has played what
//!   the viewer sent: nothing a controller asked for plays after it left.
//! - `computer` makes one call of an agent's on the phone's computer-use
//!   backend, with the request and the answer as the wire's JSON.
//!
//! Behind the `phone-probe` feature, which no release script enables: the
//! natives are `PhoneProbe`'s, a class only the app's debug build has.

use crate::desktop_video::guard;
use crate::phone_jni::{clear, java_string, text};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::{jbyteArray, jstring},
};
use pb_mapper::desktop::{
    Button, Host, HostOptions, Input, InputError, Pull, VideoCodec, VideoUnit, Viewer,
    ViewerConfig, ViewerState, ViewerStatus,
};
use pb_mapper::{Client, ClientConfig, ConnectOptions, PathPolicy};
use pb_mapper_computer_android::AndroidComputer;
use pb_mapper_computer_host::ComputerBackend;
use pb_mapper_computer_proto::Failure;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// The picture the last still or screenshot was, for `picture`.
static PICTURE: parking_lot::Mutex<Vec<u8>> = parking_lot::Mutex::new(Vec::new());

/// `leave` was called: the controlling viewer of a session that stays goes.
static LEAVE: AtomicBool = AtomicBool::new(false);

/// The backend an agent's calls reach: one, so the pointer it leaves and
/// the tree it read are there for the next call.
static COMPUTER: parking_lot::Mutex<Option<AndroidComputer>> = parking_lot::Mutex::new(None);

fn words(failure: impl std::fmt::Display) -> String {
    failure.to_string()
}

/// A relay on loopback under a key made for this run, without direct
/// coordination: the session is the relay's.
struct Relay {
    addr: std::net::SocketAddr,
    key: String,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    state_dir: PathBuf,
}

impl Relay {
    async fn start(directory: &Path) -> Result<Self, String> {
        let key = pb_mapper_auth::generate_admin_key();
        let state_dir = directory.join("phone-probe-relay");
        let secret = key.as_bytes().try_into().map_err(words)?;
        let config = pb_mapper_auth::AuthConfig {
            state_dir: state_dir.clone(),
            ..Default::default()
        };
        let auth = pb_mapper_auth::AuthRuntime::start(secret, config)
            .await
            .map_err(words)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(words)?;
        let addr = listener.local_addr().map_err(words)?;
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(pb_mapper_server::run_server_on_listener_with_direct(
            listener,
            shutdown.clone(),
            None,
            false,
            auth,
            None,
        ));
        Ok(Self {
            addr,
            key,
            shutdown,
            server,
            state_dir,
        })
    }

    fn client(&self) -> Result<Client, String> {
        Client::new(ClientConfig {
            server: self.addr.to_string(),
            credential: self.key.clone(),
            keep_alive: true,
            namespace: None,
        })
        .map_err(words)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.state_dir);
    }
}

/// What a viewer's renderer was handed.
#[derive(Default)]
struct Seen {
    units: AtomicU64,
    keyframes: AtomicU64,
    duplicates: AtomicU64,
    bytes: AtomicU64,
    /// The first unit: its codec, size, and whether a decoder starts at it.
    first: parking_lot::Mutex<Option<Value>>,
    last: parking_lot::Mutex<Vec<u8>>,
}

impl Seen {
    fn take(&self, unit: &VideoUnit) {
        self.units.fetch_add(1, Ordering::Relaxed);
        self.keyframes
            .fetch_add(u64::from(unit.keyframe), Ordering::Relaxed);
        self.duplicates
            .fetch_add(u64::from(unit.duplicate), Ordering::Relaxed);
        let size = u64::try_from(unit.bytes.len()).unwrap_or(u64::MAX);
        self.bytes.fetch_add(size, Ordering::Relaxed);
        self.first.lock().get_or_insert_with(|| {
            json!({
                "codec": unit.codec,
                "width": unit.width,
                "height": unit.height,
                "keyframe": unit.keyframe,
                "discontinuity": unit.discontinuity,
            })
        });
        *self.last.lock() = unit.bytes.to_vec();
    }

    fn report(&self) -> Value {
        json!({
            "units": self.units.load(Ordering::Relaxed),
            "keyframes": self.keyframes.load(Ordering::Relaxed),
            "duplicates": self.duplicates.load(Ordering::Relaxed),
            "bytes": self.bytes.load(Ordering::Relaxed),
            "first": *self.first.lock(),
        })
    }
}

/// A renderer on its own thread, as the app's runs: it takes each unit and
/// says it presented it, until the session's video ends.
fn render(viewer: &Viewer, seen: Arc<Seen>) -> std::thread::JoinHandle<()> {
    let consumer = viewer.video_sink().attach();
    std::thread::spawn(move || {
        let Ok(consumer) = consumer else {
            return;
        };
        let mut capacity = 1 << 20;
        loop {
            match consumer.next(Duration::from_millis(100), capacity) {
                Pull::Unit(unit) => {
                    seen.take(&unit);
                    consumer.presented(unit.generation, unit.frame_id);
                }
                Pull::NeedCapacity(needed) => capacity = needed,
                Pull::Timeout | Pull::Paused => {}
                Pull::Closed => return,
            }
        }
    })
}

/// The viewer's status once `done` holds, within `wait`.
async fn until(
    viewer: &Viewer,
    what: &str,
    wait: Duration,
    done: impl Fn(&ViewerStatus) -> bool,
) -> Result<ViewerStatus, String> {
    let started = Instant::now();
    loop {
        let status = viewer.status();
        if done(&status) {
            return Ok(status);
        }
        if status.state == ViewerState::Stopped || started.elapsed() > wait {
            return Err(format!(
                "no {what}: {:?} {:?} {}",
                status.state, status.reason, status.message
            ));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Queue `inputs` under the generation of the view they were made for.
async fn send(viewer: &Viewer, inputs: &[Input], wait: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        match viewer.input(viewer.view().generation, inputs) {
            Ok(()) => return Ok(()),
            Err(InputError::NotFresh) if started.elapsed() < wait => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(failure) => return Err(words(failure)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    /// A directory of the app's, for the relay's state.
    directory: String,
    /// Where the controlling viewer taps, in the display's pixels.
    tap: [u32; 2],
    /// What it types right after the tap, as a keyboard's text.
    #[serde(default)]
    text: Option<String>,
    /// The video units to see before the viewer leaves: the test keeps the
    /// screen changing meanwhile.
    units: u64,
    /// The controlling viewer also stays until `leave` is called: the test
    /// calls it once the phone has played what the viewer sent.
    #[serde(default)]
    stay: bool,
    /// How long each step is given.
    wait_ms: u64,
}

fn relay_only() -> ConnectOptions {
    ConnectOptions {
        path: PathPolicy::RelayOnly,
        ..ConnectOptions::default()
    }
}

/// The two viewers' sessions against `host`: what they saw.
async fn watch(client: &Client, host: &Host, session: &Session) -> Result<Value, String> {
    let wait = Duration::from_millis(session.wait_ms);
    let video = ViewerConfig::new(vec![VideoCodec::H264]);
    let viewer = Viewer::connect(client, host.invitation(), relay_only(), video)
        .await
        .map_err(words)?;
    let seen = Arc::new(Seen::default());
    let renderer = render(&viewer, Arc::clone(&seen));
    let status = until(&viewer, "first picture", wait, |status| status.fresh).await?;
    let display = status.display.clone().ok_or("the host named no display")?;

    viewer.request_control(true).map_err(words)?;
    until(&viewer, "control", wait, |status| status.controlling).await?;
    let [x, y] = session.tap;
    let tap = [true, false].map(|down| Input::Button {
        button: Button::Left,
        down,
        drag_start: false,
    });
    send(&viewer, &[Input::Move { x, y }], wait).await?;
    send(&viewer, &tap, wait).await?;
    if let Some(text) = &session.text {
        for chunk in Input::text_chunks(text) {
            send(&viewer, &[chunk], wait).await?;
        }
    }

    let started = Instant::now();
    let staying = || session.stay && !LEAVE.load(Ordering::Acquire);
    while (seen.units.load(Ordering::Relaxed) < session.units || staying())
        && started.elapsed() < wait
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = viewer.status();
    viewer.stop().await.map_err(words)?;
    let _ = renderer.join();

    // A viewer without a decoder: the host sends it JPEG stills.
    let stills = ViewerConfig::new(vec![VideoCodec::Jpeg]);
    let viewer = Viewer::connect(client, host.invitation(), relay_only(), stills)
        .await
        .map_err(words)?;
    let still = Arc::new(Seen::default());
    let renderer = render(&viewer, Arc::clone(&still));
    let pictured = until(&viewer, "still", wait, |status| status.fresh).await;
    viewer.stop().await.map_err(words)?;
    let _ = renderer.join();
    pictured?;
    *PICTURE.lock() = std::mem::take(&mut *still.last.lock());

    Ok(json!({
        "display": [display.width, display.height],
        "host_os": status.host_os,
        "capabilities": status.capabilities,
        "controlling": status.controlling,
        "video": seen.report(),
        "still": still.report(),
    }))
}

async fn run(session: Session) -> Result<Value, String> {
    let relay = Relay::start(Path::new(&session.directory)).await?;
    let client = relay.client()?;
    let mut options = HostOptions::new("desktop:probe");
    options.allow_control = true;
    options.allow_direct = false;
    let host = Host::builder(options).start(&client).await.map_err(words)?;
    let watched = watch(&client, &host, &session).await;
    let stopped = host.stop().await.map_err(words);
    // As the app does when its host stops: the screen share goes with it.
    pb_mapper_android_bridge::shared().capture.release();
    let report = watched?;
    stopped?;
    Ok(report)
}

fn session(request: &str) -> Result<Value, String> {
    let session: Session = serde_json::from_str(request).map_err(words)?;
    LEAVE.store(false, Ordering::Release);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(words)?;
    runtime.block_on(run(session))
}

/// One call of an agent's: `op` is the backend's method, `request` its
/// request as the wire carries it.
fn computer(op: &str, request: &str) -> Result<Value, Failure> {
    fn read<T: serde::de::DeserializeOwned>(request: &str) -> Result<T, Failure> {
        serde_json::from_str(request).map_err(|failure| Failure::invalid(failure.to_string()))
    }
    fn written(value: impl serde::Serialize) -> Result<Value, Failure> {
        serde_json::to_value(value).map_err(|failure| Failure::invalid(failure.to_string()))
    }
    let mut slot = COMPUTER.lock();
    let computer = match slot.as_mut() {
        Some(computer) => computer,
        None => slot.insert(AndroidComputer::new()?),
    };
    match op {
        "info" => {
            let info = computer.info();
            Ok(json!({
                "os_version": info.os_version,
                "displays": info.displays,
                "permissions": info.permissions,
                "accessibility": info.accessibility,
            }))
        }
        "screenshot" => {
            let picture = computer.screenshot(&read(request)?)?;
            let report = json!({
                "meta": picture.meta,
                "format": picture.format,
                "bytes": picture.bytes.len(),
            });
            *PICTURE.lock() = picture.bytes;
            Ok(report)
        }
        "input" => Ok(json!({"performed": computer.input(&read(request)?)?})),
        "windows" => written(computer.windows(&read(request)?)?),
        "ui_tree" => written(computer.ui_tree(&read(request)?)?),
        "ui_act" => written(computer.ui_act(&read(request)?)?),
        _ => Err(Failure::invalid("the probe has no such call")),
    }
}

/// A viewer's session against this phone's own host, over a relay inside
/// the app. `request` is a `Session`'s JSON; the answer is `{"ok": …}` with
/// what the viewers saw, or `{"error": "…"}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneProbe_session(
    mut env: JNIEnv,
    _class: JClass,
    request: JString,
) -> jstring {
    let request = text(&mut env, &request).unwrap_or_default();
    let outcome = guard(Err("the session panicked".to_string()), || {
        session(&request)
    });
    let answer = match outcome {
        Ok(report) => json!({"ok": report}),
        Err(failure) => json!({"error": failure}),
    };
    java_string(&mut env, &answer.to_string())
}

/// The controlling viewer of the session that stays leaves now.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneProbe_leave(_env: JNIEnv, _class: JClass) {
    LEAVE.store(true, Ordering::Release);
}

/// One call of an agent's on this phone's computer-use backend: `{"ok": …}`
/// or `{"error": {"kind", "message"}}`, as an agent is answered.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneProbe_computer(
    mut env: JNIEnv,
    _class: JClass,
    op: JString,
    request: JString,
) -> jstring {
    let op = text(&mut env, &op).unwrap_or_default();
    let request = text(&mut env, &request).unwrap_or_default();
    let outcome = guard(Err(Failure::invalid("the call panicked")), || {
        computer(&op, &request)
    });
    let answer = match outcome {
        Ok(report) => json!({"ok": report}),
        Err(failure) => json!({"error": failure}),
    };
    java_string(&mut env, &answer.to_string())
}

/// The picture the last still or screenshot was; null for none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pb_1mapper_ui_PhoneProbe_picture(
    mut env: JNIEnv,
    _class: JClass,
) -> jbyteArray {
    let picture = PICTURE.lock().clone();
    if picture.is_empty() {
        return std::ptr::null_mut();
    }
    match env.byte_array_from_slice(&picture) {
        Ok(array) => array.into_raw(),
        Err(_) => {
            clear(&mut env);
            std::ptr::null_mut()
        }
    }
}
