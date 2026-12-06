//! The tools: their schemas, and each call to the driver.

use super::format;
use base64::Engine;
use pb_mapper_computer_agent::Driver;
use pb_mapper_computer_agent::{Gesture, Target, Via};
use pb_mapper_computer_proto::{
    ExecRequest, Failure, FocusRequest, ImageFormat, JobOutputRequest, LaunchRequest,
    ListDirRequest, MouseButton, ReadFileRequest, ScreenshotRequest, Shell, SpawnRequest,
    UiActRequest, UiAction, UiTreeRequest, WindowsRequest, WriteFileRequest,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::Duration;

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

fn tool(name: &str, description: &str, input: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input })
}

const VIA: &str = "auto (default): computer service, else remote desktop; native; desktop";

pub(super) fn list() -> Value {
    let point = |what: &str| json!({ "type": "number", "description": format!("{what}, in pixels of the capture") });
    let capture = json!({ "type": "integer", "description": "The capture the pixels belong to; the latest when omitted" });
    let after =
        json!({ "type": "boolean", "description": "Return a screenshot taken after the action" });
    Value::Array(vec![
        tool(
            "computer_status",
            "Show the remote computer: OS, displays, permissions, what is enabled, and whether the computer service and the remote desktop fallback are reachable.",
            schema(json!({}), &[]),
        ),
        tool(
            "screenshot",
            "Take a screenshot. Returns the picture and its capture id; x/y in other tools are pixels of this picture.",
            schema(
                json!({
                    "display": { "type": "integer", "description": "Display id from computer_status; the main display when omitted" },
                    "window": { "type": "integer", "description": "Only this window's area (window ids come from list_windows)" },
                    "max_size": { "type": "integer", "description": "Longest side in pixels (default 1568; 0 = full resolution)" },
                    "format": { "type": "string", "enum": ["png", "jpeg"] },
                    "via": { "type": "string", "enum": ["auto", "native", "desktop"], "description": VIA },
                }),
                &[],
            ),
        ),
        tool(
            "click",
            "Click a pixel (x, y), an accessibility element (element), or text on screen (text). Elements are pressed through accessibility, falling back to a click on their centre.",
            schema(
                json!({
                    "x": point("Horizontal position"), "y": point("Vertical position"),
                    "element": { "type": "string", "description": "Element id from ui_tree, such as s3:17" },
                    "text": { "type": "string", "description": "Visible text to click, found by text recognition" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "count": { "type": "integer", "minimum": 1, "maximum": 3, "description": "2 for a double click" },
                    "capture": capture, "screenshot": after,
                }),
                &[],
            ),
        ),
        tool(
            "move_pointer",
            "Move the pointer to a pixel, to hover.",
            schema(
                json!({ "x": point("Horizontal position"), "y": point("Vertical position"), "capture": capture, "screenshot": after }),
                &["x", "y"],
            ),
        ),
        tool(
            "drag",
            "Press at one pixel, move to another and release.",
            schema(
                json!({
                    "from_x": point("Start x"), "from_y": point("Start y"), "to_x": point("End x"), "to_y": point("End y"),
                    "button": { "type": "string", "enum": ["left", "right", "middle"] }, "capture": capture, "screenshot": after,
                }),
                &["from_x", "from_y", "to_x", "to_y"],
            ),
        ),
        tool(
            "scroll",
            "Scroll by notches, at a pixel or where the pointer is: dy > 0 scrolls down, dx > 0 right.",
            schema(
                json!({ "dy": { "type": "integer" }, "dx": { "type": "integer" }, "x": point("Where to scroll x"), "y": point("Where to scroll y"), "capture": capture, "screenshot": after }),
                &[],
            ),
        ),
        tool(
            "type_text",
            "Type text into the focused control, or set an element's value through accessibility.",
            schema(
                json!({ "text": { "type": "string" }, "element": { "type": "string", "description": "Element id to set instead of typing" }, "screenshot": after }),
                &["text"],
            ),
        ),
        tool(
            "press_keys",
            "Press a key chord such as \"enter\", \"cmd+s\", \"ctrl+shift+t\", \"alt+f4\"; \"primary\" means Cmd on macOS and Ctrl on Windows.",
            schema(
                json!({ "keys": { "type": "string" }, "repeat": { "type": "integer", "minimum": 1, "maximum": 50 }, "screenshot": after }),
                &["keys"],
            ),
        ),
        tool(
            "ui_tree",
            "List a window's accessibility elements (role, name, value, actions) with ids to act on. The focused window by default.",
            schema(
                json!({
                    "window": { "type": "integer" }, "app": { "type": "string", "description": "App name, as list_windows shows it" },
                    "pid": { "type": "integer" }, "query": { "type": "string", "description": "Only elements whose role, name or value contains this" },
                    "max_nodes": { "type": "integer", "description": "Default 300" }, "bounds": { "type": "boolean", "description": "Include screen bounds" },
                }),
                &[],
            ),
        ),
        tool(
            "ui_action",
            "Act on an accessibility element: press, focus, set_value, show_menu, expand, collapse, toggle, select, scroll_into_view, increment, decrement, confirm, cancel, raise.",
            schema(
                json!({ "element": { "type": "string" }, "action": { "type": "string" }, "value": { "type": "string", "description": "For set_value" }, "screenshot": after }),
                &["element", "action"],
            ),
        ),
        tool(
            "find_text",
            "Find text in a capture by text recognition: where each match is, in the capture's pixels. Without text, lists every line read.",
            schema(
                json!({ "text": { "type": "string" }, "capture": capture }),
                &[],
            ),
        ),
        tool(
            "list_windows",
            "List the on-screen windows: id, app, pid, title, bounds, focus.",
            schema(json!({ "app": { "type": "string" } }), &[]),
        ),
        tool(
            "focus_window",
            "Bring a window or app to the front.",
            schema(
                json!({ "window": { "type": "integer" }, "app": { "type": "string" }, "pid": { "type": "integer" } }),
                &[],
            ),
        ),
        tool(
            "launch",
            "Open an app (name, macOS bundle id or path), a file or a URL.",
            schema(
                json!({ "target": { "type": "string" }, "args": { "type": "array", "items": { "type": "string" } } }),
                &["target"],
            ),
        ),
        tool(
            "run_command",
            "Run a command on the remote computer and wait for it: exit code, stdout and stderr (start and end kept). The user's login shell on macOS/Linux, PowerShell on Windows.",
            schema(
                json!({
                    "command": { "type": "string" }, "cwd": { "type": "string", "description": "Working directory; the home directory by default" },
                    "timeout_secs": { "type": "integer", "description": "Default 120, at most 3600" },
                    "shell": { "type": "string", "enum": ["default", "sh", "bash", "cmd", "powershell", "pwsh"] },
                    "stdin": { "type": "string" },
                }),
                &["command"],
            ),
        ),
        tool(
            "start_job",
            "Start a long-running command in the background (the app under test, a dev server); read its output with job.",
            schema(
                json!({ "command": { "type": "string" }, "cwd": { "type": "string" }, "shell": { "type": "string", "enum": ["default", "sh", "bash", "cmd", "powershell", "pwsh"] } }),
                &["command"],
            ),
        ),
        tool(
            "job",
            "Background jobs: list them, read one's output from an offset, or kill it with its process tree.",
            schema(
                json!({ "action": { "type": "string", "enum": ["list", "output", "kill"] }, "id": { "type": "integer" }, "offset": { "type": "integer", "description": "First byte to read; use the next offset a read returned" } }),
                &["action"],
            ),
        ),
        tool(
            "read_file",
            "Read a file on the remote computer (text, or a base64 excerpt of binary). ~ is the home directory.",
            schema(
                json!({ "path": { "type": "string" }, "offset": { "type": "integer" }, "max_bytes": { "type": "integer", "description": "Default 256 KiB" } }),
                &["path"],
            ),
        ),
        tool(
            "write_file",
            "Write a text file on the remote computer.",
            schema(
                json!({ "path": { "type": "string" }, "content": { "type": "string" }, "append": { "type": "boolean" }, "create_dirs": { "type": "boolean" } }),
                &["path", "content"],
            ),
        ),
        tool(
            "list_dir",
            "List a directory on the remote computer.",
            schema(json!({ "path": { "type": "string" } }), &["path"]),
        ),
        tool(
            "wait",
            "Wait for the screen to settle or a program to start.",
            schema(
                json!({ "seconds": { "type": "number", "minimum": 0, "maximum": 30 } }),
                &["seconds"],
            ),
        ),
    ])
}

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

/// The MCP result of tool `name` with `arguments`.
pub(super) async fn call(driver: &Driver, name: &str, arguments: Value) -> Value {
    match run(driver, name, arguments).await {
        Ok(content) => json!({ "content": content, "isError": false }),
        Err(failure) => json!({
            "content": [format::text(format!("error ({}): {}", failure.kind.as_str(), failure.message))],
            "isError": true,
        }),
    }
}

/// The report of an action, with a screenshot after it when asked.
async fn acted(
    driver: &Driver,
    report: pb_mapper_computer_agent::ActionReport,
    screenshot: bool,
) -> Result<Vec<Value>, Failure> {
    let mut content = vec![format::text(format::report(&report))];
    if screenshot {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let via = match report.tier {
            pb_mapper_computer_agent::Tier::Native => Via::Auto,
            pb_mapper_computer_agent::Tier::Desktop => Via::Desktop,
        };
        let shot = driver.screenshot(ScreenshotRequest::default(), via).await?;
        content.extend(format::shot(&shot));
    }
    Ok(content)
}

async fn run(driver: &Driver, name: &str, arguments: Value) -> Result<Vec<Value>, Failure> {
    match name {
        "computer_status" => Ok(vec![format::text(
            serde_json::to_string_pretty(&driver.status().await).unwrap_or_default(),
        )]),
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
            Ok(format::shot(&shot))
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
            Ok(vec![format::text(format::tree(&tree, args.bounds))])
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
            Ok(vec![format::text(format::found(
                capture,
                args.text.as_deref(),
                &boxes,
            ))])
        }
        "list_windows" => {
            let args: WindowArgs = parse(arguments)?;
            let windows = driver.windows(WindowsRequest { app: args.app }).await?;
            Ok(vec![format::text(format::windows(&windows))])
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
            Ok(vec![format::text("focused".into())])
        }
        "launch" => {
            let args: LaunchArgs = parse(arguments)?;
            let reply = driver
                .launch(LaunchRequest {
                    target: args.target,
                    args: args.args,
                })
                .await?;
            Ok(vec![format::text(match reply.pid {
                Some(pid) => format!("launched, pid {pid}"),
                None => "launched".into(),
            })])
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
            Ok(vec![format::text(format::exec(&reply))])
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
            Ok(vec![format::text(format!(
                "job {} started{}; read its output with job action=output id={}",
                reply.job,
                reply
                    .pid
                    .map(|pid| format!(" (pid {pid})"))
                    .unwrap_or_default(),
                reply.job
            ))])
        }
        "job" => {
            let args: JobArgs = parse(arguments)?;
            let id = || {
                args.id
                    .ok_or_else(|| Failure::invalid("this job action needs an id"))
            };
            match args.action.as_str() {
                "list" => Ok(vec![format::text(format::jobs(&driver.jobs().await?.jobs))]),
                "output" => {
                    let reply = driver
                        .job_output(JobOutputRequest {
                            job: id()?,
                            offset: args.offset,
                            max_bytes: None,
                        })
                        .await?;
                    Ok(vec![format::text(format::job_output(&reply))])
                }
                "kill" => {
                    driver.job_kill(id()?).await?;
                    Ok(vec![format::text("killed".into())])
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
            Ok(vec![format::text(format!("{header}\n{body}"))])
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
            Ok(vec![format::text(format!("wrote {} bytes", reply.written))])
        }
        "list_dir" => {
            let args: PathArgs = parse(arguments)?;
            let reply = driver
                .list_dir(ListDirRequest {
                    path: args.path,
                    max_entries: None,
                })
                .await?;
            Ok(vec![format::text(format::listing(&reply))])
        }
        "wait" => {
            let args: WaitArgs = parse(arguments)?;
            let seconds = if args.seconds.is_finite() {
                args.seconds.clamp(0.0, 30.0)
            } else {
                0.0
            };
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            Ok(vec![format::text(format!("waited {seconds} s"))])
        }
        other => Err(Failure::invalid(format!("no tool {other:?}"))),
    }
}
