//! Each tool's call to the driver, and what it answers.

use crate::format;
use crate::reply::{Part, Reply};
use base64::Engine;
use pb_mapper_computer_agent::{
    ActionReceipt, ActionReport, Caller, Driver, Gesture, Shot, Target, Tier, Via,
    actions::{ActivityLog, InProgress, Submission},
};
use pb_mapper_computer_proto::{
    ExecRequest, Failure, FocusRequest, ImageFormat, JobOutputRequest, LaunchRequest,
    ListDirRequest, MouseButton, ReadFileRequest, ScreenshotRequest, Shell, SpawnRequest,
    UiActRequest, UiAction, UiTreeRequest, WindowsRequest, WriteFileRequest,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, Failure> {
    serde_json::from_value(arguments).map_err(|e| Failure::invalid(format!("bad arguments: {e}")))
}

fn button(text: Option<&str>) -> Result<MouseButton, Failure> {
    Ok(match text {
        None | Some("left") => MouseButton::Left,
        Some("right") => MouseButton::Right,
        Some("middle") => MouseButton::Middle,
        Some(other) => {
            return Err(Failure::invalid(format!(
                "button {other:?}: use left, right or middle"
            )));
        }
    })
}

fn shell(text: Option<&str>) -> Result<Shell, Failure> {
    Ok(match text {
        None | Some("default") => Shell::Default,
        Some("sh") => Shell::Sh,
        Some("bash") => Shell::Bash,
        Some("cmd") => Shell::Cmd,
        Some("powershell") => Shell::Powershell,
        Some("pwsh") => Shell::Pwsh,
        Some(other) => return Err(Failure::invalid(format!("unknown shell {other:?}"))),
    })
}

fn action(text: &str) -> Result<UiAction, Failure> {
    let parsed: UiAction = serde_json::from_value(Value::String(text.trim().to_lowercase()))
        .map_err(|_| Failure::invalid(format!("unknown action {text:?}")))?;
    if parsed == UiAction::Unknown {
        return Err(Failure::invalid(format!("unknown action {text:?}")));
    }
    Ok(parsed)
}

#[derive(Deserialize)]
struct Pointer {
    x: Option<f64>,
    y: Option<f64>,
    element: Option<String>,
    text: Option<String>,
    button: Option<String>,
    count: Option<u8>,
    capture: Option<u32>,
}

#[derive(Deserialize)]
struct DragArgs {
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    button: Option<String>,
    capture: Option<u32>,
}

#[derive(Deserialize)]
struct ScrollArgs {
    #[serde(default)]
    dx: i32,
    #[serde(default)]
    dy: i32,
    x: Option<f64>,
    y: Option<f64>,
    capture: Option<u32>,
}

#[derive(Deserialize)]
struct TypeArgs {
    text: String,
    element: Option<String>,
}

#[derive(Deserialize)]
struct KeysArgs {
    keys: String,
    repeat: Option<u32>,
}

#[derive(Deserialize)]
struct ShotArgs {
    display: Option<u32>,
    window: Option<u64>,
    max_size: Option<u32>,
    format: Option<String>,
    via: Option<String>,
}

#[derive(Deserialize)]
struct TreeArgs {
    window: Option<u64>,
    app: Option<String>,
    pid: Option<u32>,
    query: Option<String>,
    max_nodes: Option<u32>,
    #[serde(default)]
    bounds: bool,
}

#[derive(Deserialize)]
struct ActArgs {
    element: String,
    action: String,
    value: Option<String>,
}

#[derive(Deserialize)]
struct TextArgs {
    text: Option<String>,
    capture: Option<u32>,
}

#[derive(Deserialize)]
struct CommandArgs {
    command: String,
    cwd: Option<String>,
    timeout_secs: Option<u64>,
    shell: Option<String>,
    stdin: Option<String>,
}

#[derive(Deserialize)]
struct JobArgs {
    action: String,
    id: Option<u32>,
    #[serde(default)]
    offset: u64,
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    offset: u64,
    max_bytes: Option<u32>,
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: Option<String>,
    base64: Option<String>,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    create_dirs: bool,
}

#[derive(Deserialize)]
struct PathArgs {
    path: String,
}

#[derive(Deserialize)]
struct WaitArgs {
    seconds: f64,
}

#[derive(Deserialize)]
struct WindowArgs {
    window: Option<u64>,
    app: Option<String>,
    pid: Option<u32>,
}

#[derive(Deserialize)]
struct LaunchArgs {
    target: String,
    #[serde(default)]
    args: Vec<String>,
}

/// `value` as JSON. What this crate answers with always serialises.
fn json_of(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// A screenshot as a program reads it.
fn shot_json(shot: &Shot) -> Value {
    json!({
        "capture": shot.capture,
        "observed_at": shot.observed_at,
        "source": shot.tier,
        "age_ms": shot.frame_age_ms,
        "frame_age_ms": shot.frame_age_ms,
        "fresh": shot.fresh,
        "full_display": shot.full_display,
        "display_generation": shot.display_generation,
        "access_revision": shot.access_revision,
        "width": shot.width,
        "height": shot.height,
        "tier": shot.tier,
        "format": shot.format,
        "fallback": shot.fallback,
    })
}

fn state_reply(state: &impl Serialize) -> Reply {
    Reply::new(
        json_of(state),
        serde_json::to_string_pretty(state).unwrap_or_default(),
    )
}

/// Resolve the computer at the time of use. A passive query must also
/// work before a relay is set and before the first driver exists.
pub async fn call_on(
    fleet: &pb_mapper_computer_fleet::Fleet,
    computer: &str,
    name: &str,
    arguments: Value,
) -> Result<Reply, Failure> {
    call_from(fleet, computer, None, name, arguments)
        .await
        .map_err(|e| e.failure)
}

/// A tool failure can accompany a write receipt. Keep the two together
/// through REST and JSON-RPC, including a revoked or partial submission.
#[derive(Debug)]
pub struct ToolFailure {
    pub failure: Failure,
    pub receipt: Option<ActionReceipt>,
}

impl From<Failure> for ToolFailure {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            receipt: None,
        }
    }
}

