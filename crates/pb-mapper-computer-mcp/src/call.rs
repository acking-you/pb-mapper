//! Each tool's call to the driver, and what it answers.

use crate::format;
use crate::reply::{Part, Reply};
use base64::Engine;
use pb_mapper_computer_agent::{ActionReport, Driver, Gesture, Shot, Target, Tier, Via};
use pb_mapper_computer_proto::{
    ExecRequest, Failure, FocusRequest, ImageFormat, JobOutputRequest, LaunchRequest,
    ListDirRequest, MouseButton, ReadFileRequest, ScreenshotRequest, Shell, SpawnRequest,
    UiActRequest, UiAction, UiTreeRequest, WindowsRequest, WriteFileRequest,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, Failure> {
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
    #[serde(default)]
    screenshot: bool,
}

#[derive(Deserialize)]
struct DragArgs {
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    button: Option<String>,
    capture: Option<u32>,
    #[serde(default)]
    screenshot: bool,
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
    #[serde(default)]
    screenshot: bool,
}

#[derive(Deserialize)]
struct TypeArgs {
    text: String,
    element: Option<String>,
    #[serde(default)]
    screenshot: bool,
}

#[derive(Deserialize)]
struct KeysArgs {
    keys: String,
    repeat: Option<u32>,
    #[serde(default)]
    screenshot: bool,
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
    #[serde(default)]
    screenshot: bool,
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
    content: String,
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
    if name == "computer_session_state" {
        return Ok(state_reply(&fleet.session_state(computer)?));
    }
    let driver = fleet.driver(computer)?;
    call(&driver, name, arguments).await
}

/// The answer of tool `name` on `driver`, with `arguments` as its input
/// schema has them.
pub async fn call(driver: &Driver, name: &str, arguments: Value) -> Result<Reply, Failure> {
    match name {
        "computer_session_state" => Ok(state_reply(&driver.session_state())),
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
            acted(driver, report, args.screenshot).await
        }
        "move_pointer" => {
            let args: Pointer = parse(arguments)?;
            let (Some(x), Some(y)) = (args.x, args.y) else {
                return Err(Failure::invalid("move_pointer needs x and y"));
            };
            let report = driver.gesture(Gesture::Move { x, y }, args.capture).await?;
            acted(driver, report, args.screenshot).await
        }
        "drag" => {
            let args: DragArgs = parse(arguments)?;
            let gesture = Gesture::Drag {
                from: (args.from_x, args.from_y),
                to: (args.to_x, args.to_y),
                button: button(args.button.as_deref())?,
            };
            let report = driver.gesture(gesture, args.capture).await?;
            acted(driver, report, args.screenshot).await
        }
        "scroll" => {
            let args: ScrollArgs = parse(arguments)?;
            if args.dx == 0 && args.dy == 0 {
                return Err(Failure::invalid("scroll needs dx or dy"));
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
            acted(driver, report, args.screenshot).await
        }
        "type_text" => {
            let args: TypeArgs = parse(arguments)?;
            let report = driver.type_text(args.text, args.element).await?;
            acted(driver, report, args.screenshot).await
        }
        "press_keys" => {
            let args: KeysArgs = parse(arguments)?;
            let mut report = None;
            for _ in 0..args.repeat.unwrap_or(1).clamp(1, 50) {
                report = Some(driver.keys(args.keys.clone()).await?);
            }
            let report = report.ok_or_else(|| Failure::invalid("nothing pressed"))?;
            acted(driver, report, args.screenshot).await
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
            acted(driver, report, args.screenshot).await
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
            let reply = driver
                .write_file(
                    WriteFileRequest {
                        path: args.path,
                        append: args.append,
                        create_dirs: args.create_dirs,
                    },
                    args.content.as_bytes(),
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

/// The report of an action, with a screenshot after it when asked.
async fn acted(driver: &Driver, report: ActionReport, screenshot: bool) -> Result<Reply, Failure> {
    let mut result = json_of(&report);
    let mut parts = vec![Part::Text(format::report(&report))];
    if screenshot {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let via = match report.tier {
            Tier::Native => Via::Auto,
            Tier::Desktop => Via::Desktop,
        };
        let shot = driver.screenshot(ScreenshotRequest::default(), via).await?;
        if let Some(result) = result.as_object_mut() {
            result.insert("screenshot".into(), shot_json(&shot));
        }
        parts.extend(format::shot(&shot));
    }
    Ok(Reply {
        result,
        parts,
        data: None,
    })
}