/// Resolve this computer and its caller once, after admission.
pub async fn call_from(
    fleet: &pb_mapper_computer_fleet::Fleet,
    computer: &str,
    caller: Option<Caller>,
    name: &str,
    arguments: Value,
) -> Result<Reply, ToolFailure> {
    if name == "computer_session_state" {
        return Ok(state_reply(&fleet.session_state(computer)?));
    }
    if !crate::is_tool(name) {
        return Err(Failure::invalid("no such tool").into());
    }
    let driver = if name == "action_result" {
        fleet
            .active_driver(computer)?
            .ok_or_else(|| Failure::not_found("no action history for this computer"))?
    } else {
        fleet.driver(computer)?
    };
    let scoped = caller.map(|scope| driver.for_caller(scope));
    invoke(scoped.as_ref().unwrap_or(&driver), name, arguments, true).await
}

/// Serve a single driver. Applications using a fleet should assign a
/// separate [`Caller`] to every session with [`call_from`].
pub async fn call(driver: &Driver, name: &str, arguments: Value) -> Result<Reply, Failure> {
    invoke(driver, name, arguments, false)
        .await
        .map_err(|e| e.failure)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verify {
    focused_window: u64,
}

#[derive(Deserialize, Default)]
struct After {
    #[serde(default)]
    screenshot: bool,
    wait_ms: Option<u64>,
    verify: Option<Verify>,
}

fn receipt_text(receipt: &ActionReceipt) -> String {
    format!(
        "action {} · {}{}",
        receipt.action_id,
        receipt.status.as_str(),
        if receipt.in_progress {
            " · still pending"
        } else {
            ""
        }
    )
}

pub(crate) async fn invoke(
    driver: &Driver,
    name: &str,
    arguments: Value,
    fleet: bool,
) -> Result<Reply, ToolFailure> {
    let known = crate::tools::tool_name(name).ok_or_else(|| Failure::invalid("no such tool"))?;
    let event = driver.record_tool(known);
    let result = invoke_recorded(driver, name, arguments, fleet, &event).await;
    match &result {
        Ok(reply) => event.finish(None, reply.result["completed"].as_u64().map(|n| n as usize)),
        Err(error) => event.finish(Some(error.failure.kind), None),
    }
    result
}

pub(super) fn reserve<'a>(
    driver: &'a Driver,
    id: Option<&str>,
) -> Result<pb_mapper_computer_agent::actions::Pending<'a>, ToolFailure> {
    match driver.begin_action(id)? {
        Submission::Existing(receipt) => Err(ToolFailure {
            failure: Failure::new(
                pb_mapper_computer_proto::FailureKind::Stale,
                "this action_id was already submitted; read its receipt without repeating the write",
            ),
            receipt: Some(receipt),
        }),
        Submission::New(submission) => Ok(submission),
    }
}

async fn invoke_recorded(
    driver: &Driver,
    name: &str,
    arguments: Value,
    fleet: bool,
    event: &InProgress<&ActivityLog>,
) -> Result<Reply, ToolFailure> {
    let id = arguments
        .get("action_id")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| Failure::invalid("action_id must be a string"))
        })
        .transpose()?;
    if name == "action_result" {
        let receipt =
            driver.action_result(id.ok_or_else(|| Failure::invalid("action_id is required"))?)?;
        return Ok(Reply::new(
            json!({"receipt": receipt}),
            receipt_text(&receipt),
        ));
    }
    if !crate::tools::writes(name) || name == "job" && arguments["action"] != "kill" {
        return Ok(execute(driver, name, arguments, |_| {}).await?);
    }
    let mut submission = reserve(driver, id)?;
    let submit = async {
        if fleet {
            crate::shared_capture(name, &arguments)?;
        }
        let after = if crate::tools::observes(name) {
            After::deserialize(&arguments)
                .map_err(|e| Failure::invalid(format!("invalid observation: {e}")))?
        } else {
            After::default()
        };
        if after.wait_ms.is_some_and(|ms| !(1..=10_000).contains(&ms))
            || after.verify.as_ref().is_some_and(|v| v.focused_window == 0)
        {
            return Err(Failure::invalid(
                "use a positive window ID and a wait_ms of 1 to 10000",
            ));
        }
        let _input = if crate::tools::observes(name)
            && !matches!(name, "run_steps" | "tap" | "nav" | "swipe" | "shortcut")
        {
            Some(driver.single_input()?)
        } else {
            None
        };
        Ok((
            execute(driver, name, arguments, |progress| {
                submission.progress(progress);
                event.progress(progress.completed.into());
            })
            .await?,
            after,
        ))
    };
    let (mut reply, after) = match submit.await {
        Ok(pair) => pair,
        Err(failure) => {
            return Err(ToolFailure {
                receipt: Some(submission.failed(failure.kind)),
                failure,
            });
        }
    };
    let tier = if reply.result["tier"] == "desktop" {
        Tier::Desktop
    } else {
        Tier::Native
    };
    submission.accepted(tier);
    let limit = Duration::from_millis(after.wait_ms.unwrap_or(5000));
    let image = async {
        if !after.screenshot {
            return None;
        }
        let via = match tier {
            Tier::Native => Via::Native,
            Tier::Desktop => Via::Desktop,
        };
        Some(
            bounded(
                limit,
                driver.fresh_screenshot(ScreenshotRequest::default(), via),
            )
            .await,
        )
    };
    let verify = async {
        let condition = after.verify?;
        Some(
            bounded(limit, async {
                loop {
                    if driver
                        .windows(WindowsRequest::default())
                        .await?
                        .iter()
                        .any(|w| w.id == condition.focused_window && w.focused)
                    {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await,
        )
    };
    let (image, verified) = tokio::join!(image, verify);
    if let Some(result) = image {
        match result {
            Ok(shot) => {
                reply.result["screenshot"] = shot_json(&shot);
                reply.parts.extend(format::shot(&shot));
            }
            Err(e) => {
                reply.result["screenshot_error"] = json_of(&e);
                reply.parts.push(Part::Text(format!(
                    "no new picture ({e}); do not repeat the action"
                )));
            }
        }
    }
    if let Some(result) = verified {
        match result {
            Ok(()) => submission.verified(),
            Err(e) => {
                reply.result["verification_error"] = json_of(&e);
                reply.parts.push(Part::Text(format!(
                    "target unconfirmed ({e}); observe again without repeating the action"
                )));
            }
        }
    }
    Ok(with_receipt(reply, submission.finish()))
}

pub(super) fn with_receipt(mut reply: Reply, receipt: ActionReceipt) -> Reply {
    reply.parts.insert(0, Part::Text(receipt_text(&receipt)));
    reply.result["receipt"] = json_of(&receipt);
    reply
}

async fn bounded<T>(
    limit: Duration,
    observation: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    tokio::time::timeout(limit, observation)
        .await
        .map_err(|_| {
            Failure::new(
                pb_mapper_computer_proto::FailureKind::Timeout,
                "observation deadline expired",
            )
        })?
}

async fn execute(
    driver: &Driver,
    name: &str,
    arguments: Value,
    mut progress: impl FnMut(pb_mapper_computer_agent::actions::StepProgress),
) -> Result<Reply, Failure> {
    match name {
        "exchange_status" | "send_message" | "share_clipboard" | "send_file" | "receive_file"
        | "ssh_profile" | "open_ssh" => crate::exchange::call(driver, name, arguments).await,
        "run_steps" | "tap" | "swipe" | "nav" | "shortcut" => {
            use pb_mapper_computer_steps::{MAX_STEPS, Script, Step};
            let mut args = arguments;
            let fields = args
                .as_object_mut()
                .ok_or_else(|| Failure::invalid("expected an object"))?;
            for key in ["action_id", "screenshot", "verify", "wait_ms"] {
                fields.remove(key);
            }
            let capture = fields.remove("capture").map(parse::<u32>).transpose()?;
            let steps = if name == "run_steps" {
                match fields.remove("steps") {
                    Some(Value::Array(steps))
                        if fields.is_empty() && (1..=MAX_STEPS).contains(&steps.len()) =>
                    {
                        steps
                    }
                    _ => {
                        return Err(Failure::invalid(
                            "give a steps list with 1 to 32 operations",
                        ));
                    }
                }
            } else {
                if fields.insert("op".into(), json!(name)).is_some() {
                    return Err(Failure::invalid("op belongs inside run_steps"));
                }
                vec![args]
            };
            let total = steps.len() as u8;
            let steps = steps
                .into_iter()
                .enumerate()
                .map(|(i, value)| {
                    serde_json::from_value::<Step>(value).map_err(|e| {
                        progress(pb_mapper_computer_agent::actions::StepProgress {
                            total,
                            completed: 0,
                            failed_step: Some((i + 1) as u8),
                            cause: Some(pb_mapper_computer_proto::FailureKind::InvalidRequest),
                        });
                        Failure::invalid(format!(
                            "step {} rejected before execution (0 completed): {e}",
                            i + 1
                        ))
                    })
                })
                .collect::<Result<_, _>>()?;
            let outcome = Script { steps }
                .run_reporting(driver, capture, progress)
                .await?;
            Ok(Reply::new(
                json_of(&outcome),
                format!(
                    "{} steps completed. {}",
                    outcome.completed,
                    format::report(&outcome.last)
                ),
            ))
        }
        "computer_session_state" => Ok(state_reply(&driver.session_state())),
        "computer_operators" => {
            let view = driver.operators().await?;
            let value = json!(view);
            let text = value.to_string();
            Ok(Reply::new(value, text))
        }
        "report_application" => {
            use pb_mapper_computer_agent::ApplicationState;
            let state = match arguments["state"].as_str() {
                Some("available") => Some(ApplicationState::Available),
                Some("timeout") => Some(ApplicationState::Timeout),
                Some("unreachable") => Some(ApplicationState::Unreachable),
                Some("unknown") => None,
                _ => return Err(Failure::invalid("give an application availability state")),
            };
            driver.report_application(state);
            Ok(Reply::new(
                json!({"application":driver.recovery(None).application}),
                "Recorded the caller's local application status.".to_owned(),
            ))
        }
        "computer_status" => {
            let status = driver.status().await;
            let text = serde_json::to_string_pretty(&status).unwrap_or_default();
            Ok(Reply::new(status, text))
        }
        "screenshot" => {
            let args: ShotArgs = parse(arguments)?;
            let format = match args.format.as_deref() {
                None | Some("png") => ImageFormat::Png,
                Some("jpeg" | "jpg") => ImageFormat::Jpeg,
                Some(other) => {
                    return Err(Failure::invalid(format!(
                        "format {other:?}: use png or jpeg"
                    )));
                }
            };
            let request = ScreenshotRequest {
                display: args.display,
                window: args.window,
                max_size: args.max_size,
                format,
                ..Default::default()
            };
            let shot = driver
                .screenshot(request, Via::parse(args.via.as_deref())?)
                .await?;
            Ok(Reply {
                result: shot_json(&shot),
                parts: format::shot(&shot),
                data: None,
            })
        }
        "click" => {
            let args: Pointer = parse(arguments)?;
            let target = match (args.element, args.text, args.x, args.y) {
                (Some(element), _, _, _) => Target::Element(element),
                (None, Some(text), _, _) => Target::Text(text),
                (None, None, Some(x), Some(y)) => Target::Pixel { x, y },
                _ => return Err(Failure::invalid("click needs x and y, an element, or text")),
            };
            let count = args.count.unwrap_or(1).clamp(1, 3);
            let report = driver
                .click(target, button(args.button.as_deref())?, count, args.capture)
                .await?;
            Ok(acted(report))
        }
        "move_pointer" => {
            let args: Pointer = parse(arguments)?;
            let (Some(x), Some(y)) = (args.x, args.y) else {
                return Err(Failure::invalid("move_pointer needs x and y"));
            };
            let report = driver.gesture(Gesture::Move { x, y }, args.capture).await?;
            Ok(acted(report))
        }
        "drag" => {
            let args: DragArgs = parse(arguments)?;
            let gesture = Gesture::Drag {
                from: (args.from_x, args.from_y),
                to: (args.to_x, args.to_y),
                button: button(args.button.as_deref())?,
            };
            let report = driver.gesture(gesture, args.capture).await?;
            Ok(acted(report))
        }
        "scroll" => {
            let args: ScrollArgs = parse(arguments)?;
            if args.dx == 0 && args.dy == 0 {
                return Err(Failure::invalid("scroll needs dx or dy"));
            }
            if args.x.is_some() != args.y.is_some() {
                return Err(Failure::invalid("scroll takes both x and y or neither"));
            }
            let at = args.x.zip(args.y);
            let report = driver
                .gesture(
                    Gesture::Scroll {
                        at,
                        dx: args.dx.clamp(-100, 100),
                        dy: args.dy.clamp(-100, 100),
                    },
                    args.capture,
                )
                .await?;
            Ok(acted(report))
        }
        "type_text" => {
            let args: TypeArgs = parse(arguments)?;
            let report = driver.type_text(args.text, args.element).await?;
            Ok(acted(report))
        }
        "press_keys" => {
            let args: KeysArgs = parse(arguments)?;
            let mut report = None;
            for _ in 0..args.repeat.unwrap_or(1).clamp(1, 50) {
                report = Some(driver.keys(args.keys.clone()).await.map_err(|error| {
                    if report.is_some()
                        && error.kind != pb_mapper_computer_proto::FailureKind::Revoked
                    {
                        Failure::new(
                            pb_mapper_computer_proto::FailureKind::Partial,
                            "some key presses were submitted; inspect the screen",
                        )
                    } else {
                        error
                    }
                })?);
            }
            let report = report.ok_or_else(|| Failure::invalid("nothing pressed"))?;
            Ok(acted(report))
        }
        "ui_tree" => {
            let args: TreeArgs = parse(arguments)?;
            let tree = driver
                .ui_tree(UiTreeRequest {
                    window: args.window,
                    pid: args.pid,
                    app: args.app,
                    query: args.query,
                    max_nodes: args.max_nodes,
                    max_depth: None,
                })
                .await?;
            Ok(Reply::new(json_of(&tree), format::tree(&tree, args.bounds)))
        }
        "ui_action" => {
            let args: ActArgs = parse(arguments)?;
            let report = driver
                .ui_act(UiActRequest {
                    element: args.element,
                    action: action(&args.action)?,
                    value: args.value,
                })
                .await?;
            Ok(acted(report))
        }
        "find_text" => {
            let args: TextArgs = parse(arguments)?;
            let (capture, boxes) = driver.find_text(args.text.clone(), args.capture).await?;
            let text = format::found(capture, args.text.as_deref(), &boxes);
            Ok(Reply::new(
                json!({ "capture": capture, "matches": boxes }),
                text,
            ))
        }
        "list_windows" => {
            let args: WindowArgs = parse(arguments)?;
            let windows = driver.windows(WindowsRequest { app: args.app }).await?;
            let text = format::windows(&windows);
            Ok(Reply::new(json!({ "windows": windows }), text))
        }
        "focus_window" => {
            let args: WindowArgs = parse(arguments)?;
            driver
                .focus(FocusRequest {
                    window: args.window,
                    pid: args.pid,
                    app: args.app,
                })
                .await?;
            Ok(Reply::new(json!({}), "focused".into()))
        }
        "launch" => {
            let args: LaunchArgs = parse(arguments)?;
            let reply = driver
                .launch(LaunchRequest {
                    target: args.target,
                    args: args.args,
                })
                .await?;
            let text = match reply.pid {
                Some(pid) => format!("launched, pid {pid}"),
                None => "launched".into(),
            };
            Ok(Reply::new(json_of(&reply), text))
        }
        "run_command" => {
            let args: CommandArgs = parse(arguments)?;
            let reply = driver
                .exec(ExecRequest {
                    command: args.command,
                    shell: shell(args.shell.as_deref())?,
                    cwd: args.cwd,
                    stdin: args.stdin,
                    timeout_ms: args.timeout_secs.map(|secs| secs.saturating_mul(1000)),
                    ..Default::default()
                })
                .await?;
            Ok(Reply::new(json_of(&reply), format::exec(&reply)))
        }
        "start_job" => {
            let args: CommandArgs = parse(arguments)?;
            let reply = driver
                .spawn(SpawnRequest {
                    command: args.command,
                    shell: shell(args.shell.as_deref())?,
                    cwd: args.cwd,
                    ..Default::default()
                })
                .await?;
            let text = format!(
                "job {} started{}; read its output with job action=output id={}",
                reply.job,
                reply
                    .pid
                    .map(|pid| format!(" (pid {pid})"))
                    .unwrap_or_default(),
                reply.job
            );
            Ok(Reply::new(json_of(&reply), text))
        }
        "job" => {
            let args: JobArgs = parse(arguments)?;
            let id = || {
                args.id
                    .ok_or_else(|| Failure::invalid("this job action needs an id"))
            };
            match args.action.as_str() {
                "list" => {
                    let jobs = driver.jobs().await?;
                    let text = format::jobs(&jobs.jobs);
                    Ok(Reply::new(json_of(&jobs), text))
                }
                "output" => {
                    let reply = driver
                        .job_output(JobOutputRequest {
                            job: id()?,
                            offset: args.offset,
                            max_bytes: None,
                        })
                        .await?;
                    Ok(Reply::new(json_of(&reply), format::job_output(&reply)))
                }
                "kill" => {
                    driver.job_kill(id()?).await?;
                    Ok(Reply::new(json!({}), "killed".into()))
                }
                other => Err(Failure::invalid(format!(
                    "job action {other:?}: use list, output or kill"
                ))),
            }
        }
        "read_file" => {
            let args: ReadArgs = parse(arguments)?;
            let (reply, bytes) = driver
                .read_file(ReadFileRequest {
                    path: args.path,
                    offset: args.offset,
                    max_bytes: Some(args.max_bytes.unwrap_or(256 * 1024)),
                })
                .await?;
            // A chunk may cut a character at either end: the text keeps the
            // whole characters, and says where to read on.
            let (header, body) = match format::utf8_window(&bytes, reply.offset > 0) {
                Some((skipped, text)) => {
                    let start = reply.offset + skipped as u64;
                    let end = start + text.len() as u64;
                    let more = if end >= reply.size {
                        " (to the end)".to_string()
                    } else {
                        format!("; more follows: read from offset {end}")
                    };
                    (
                        format!("bytes {start}..{end} of {}{more}", reply.size),
                        text.to_string(),
                    )
                }
                None => {
                    let excerpt = bytes.get(..bytes.len().min(4096)).unwrap_or_default();
                    (
                        format!(
                            "{} bytes from offset {} of {}",
                            bytes.len(),
                            reply.offset,
                            reply.size
                        ),
                        format!(
                            "(binary; first {} bytes as base64)\n{}",
                            excerpt.len(),
                            base64::engine::general_purpose::STANDARD.encode(excerpt)
                        ),
                    )
                }
            };
            // Programs get every byte read, whatever it encodes.
            Ok(Reply {
                data: Some(bytes),
                ..Reply::new(json_of(&reply), format!("{header}\n{body}"))
            })
        }
        "write_file" => {
            let args: WriteArgs = parse(arguments)?;
            let data = match (args.content, args.base64) {
                (Some(text), None) => text.into_bytes(),
                (None, Some(encoded)) => base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|_| Failure::invalid("invalid base64"))?,
                _ => return Err(Failure::invalid("give exactly one of content and base64")),
            };
            let reply = driver
                .write_file(
                    WriteFileRequest {
                        path: args.path,
                        append: args.append,
                        create_dirs: args.create_dirs,
                    },
                    &data,
                )
                .await?;
            let text = format!("wrote {} bytes", reply.written);
            Ok(Reply::new(json_of(&reply), text))
        }
        "list_dir" => {
            let args: PathArgs = parse(arguments)?;
            let reply = driver
                .list_dir(ListDirRequest {
                    path: args.path,
                    max_entries: None,
                })
                .await?;
            Ok(Reply::new(json_of(&reply), format::listing(&reply)))
        }
        "wait" => {
            let args: WaitArgs = parse(arguments)?;
            let seconds = if args.seconds.is_finite() {
                args.seconds.clamp(0.0, 30.0)
            } else {
                0.0
            };
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            Ok(Reply::new(
                json!({ "waited_seconds": seconds }),
                format!("waited {seconds} s"),
            ))
        }
        other => Err(Failure::invalid(format!("no tool {other:?}"))),
    }
}

fn acted(report: ActionReport) -> Reply {
    Reply::new(json_of(&report), format::report(&report))
}
