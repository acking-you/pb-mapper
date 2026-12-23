# Computer use：让 agent 操作另一台电脑

常用操作参见[可视化操作台、连招和本次共享](agent-remote-control.zh-CN.md)。可以直接从界面或 REST / MCP 调用同一批动作。共享文件不需要开启任意路径的文件读写权限。

在 macOS 上开发、却要在 Windows 上做图形化调试时，本地的 agent（Claude Code 等）需要“看见”
并“操作”另一台机器：截图、点击、输入、读控件树，同时还能跑构建命令、读写文件、接 ssh。
`pb-mapper-computer` 把这些统一成一个 pb-mapper 服务：沿用 pb-mapper 的 LAN → 直连打洞 → relay
路径，以及远程桌面已有的证书钉扎与令牌；原生能力失败时自动回退到远程桌面会话。

在应用中，已保存电脑的「仅中继」也适用于 Agent、主动检查和预览，包括原生服务与桌面回退。
更改选路会关闭这台电脑原有的 Agent 连接并作废旧截图。仅更名不影响连接。
仅为 Agent 添加的电脑继续沿用全局设置，已有邀请与 `Fleet::replace` 调用仍可使用。

## SDK

Rust 开启 `computer-use` 后可用 `pb_mapper::computer` 下的 `Driver`、`Fleet`、
`ComputerHost` 和协议类型。通过 `pb_mapper::desktop::access` 管理分角色邀请，
只把 Agent 邀请交给驱动。需要嵌入本机 REST 和 MCP 服务时开启 `computer-gateway`。
这些功能默认关闭。运行以下示例可以在合成桌面上完成截图、点击、旁观和接管。

```sh
cargo run -p pb-mapper --features computer-use --example computer_loopback
```

Node.js 与 Bun 使用 [`pb-mapper/computer`](../js/README.md#computer-use)。
`ComputerClient` 只连本机网关。`computers()`、`tools()` 和 `sessionState(id)`
只读本机记录。`check(id)` 会主动连接并可能取图，`call(id, tool, args)`
调用相同的 Agent 工具。客户端不会重复下发丢失回执的操作。

## 借鉴 cua 的什么

[trycua/cua](https://github.com/trycua/cua) 的 Cua Driver 与 cua-spacesd 是这一设计的参照，
取舍如下：

| cua 的做法 | 这里的对应 |
| --- | --- |
| 控件树与截图一起观察，元素用快照绑定的 token（`s<hex>:N`）引用 | `ui_tree` 返回 `s<快照>:<序号>`，主机保留最近 4 个快照里的元素句柄，过期即 `stale` |
| 一个属性批量取回（`AXUIElementCopyMultipleAttributeValues`、UIA `BuildUpdatedCache`） | 同样：macOS 一次往返取 11 个属性，Windows 一次缓存整棵控制视图子树 |
| 无名包装节点折叠、节点预算与时限、紧凑的 Markdown 树 | 同样：`AXGroup`/`Pane` 等无名无动作节点不占深度，默认 300 个节点、5–8 秒截止 |
| 先元素动作，失败再像素点击；结果说明走了哪条路（route） | `ui_action`/元素点击先走无障碍动作，应用不支持时点击元素中心；每个结果带 `via` 与回退原因 |
| `capture_id` 把像素点击绑定到某张截图 | 每张截图有 capture 编号，坐标永远是那张图的像素，由截图所走的路径换算 |
| 最长边约 1568 像素的截图（模型不再二次缩放，点击不偏） | 默认 `max_size` 1568 |
| cua-spacesd：shell、文件与 GUI 同在一个服务、一个令牌之后，进程输出用偏移续读 | 同一个 `computer:<name>` 服务提供 `exec`、后台任务（环形缓冲 + 绝对偏移）、文件与 GUI |
| 错误是稳定的 kind，而不是文案 | `FailureKind`（`secure_desktop`、`permission_denied`、`stale`……），回退只看 kind |

不同之处：传输不用 WebSocket/gRPC 与云端 relay，而是 pb-mapper 隧道（relay 只转发 TLS 密文）；
“回退”不是退到前台注入，而是退到 pb-mapper 已有的远程桌面会话。后台投递（SkyLight
`SLEventPostToPid`、`PostMessage`）、树的增量 diff、`run_steps` 批处理留作后续。

## 结构

```text
被操作的机器                                         agent 所在的机器
pb-mapper-computer serve                              pb-mapper-computer mcp  ◀── Claude Code（MCP stdio）
  computer:<name>  ─┐                                   Driver：回退链 + capture 坐标 + OCR
    GUI 线程：ComputerBackend（AX/UIA、截图、输入）     │
    shell：exec、后台任务（进程树一起杀）               │   LAN → 直连 → relay
    files、forward（ssh 等 TCP 端口）                   │   TLS 1.3，钉扎证书 + bearer 令牌
  desktop:<name>   ─┘  同一身份的远程桌面（回退）   ◀──┘
```

| crate | 职责 |
| --- | --- |
| `pb-mapper-computer-proto` | 请求、回复、按键组合、坐标几何、`pbc1.` 邀请；无 I/O |
| `pb-mapper-computer-backend` | 各系统要实现的接缝：`ComputerBackend`、截图尺寸规划 |
| `pb-mapper-computer-mac` / `-win` | macOS（AX、CGEvent、ScreenCaptureKit）与 Windows（UIA、`SendInput`）后端 |
| `pb-mapper-computer-android` | Android 后端：把请求规划成 App 无障碍服务的调用（点按、手势、全局动作、控件树），经 `pb-mapper-android-bridge` 交给服务，本身不调用系统 API |
| `pb-mapper-android-bridge` | Rust 主机与 App 的 Android 服务之间的接缝：只拉取的队列（computer use 的调用、远程桌面控制者的输入、屏幕共享的采集与编码），无系统 API、无 JNI；远程桌面主机的 Android 平台也用它 |
| `pb-mapper-computer-shell` | 命令、后台任务、文件；每条命令一棵进程树，整体杀掉 |
| `pb-mapper-computer-host` | 被操作端：服务、GUI 线程、转发；本身不调用系统 API |
| `pb-mapper-computer-ocr` | 文字识别（macOS 控制端用 Vision）与点击匹配规则 |
| `pb-mapper-computer-actions` | 按调用者和动作编号保存有界的内存回执，不保存截图和输入内容 |
| `pb-mapper-computer-agent` | 控制端：`Remote` 客户端、`DesktopLink`（无解码器的远程桌面观看者，取 JPEG）、`Driver` 回退链 |
| `pb-mapper-computer-fleet` | 一组电脑（`Fleet`）：每台凭邀请可达，首次使用时才建 `Driver`；检测与预览；`Reach` 接受 `pba1.`、`pbc1.` 和 `pbd1.` 邀请 |
| `pb-mapper-computer-mcp` | MCP 工具：目录、结构化结果、与传输无关的 JSON-RPC 处理（stdio 服务一台电脑，或一组电脑） |
| `pb-mapper-computer-gateway` | 网关：把一组电脑提供给本机 agent，本机回环地址上的 MCP（Streamable HTTP）与 REST |
| `pb-mapper-computer-cli` | 二进制 `pb-mapper-computer`：`serve`、`mcp`、`gateway`、`exec`、`proxy`、`screenshot`、`status` |

computer 服务与远程桌面共用一个 `HostIdentity`：同一张证书、同一个令牌，靠不同的 ALPN
（`pb-mapper/computer/1` 与 `pb-mapper/desktop/2`）区分，互相握手即失败（Android 手机例外：屏幕与
agent 各用一份身份，见 [Android：无障碍服务](#android无障碍服务)）。`pbc1.` 邀请里装着
服务名、证书指纹、令牌，以及（开启回退时）同一主机的桌面邀请。分角色共享使用独立的 Agent 令牌。
computer 库随 SDK 发布，独立的 `pb-mapper-computer` CLI 由 `pb-mapper-computer-cli` 提供。
`pb-mapper` 中继 CLI 不链接任何采集、输入代码。

## 并发观看

主机允许控制时，应用打开远程桌面并收到新鲜画面后会自动加入操控。选择「查看」会立即停止输入，重新连接同一会话也会保持查看。画质面板显示当前编码、本端支持的编码、视频成员共同支持的编码和剩余席位。原生截图不占桌面席位。

桌面回退只订阅按需 JPEG，先加入也不会锁定后来者的视频编码。一个订阅占 4 个席位中的 1 个，热备不另占位置。没有请求时不编码。主机合并同时到达的请求，每次抓图至少间隔 250 毫秒，只保留每个订阅者最新的待处理请求和待发图片。切换桌面后丢弃旧图。

新端协商 `room_info` 和 `jpeg_stills`。认证后区分 `room_full`、`no_common_codec`、`room_restarting` 与 `control_denied`，未协商的旧查看器收到原有的 `busy`。旧版主机会在协商视频之前拒绝静帧请求。优先升级主机。如果只能使用旧版，先在 Agent 电脑列表主动测试，确认无人观看后点“仅本次开启旧版视频”。这会建立一条可能影响其他观看者的 JPEG 视频连接，断开后不会自动重复切换。该确认只在本地应用提供，REST 和 MCP 均不能代为确认。

## 看见 Agent 操作

双方支持 `operator_cursors` 时，查看器在画面上标出每名操作者最近一次生效的指针位置。
颜色、角色和编号与成员列表对应。自己的位置用圆环标出，保留系统光标形状。
多人指向同一点时错开标签，显示相同的像素坐标。鼠标点击有短暂光圈，开启「减少动态效果」后省略。
键盘和无障碍动作只传类别，不传输入内容或控件名称。没有坐标时仅显示动作。
动作提示最多保留 2.4 秒，指针位置可继续显示。切屏、暂停、画面过期或进入安全桌面时隐藏。
这些标记仅绘制在查看器中，不会改变系统指针。

旧端协商 `agent_activity` 后可以显示短暂的单个 Agent 标记，否则沿用普通参与者指针。
Rust 通过 `Viewer::view().agent_activity`、`ViewerStatus::agent_activity` 或
`Driver::session_state().agent_activity` 读取最近的动作。
Node、REST 和 MCP 的会话快照也提供 `agent_activity`。历史路径记录不保存输入位置。

## 分角色邀请与接管

在正在共享的电脑上选择「分别邀请旁观者、所有者和 Agent」。
确认后会换用新的主机身份并断开旧连接。此时普通桌面邀请
`pbd1.` 仅可旁观，包括从旧客户端连接。主机可以在共享卡片中另行复制
所有者邀请 `pbo1.` 和 Agent 邀请 `pba1.`。前者用桌面查看器打开，
后者在 Computer Use 中添加。Windows 后台共享支持 Agent 静帧和鼠键，
通过应用共享并启用原生服务才能使用额外的无障碍、命令和文件能力。
从 Windows 后台服务切回应用共享，或把共享迁移到另一个中继或命名空间时，
旧邀请失效，分角色设置保留。请重新签发所有者邀请，并为每个 Agent 单独签发
一份邀请。普通邀请仍只能旁观。没有启用分角色邀请的旧共享保留原策略。

邀请是持有者凭证，请私下交付。服务端只在内存保存临时授权的摘要。
所有者邀请最多四份，Agent 邀请数受设备操控上限约束，有效期一小时。停止或重启共享、
改为只读或结束全部会话会使临时授权失效。旁观者「申请控制」仅通知
被控端，仍须获得独立邀请。任何客户端自报的身份或邀请前缀都不能提权。

所有者可用「接管并断开 Agent」。独立的管理连接不占观看席位。
同一版本下只有首个有效请求生效，主机按所有者和请求号记住最近十六个操作。
主机先撤销 Agent 在桌面主备连接、静帧和原生服务的授权，清理按键、
输入队列和控件树，结束转发并等待命令及任务收尾。尚未清理完时显示剩余数，
无法核实时保持禁用。待处理数归零后，请在主机核实清理结果。接管者
（尚无接管者时为任一已配对所有者）可选「已核实收尾，释放控制权」，
回到只读状态。该操作不改变原来的接管回执。已交给系统的操作和已发出的历史画面无法撤回。
回应丢失时用「重新查询状态」，确认归属、画面和控制均就绪后才能输入。
其他旁观者继续观看。释放控制不会恢复原 Agent，必须由主机重新邀请。

SDK 使用 `HostIdentity::generate_paired()`、`Host::issue_invitation` 和
`Viewer::manage`，原生服务接收运行中桌面主机的 `host.identity()`。
双方声明 `scoped_control` 或 `shared_control` 后，`ViewerStatus.access` 提供授权版本、归属和
清理状态。离线验收命令为
`cargo test -p pb-mapper-computer-agent --test computer a_paired_owner`。
测试使用合成画面和回环中继，覆盖满员接管、两位所有者竞争、延迟输入、
旧授权被拒、保留旁观者和重新邀请，在 Unix 上还检查后台任务取消。

## 操控人数和多 Agent 指针

在「共享本机」或「AI 代理」里打开「操作成员与人数上限」。本地保存后立即生效，重启仍然保留。
分角色共享时，可在名单中查看已连接和预留的名额、指针坐标，或单独撤销某个 Agent。
Windows 后台共享通过第 17 版辅助服务执行相同操作，旧服务需要在应用内更新。
Android 仍使用独立的屏幕和 Agent 凭据，共用同一台设备的名额和指针列表。

设备的 `ControlLimits` 默认总共 4 位、真人最多 4 位、Agent 最多 4 位。
三个限制同时生效。总数可设为 1–8，真人 1–4，Agent 0–8。
真人至少保留接管资格。分角色模式下仍由一位所有者主持，接管会先撤销 Agent。
普通共享允许多位真人和 Agent 同时操控，无须交接。比如两位真人和两位使用独立原生连接的 Agent 可以各自移动指针。
一台电脑仍只有一个系统指针，主机会按顺序处理输入，拖动和按住组合键期间其他人需要等到释放。
座位暂满或系统拒绝输入时，查看器显示原因，每隔至少 3 秒重试获取控制。Windows 上请核对目标窗口和共享程序的权限。
只有主机仍允许控制、查看器可见且画面新鲜时才会重试。失败的按键与点击不会重放。旁观者邀请不会自动申请权限。

桌面视频和静帧合用的 4 个观看席位独立计算。
仅使用原生服务的 Agent 不占观看席位。提高操控上限不会提高视频容量。

- 启动前设置 Rust `HostOptions.control_limits`，运行中用 `Host::control_limits` 和
  `Host::set_control_limits`。小于已分配名额的调整会被拒绝，不会强行断开现有授权。
- 每个 Agent 单独调用 `Host::issue_numbered(Role::Agent)`。返回本轮共享的编号和
  私密邀请。签发即保留一席，直到撤销、过期或本轮共享结束。同一份邀请的桌面、
  热备和原生连接共用一个身份。共享同一份邀请的多个客户端无法彼此独立。
  没有分角色的旧凭证只能按操控连接计数，无法可靠识别人和 Agent，推荐先分角色。
- 用 `Host::operators()` 查看名单。`Host::revoke_agent(participant).await` 只撤销指定
  Agent 及其关联连接和任务。确认收尾结果后再分配名额。授权变更不复用编号。
- `operator_cursors` 经双方协商后发送最新快照。每个编号有独立的位置和动作。
  动作在 2.4 秒后消失，位置保留到断开、撤销、清空或切换画面。仅展示当前显示器的
  有效位置。旧端仍按协商结果使用 `agent_activity` 或普通参与者指针。
- `Viewer::operators()` 和 `Viewer::watch` 在本地读取。渲染器可在 `DesktopView.operator_seq`
  改变时调用 `Viewer::operators_at(view.generation, seq)`。返回空时等待下一次画面更新。
  `Driver::operators().await`、
  Node `client.operators(id)` 和 REST/MCP 工具 `computer_operators` 可主动连接。
  `me` 是自己的操控编号，`roster.operators` 包含所有操作者。被动快照
  `session_state.operators` 带采样时间和来源，原生快照仅在主动查询时更新。
- 同一系统仍共用一个焦点和实际鼠标。组合键、拖拽和原生批次按来源执行，
  原生冲突返回 `busy`。桌面输入留在有界队列，执行前再次确认授权和画面。
  多 Agent 请先截图再操作。若其他人移动过指针，隐式点击恢复到自己的位置。
  图片、控件和任务号不能跨 Agent 使用。网关凭证可访问其整组电脑，需要隔离的
  调用方应使用分别配置的网关和独立的邀请。

离线运行 `cargo test -p pb-mapper-computer-agent --test computer multiple_agents`
验证双 Agent、旁观者、双通道、相对点击、上限、任务隔离与单独撤销。

## 在自己的查看器中绘制指针

使用同一台设备、同一轮共享的完整显示器截图和成员列表。Rust 通过
`pb_mapper::desktop::cursors::Overlay::new(display, width, height)` 创建图层，
设置 `show_self`、`coordinates`、`labels`、`activity` 及收到快照后的 `elapsed`，
然后调用 `render(&view)`。Node.js 和 Bun 可以直接使用下列接口。

```js
import { renderOperatorOverlay } from "pb-mapper/computer";

const { result: picture } = await client.call(id, "screenshot");
const view = await client.operators(id);
const svg = renderOperatorOverlay(view, picture, { showSelf: false, coordinates: true });
```

两端都在本地生成透明 SVG。它只包含有位置的成员，不改变截图、OCR 或输入坐标。
图层与整张画面一起缩放和平移。窗口、区域截图或旧端未提供 `full_display` 时，
不要把整屏指针直接套到截图上。无图层、图像失效、锁屏、换屏或断开时清空。
显示期间按快照经过的时间更新 `elapsedMs`，避免把已经过去的点击一直留在画面上。

## SDK 管理授权

被控端可在「操作成员与人数上限」里选择「复制 SDK 管理邀请」，也可调用 Rust
`Host::issue_manager_invitation()`，生成带管理权限的
所有者邀请。普通所有者能看名单、撤销某位 Agent、接管和主持共同操作。
管理者还可以调整本轮上限、签发 Agent 邀请，不能再创建管理者。邀请最多有效一小时。
管理邀请、普通所有者邀请都用 `pbo1.`，权限由主机记录决定。

Rust 调 `Viewer::administer`，Node 调 `client.owner(id, invitation).status()`。
读取 `access.revision` 后才能提交更改。Node 的 `setLimits`、`inviteAgent`、
`revokeAgent`、`takeOver`、`release`、`share`、`pause`、`resume` 和
`handOver` 都接受这个版本号。开始和恢复共同操作时，同一所有者须在观看画面。
仅第一次成功的签发回应含 `invitation`。回应丢失先查询名单，撤销未交付的授权。
不要记录邀请内容。限制调整和新邀请只影响本次共享。

网关单独提供 `POST /v1/computers/{id}/owner`，请求体包括 `invitation` 和
`command`，例如 `{"admin":{"action":"status","expected":0,"request":0}}`。
命令通过设备对应的中继策略和证书固定校验。网关不保存所有者邀请，
MCP 工具目录不包含管理操作。仅持有网关令牌或 Agent 邀请不能获得所有者权限。

## 限时共同操作

所有者连接并看到画面后，可在画面上方选择「共同操作 5 分钟」。
开始前请先核对 Agent 的工作并保存进度。切换授权会中止旧授权下的命令、
后台任务和端口转发，等待清理完成后才允许下一轮写入。
如果还没有 Agent，先从主机发出专用邀请。新加入的 Agent 等待所有者确认。
状态栏显示双方编号、剩余时间和暂停原因。真人首次移动鼠标或按键就会暂停
Agent，主机作废旧的输入和截图，释放各自按住的键和鼠标。已执行的部分可能
留在应用中。先检查前台窗口、文字和拖拽结果，再选「允许 Agent 继续」。
Agent 须重新取图。选择「交给 Agent 独立操作」会结束共同操作并恢复原有授权
范围。「接管并断开 Agent」随时可以撤销这份授权。

共同操作限本次会话。所有者离线、更换连接、显示器变化、检测到前台窗口切换、
锁屏或安全桌面时暂停 Agent。到期后须明确续期。切勿让 Agent 代填凭据、
批准提权或确认付款、删除等操作。主机会拦截可识别的删除键、解锁、显示配置
及命令、文件和转发等原生操作，但无法从任意按钮坐标判断应用内的业务含义。
需要确认时由真人接手。

双方协商 `shared_control` 后才交换共同操作状态。旧端仍使用 `scoped_control`
并在共同操作期间只读。Rust 所有者用 `Viewer::manage` 发送 `SharedStatus`、
`Share { seconds }`（1 至 900 秒）、`Pause`、`Resume` 或 `HandOver`。
`ViewerStatus.access.collaboration` 提供剩余时间和暂停原因。Agent 可从
`session_state().agent_control` 或 Node 的 `sessionState(id)`、REST 和 MCP
读取最近一次观察的授权，结合 `age_ms` 显示时效。最终由主机决定是否允许输入。
原生输入由主机校验短期截图标识、授权、显示器、可获知的前台窗口和所选窗口边界。
新版原生服务只保留最近 6 个取图标识，每个最多有效 30 秒。即使单个 Agent
独立操作，使用截图的输入也受该限制。后续按键和文字会沿用最近的原生截图目标。
点击切换前台窗口后请先重新截图，避免向错误的窗口输入。遇到 `stale` 时
重新观察并核对目标。共同操作还拒绝跨轮次输入和未绑定目标的旧式输入。

离线验收使用 `cargo test -p pb-mapper-computer-agent --test computer shared_input`。
[回环测量](benchmarks/2026-12-14-computer-use/README.md)记录共同操作、
静帧和闲置旁观对合成视频的影响。

## 回退链

| 层 | 走什么 | 何时用 |
| --- | --- | --- |
| 1 无障碍 | 主机上的 AX（macOS）/ UI Automation（Windows）元素动作 | 元素 id 的点击、`ui_action`、带 `element` 的 `type_text` |
| 2 原生 | 主机自己的截图与输入（ScreenCaptureKit / GDI，CGEvent / `SendInput`），主机屏幕坐标 | 默认的截图与像素操作 |
| 3 远程桌面 | 远程桌面会话的 JPEG 画面与桌面协议输入；控制端用 Vision 做文字识别（`find_text`、按文字点击） | 1、2 失败且失败可能由桌面绕过时 |

规则：

- 截图：先走 2；若 computer 服务不可达、返回 `secure_desktop`（UAC、锁屏）、`permission_denied`、
  `unsupported` 或 `busy`，改由远程桌面取图，结果写明回退原因。服务不可达后 20 秒内直接走远程桌面，
  不再空等。
- 像素操作跟随截图：坐标属于哪张 capture，就走拍那张图的路径换算。原生图上的点击若在原生侧失败，
  报错并提示“重新截图”——新的截图会走远程桌面，再点即可；不会把一张图的像素硬套到另一条路径上。
- 无坐标的操作（按键、输入文字、在指针处滚动）直接沿链回退。
- 元素没有所需动作（`unsupported`）时，用上次控件树里该元素的边界，在中心点击；右键菜单同理。
  超时或失败的动作可能已经生效，不再补点。双击、中键点击元素直接点中心：辅助功能没有这两种按法。
- 控件树、shell、文件、窗口只在 computer 服务上有；远程桌面层用截图 + `find_text` 代替控件树。

## 坐标

主机的屏幕空间：macOS 为全局点（主屏左上为原点，y 向下），Windows 为虚拟桌面物理像素（GUI 线程
设为 per-monitor DPI aware）。每张截图带 `origin`（图左上角在屏幕空间的位置）和 `scale`（每个屏幕
单位多少图像像素），像素 `(x, y)` 换算为 `origin + (x, y) / scale`，两个系统同一个公式。Retina
屏按 1568 宽截图时 `scale` 约为 1。整屏截图使用 `DesktopView::display_pixel(x, y, width, height)` 映射到显示器。
先乘显示器尺寸，再除以图片尺寸并向下取整，避免单精度比例使点击偏移一个像素。
图片尺寸取自 JPEG 头。已有归一化坐标时仍可用 `DesktopView::display_point`。远程桌面的截图绑定拍它时的显示器（编号、
位置、尺寸）与桌面（普通或安全桌面）：之后换了显示器、分辨率，或进入 UAC、锁屏，用它的像素操作会以
`stale` 拒绝，重新截图即可。

## 安全

- 持有 `pbc1.` 的人可以使用主机已开启的功能，可能包括命令。请私下传递，勿写入日志与服务名。
  `serve --reset-identity` 作废旧邀请。
- 端到端 TLS 1.3，控制端钉扎证书指纹，令牌常量时间比较；relay 与同命名空间的其他客户端只看得到密文，
  伪造令牌被拒（`tests/computer.rs` 覆盖）。
- `--no-shell` 关掉命令、后台任务与带参数的 `launch`，`--no-files` 关掉文件读写；`forward` 只能到
  `--forward` 列出的本机端口。这两个开关只是去掉对应的 API，不是沙箱：能操作屏幕的人仍可以打开
  终端输入命令，要限制 agent 只能看不能动，应只共享桌面且不允许控制。
- 身份默认用 macOS 钥匙串 / Windows DPAPI 封存在本机，`--ephemeral` 则每次启动换新；Linux 没有
  封存手段，总是临时身份。
- 命令在主机用户的权限下运行，进程组（Unix）/ Job Object（Windows）整体超时击杀；输出只保留首尾，
  有界。

## 使用

应用内置网关。也可以单独运行 `cargo install pb-mapper-computer-cli --locked`，
安装 `pb-mapper-computer`，其中包括 `gateway` 和 `mcp`。
中继程序仍由 `pb-mapper-cli` 单独提供。

被操作的机器（macOS 或 Windows，需在用户的交互会话中运行）：

```sh
export PB_MAPPER_SERVER=relay.example.com:7666
export MSG_HEADER_KEY=pbmt1_…            # 与控制端同一命名空间的凭据
pb-mapper-computer serve --name win-dev --forward 22 --invitation-file ~/win-dev.pbc1
```

它打印 `pbc1.` 邀请（同时写进文件，仅本人可读），同时共享桌面作为回退。Windows 上加
`--privileged` 时通过已安装的桌面助手共享，回退层可以操作 UAC 与锁屏。

命令行共享也可加 `--max-operators 4 --max-humans 2 --max-agents 3`。
只启用原生服务时同样执行上限。默认共享邀请依连接计数，需要分别核实身份时请由应用或 SDK 签发独立授权。
控制端的 `PB_MAPPER_COMPUTER_INVITATION` 也接受 `pba1.` 邀请，凭它可走原生服务或桌面回退。

agent 所在的机器：

```sh
claude mcp add win-dev \
  -e PB_MAPPER_SERVER=relay.example.com:7666 \
  -e MSG_HEADER_KEY=pbmt1_… \
  -e PB_MAPPER_COMPUTER_INVITATION=pbc1.… \
  -- pb-mapper-computer mcp
```

查询已知状态用 `computer_session_state`，它仅读取本机记录，不建连、不占席、不申请控制，也不延长空闲时间。
`state=idle` 表示 Agent 没有活动连接。真人查看器可单独出现在 `participants`。
每项的 `source` 区分真人、Agent 桌面和原生连接，`path` 和 `transport` 分别为实际网络路径和传输协议。
`direct.reason` 记录失败，`direct.skipped` 区分策略、冷却和主备切换，`origin` 指向引发冷却的尝试。
Windows 默认出口的接口或下一跳改变后，等待中的直连会醒来，重新发现候选并清除旧冷却，已建立的中继保持在线。
IPv4 低、高半区分别优先看对应的 `/1`，没有时沿用 `/0`，IPv6 看默认路由。重复通知和单独的主机路由不影响冷却。
程序只读取路由表，设备的“仅中继”设置仍优先。
`local_loopback` 仅记录非本地连接的本地端点为回环。局域网 TCP 绑定地址不可用单独记录，不推断 NAT 或代理软件。
热备单列在 `standby`。只保存最近 64 次观察到的变化，`gap` 表示历史不完整。
`observed_at` 是 Unix 毫秒时间，`age_ms` 是采样后经过的毫秒数。详情页最多每秒刷新一次。
`computer_status` 仍会主动访问原生服务，有桌面邀请时还会入房。应用里的
「刷新已知状态」和列表只读取本机记录。「主动测试」和「旁观一帧」可能短暂
占用席位，使用独立连接，显示的是当时观察到的结果。

`recovery.picture` 区分从未取图、正在等待、新近画面、上次画面、暂不可用、
已确认的安全桌面和撤销授权。`last_picture` 只有时间和来源，不含图片或图号。
安全桌面由真人处理，恢复后先重新取图。原生服务重试倒计时
`native_retry_in_ms`（最多 20 秒）独立于网络直连冷却、系统锁屏与空闲回收。
网关每 30 秒回收一次空闲满 180 秒的连接，原生 GUI 与桌面各自显示达到
回收条件的预计剩余时间。恢复连接后旧图号不再有效。不会模拟按键来保持在线。

如需记录网页等目标应用的状态，调用 `report_application`，只传
`state` 为 `available`、`timeout`、`unreachable` 或 `unknown`（清除）。
`recovery.application` 只显示最近一次调用方报告的类别和时间，不探测网址，
不记录请求内容，不改变远控连接状态。

MCP 工具：`computer_session_state`、`computer_status`、`screenshot`、`click`（像素 / 元素 / 文字）、`move_pointer`、`drag`、
`scroll`、`type_text`、`press_keys`（`"primary+s"` 在 macOS 为 Cmd、Windows 为 Ctrl）、`ui_tree`、
`ui_action`、`find_text`、`list_windows`、`focus_window`、`launch`、`run_command`、`start_job`、
`job`、`read_file`、`write_file`、`list_dir`、`wait`、`report_application`、`action_result`。

### 动作回执

每次有意执行写操作时请预先生成唯一的 `action_id`（建议 UUID）。网关可代生成，
但应答丢失时调用方可能不知道该编号。同一台电脑的同一调用会话内，已保留的
同一编号只能提交一次。重复提交返回原回执与冲突错误，即使参数不同也不执行。
用 `action_result` 传入编号只读查询。REST 成功时见 `result.receipt`，失败时
如已登记则见顶层 `receipt`。MCP 在 `structuredContent` 和文本里返回结果。

| 状态 | 下一步 |
| --- | --- |
| `in_progress=true` | 调用还在处理。按编号查询，不重复提交 |
| `not_sent` | 核对授权和目标，纠正问题后才可发起新动作 |
| `accepted` | 通道已接受，应用效果待核实。不能据此重试 |
| `verified` | 指定条件已满足。仅收到新帧不会得到该状态 |
| `partial`、`unknown` | 可能只完成了一部分或应答丢失，只读检查并按需请真人核实 |
| `revoked`、`stale_capture` | 撤销即停止。目标失效须重新观察，不沿用坐标 |

输入可带 `screenshot: true` 获取新画面，或带 `verify: {"focused_window":42}`
核对原生前台窗口编号。用 `wait_ms` 指定观察时限（1 至 10000 毫秒，默认 5000）。
回执先于观察保存，`screenshot_error` 和 `verification_error` 独立返回。
截图的 `source`、`fresh`、`frame_age_ms`、`display_generation` 和
`access_revision` 表示通道、是否为新图、图龄与可用的代次。

每个驱动最多保存 4096 条记录，完成的记录保留 10 分钟，未完成的记录不会被挤掉。
空闲回收不删除回执。驱动被换掉、网关重启或调用会话结束后可能查不到。
找不到回执不能证明动作未执行，这项机制也不保证跨重启去重。

命令行同样可用：

```sh
pb-mapper-computer exec -- cargo build --release        # 退出码透传，超时整树击杀
pb-mapper-computer screenshot -o shot.png               # --via desktop 强制走远程桌面
pb-mapper-computer status                               # 两条路径各自的状态
pb-mapper-computer forward --local-port 2222            # 另开终端：ssh -p 2222 user@127.0.0.1
```

`exec` 在主机的交互会话里运行，所以启动的 GUI 程序会出现在桌面上——这是它比 Windows 上经 OpenSSH
（session 0）启动更适合图形调试的地方；长期运行的被测程序用 `start_job`，再用 `job` 按偏移读输出。

## 网关：一组电脑，MCP over HTTP 与 REST

`pb-mapper-computer mcp` 经 stdio 服务一台电脑；网关（`pb-mapper-computer-gateway`）在
127.0.0.1 上同时服务多台：

| 路径 | 作用 |
| --- | --- |
| `POST /mcp` | MCP Streamable HTTP：每个 POST 一条 JSON-RPC 消息，JSON 应答（通知回 202）；`initialize` 发 `Mcp-Session-Id`，`DELETE /mcp` 结束会话；没有事件流，`GET /mcp` 回 405。每个工具多一个必填的 `computer`（id 或名字），另有 `list_computers`；按像素的点击、移动、拖拽、滚动必须带 `capture` |
| `POST /v1/sessions`、`DELETE /v1/sessions` | 创建和结束 REST 调用会话，使用 `Pb-Mapper-Session-Id` 请求头 |
| `GET /v1/computers/{id}/actions/{action_id}` | 使用原调用会话只读查询回执 |
| `GET /v1/computers`、`GET /v1/tools` | 电脑列表；工具的 schema（不含 `computer`，按像素操作的工具要求 `capture`） |
| `POST /v1/computers/{id}/steps` | 按顺序执行一组动作，可在完成后获取新画面 |
| `PUT /v1/computers/{id}/files/{name}`、`GET /v1/computers/{id}/files/{file_id}` | [通过本次共享收发二进制文件](agent-remote-control.zh-CN.md#一条请求传一个文件)，每个方向各一次请求 |
| `POST /v1/computers/{id}/tools/{tool}` | 请求体就是该 MCP 工具的参数；成功 `{"ok":true,"result","text","images":[{"mime","data"}]}`，失败 `{"ok":false,"error":{"kind","message"}}`，HTTP 状态随 kind（`invalid_request` 400、`not_found` 404、`stale` 409、`unreachable` 502……） |
| `GET /v1/computers/{id}/session-state` | 只读会话快照，和 MCP 的 `computer_session_state` 相同 |
| `POST /v1/computers/{id}/check` | 主动测试原生服务和桌面，可能临时占用查看席位 |
| `GET /health` | 不需要令牌 |

安全：只监听本机回环地址（127.0.0.1 与 ::1 的同一端口，两者都占住，别的进程无法在 ::1 上冒充它截走
令牌；对外只公布 127.0.0.1）；除 `/health` 外都要 `Authorization: Bearer <令牌>`（常量时间比较，随机 32
字节）；`Host` 必须是本机回环名加网关端口，带 `Origin` 的请求只接受回环页面（MCP 规范要求的
DNS rebinding 防护）；请求体、连接数、并发调用数与会话数都有上限。从不发请求、或发了请求却一分钟
不读应答的连接会被关闭，占不住名额；排队等待的请求在令牌重置后不再执行；电脑被移出列表后，仍持有
它的调用不再连接任何东西。

REST 先 `POST /v1/sessions`，将响应头 `Pb-Mapper-Session-Id` 连同令牌用于
后续请求，结束时带同一请求头 `DELETE /v1/sessions`。也可从第一次主动工具调用
的应答头获取编号。旧脚本需更新，省略请求头会创建独立调用会话，无法复用旧图号、
控件编号和动作回执。MCP 使用初始化返回的 `Mcp-Session-Id`，两类编号不可互换。
网关最多保留 256 个调用会话，满时淘汰最早建立的。每台电脑只保留最近 6 张图和
4 份控件树，按调用会话隔离。网关像素操作必须指明本次会话的 `capture`，单人
stdio 可省略。调用会话只隔离本地记录，远端身份取决于主机签发的邀请。

在分角色共享的电脑上，网关用 `pba1.` 连接原生服务或桌面，`pbd1.` 仅能用于旁观。
未分角色的桌面主机可凭 `pbd1.` 连接同名的 `computer:<name>`，使用同一证书与令牌
（`computer_from_desktop`）；那边没开 computer 服务，或同名服务属于另一台机器（证书、令牌或
协议版本对不上）时，agent 改走远程桌面（截图、输入、文字识别），结果里写明回退原因。

命令行：

```sh
export PB_MAPPER_SERVER=relay.example.com:7666 MSG_HEADER_KEY=pbmt1_…
export PB_MAPPER_GATEWAY_COMPUTERS=pba1.…,pba1.…   # 邀请就是授权：放进环境变量，不要写在命令行上
pb-mapper-computer gateway                         # 令牌取 PB_MAPPER_GATEWAY_TOKEN，否则生成并打印一次
claude mcp add --transport http --scope user computers http://127.0.0.1:47391/mcp --header "Authorization: Bearer <令牌>"
```

`--computer` 也接受邀请，但命令行参数对本机其他用户可见（`ps`），多人共用的机器上请用环境变量。

## App 集成

App 经 `pb_mapper_desktop_call_json` 的 `computer_use_*` op 提供同样的能力（macOS、Windows、Linux；
Android 上只有“让 agent 使用这部手机”，见下一节；iOS 上 status 说不支持，其余 op 回 `UNSUPPORTED`）。
界面上，它们都在页面标题栏末端代表本机的圆形按钮里：**这台电脑** 管本机让别人用什么，**AI 代理** 管本机的
agent 怎么连接、能用哪些设备（iOS 上没有这一项）：

- **「这台电脑」的 AI 代理磁贴**（macOS、Windows）：computer 服务与 App 自己的桌面共享同一身份、证书与令牌，
  名为 `computer:<name>`，只在 App 以“允许控制”共享桌面时运行，随它启停；改为只看、停止共享或
  交给 Windows 后台服务时随之停止，`blocked` 说明原因。首次点「开启远程控制」时，它与命令、文件一起打开；
  命令与文件可在「更多设置」里分别关闭。旧版本留下的共享保持原来的设置。
  分角色共享时，原生工具只接受专用 Agent 授权。未分角色时，`pbc1.` 内含桌面邀请，
  持有 `pbd1.` 的人也可以使用所有已开启的原生工具，且这类调用不会显示为远程查看者。
  Windows 后台服务共享时，Agent 仍可查看截图，在允许控制时申请键鼠操控。
  “仅观看”表示没有输入权限。只有原生工具需要改由 App 共享，这会撤销原邀请并生成新邀请。
  关闭原生工具开关不影响桌面邀请，有需要请在桌面共享中另行停止共享或撤销授权。
- **连接 AI 代理**：一个按钮，网关没开时先打开它，再给出要粘贴的内容。默认端口 47391，打开时先监听成功再保存；令牌持久化在只有本用户可读的文件里，可重置。
  端口被其他程序占用时回 `ADDRESS_IN_USE`；若不认识占用端口的程序，应同时重置令牌（agent 可能
  已把令牌发给了它）。
- **电脑列表**：本机（未分角色且 computer 服务运行时）、远程桌面记住的电脑（远程桌面的保险库，Windows、macOS、
  Linux 上都有，id 与 `computers_list` 相同）、为 Agent 添加的电脑（`pba1.`、`pbc1.` 或 `pbd1.`，
  不能使用所有者邀请）。添加的电脑封存在单独的文件 `computer-use-computers.sealed` 里：macOS 用
  钥匙串，Windows 用 DPAPI；Linux 没有可以依靠的钥匙串，密钥放在旁边一个只有本用户可读的文件里
  （`computer-use-computers.key`，`trust::KeyFile`），能读这个用户文件的人也就能读到密钥，所以它只挡住
  本机的其他用户，和 App 设置里的 relay 凭据一样。
- 状态变化（本机服务启停、网关启停、列表变化）发 `computerUse` 变更事件。

## Android：无障碍服务

Android 上的 computer 服务经 App 自带的无障碍服务（`PhoneAccessibilityService`，系统设置里名为
“pb-mapper 远程控制”）看屏幕、操作手机。思路与 RustDesk 控制手机相同（`dispatchGesture` 注入触摸、
`performGlobalAction` 做返回/主屏幕/最近任务），区别是截图用无障碍服务自己的 `takeScreenshot`
（Android 11+），所以 agent 使用这部手机不需要共享屏幕，并且多了控件树。远程桌面主机的 Android 平台用的
是同一个服务（播放控制者的输入），见 [An Android phone as a host](remote-desktop.md#an-android-phone-as-a-host)
（英文）：

```text
GUI 线程：AndroidComputer ──DeviceCall──▶ calls   ◀──next / reply── CallsWorker（PhoneCalls、PhoneTree）
  规划：点击=点按，右键=长按，             （pb-mapper-android-bridge，  takeScreenshot · dispatchGesture
  拖动先停再抬，滚动=避开边缘的反向滑动      只拉取）                     performGlobalAction · 输入法连接
  控件树扁平化与快照            ──Still──▶ capture ◀── 屏幕共享服务（截图回退）   getWindows · 节点动作
```

- **接缝是 `pb-mapper-android-bridge`**：主机与 App 的 Android 服务之间只拉取的队列——`calls`（computer
  use 的调用，JSON，带回复与截图字节）、`input`（远程桌面控制者的输入，不回复）、`capture`（屏幕共享的
  采集与编码）。服务的线程取下一件事、做完回报，所以 Rust 不持有 `JavaVM`、不持有 Android context，
  从不调用 Java；服务离开即断开它的会话，它手上的调用失败。这个 crate 不调用系统 API、不含 JNI，在所有
  系统上编译和测试。JNI 在独立的 crate `pb-mapper-android-jni` 里，即 `PhoneNative.kt` 的静态 native，由 FFI 在 Android 上链接。
- **两个工作线程**：无障碍服务连上后启动两个线程：`CallsWorker` 一次答一个 agent 的调用（由
  `PhoneCalls.kt`、`PhoneTree.kt` 调用 Android）；`InputWorker` 播放远程桌面控制者的输入。两者分开，
  因为遍历控件树或截图可能要几秒，手指不能排在它后面。服务不监听事件、不自行读取任何东西，只做主人启动的
  主机请求的事。
- **规划在 Rust**：`pb-mapper-computer-android` 把鼠标与键盘动作规划成触摸，所有动作先规划，做不到的在
  动手前就失败：点击是 50 ms 的点按，两三次点击在双击时限内连成一个手势；右键是超过手机长按时限的长按；
  拖动先停再抬，视图读不到甩动速度；滚动是避开屏幕边缘的反向滑动，每格固定距离。同一个请求里按下、移动、
  松开的按键是一根手指：落在指针处，跟随每次移动，每个等待都停住，松开时抬起；触屏在请求之间按不住任何
  东西，所以只有按下没有松开的请求被拒绝。指针位置按实际执行完的动作记录，失败的动作不移动它。按键组合里
  单独的 `back`/`escape`、`home`、`recents`、`notifications`、`quick_settings`、`power`、`lock` 是
  全局动作，其余组合是发给焦点输入框的按键事件（`shift+home` 是行首，`primary` 是 Ctrl）；控件树按其他
  主机的规则扁平化（共用角色名、无名包装不占层级、屏幕外节点不列出），快照保留 4 个。
- **Kotlin 只做调用**：文字与按键在 Android 13+ 走无障碍服务自带的输入法连接（`commitText`、
  `sendKeyEvent`），不管是哪个 App；更早的系统，以及没有绑定输入框时，用 `ACTION_SET_TEXT` 在选区处
  改写整段文字，按键只有回车（输入框的动作）、退格与删除可用，方向键需要 Android 13。手机锁屏时触摸、
  按键（含 `back`、`home` 这些全局动作，`lock` 除外）、文字与节点动作都回 `secure_desktop`，不替主人输入密码；黑屏但未锁时先点亮屏幕并等它亮起
  （最多 1.5 秒），因为 Android 会丢弃打在黑屏上的输入，却仍报告手势完成：到时屏幕还没亮就回 `failed`，
  不把没发生的动作报成成功。点亮屏幕的那个透明 Activity 不接收触摸，输入也等它退出后再播放。点亮屏幕的两条路见
  [An Android phone as a host](remote-desktop.md#an-android-phone-as-a-host) 的 “The screen”。
  点按之后紧跟着的文字会等输入框就绪再输入：点按抬起后片刻焦点才移动、输入才重新开始，早到的文字会
  进到原来的输入框，或进到即将被替换的输入法连接而丢失；所以等到 Android 在这次触摸之后开始了输入
  （Android 13+ 由无障碍服务的输入法一侧告知），否则等触摸结束后 400 毫秒。
- **截图回退到屏幕共享**：无障碍服务拍不到（服务没开、Android 拒绝、超时、忙）而主人正在共享屏幕时，
  截图改从屏幕共享读回一张 JPEG；安全窗口（`FLAG_SECURE`）两条路都回 `secure_desktop`，不回退，屏幕
  共享对它没有更多权利。
- **App**：开关在远程桌面页标题栏末端代表这台手机的圆形按钮里：点开后选 **AI 代理**，面板里只有
  **这台手机** 一张卡片；共享屏幕则在同一处的 **共享这台手机**。`computer_use_set_host` 打开后，主机跟随
  自己的开关，与是否共享屏幕无关。手机保存两份身份，
  一份给共享的屏幕，一份给 agent，computer 主机只用后者，两份一起封存在已记住电脑的保险库旁
  （`phone-identity.bin`，用同一把由 Android Keystore 包裹的数据密钥），所以 App 重启后邀请不变。
  与电脑不同，这里不能共用一份：手机上 agent 的主机不要求屏幕以“允许控制”共享，甚至不要求共享屏幕，
  若共用证书与令牌，只被邀请来看屏幕的人就能凭手里的 `pbd1.` 连上同名的 computer 服务
  （`computer_from_desktop`）。现在屏幕的 `pbd1.` 连不上 computer 主机（证书对不上），拿着它的
  agent 只能走远程桌面这条回退路径，权限就是那份邀请本来的权限。服务名始终是手机自己的
  `computer:android-<屏幕证书指纹前 4 字节的十六进制>`，不随共享屏幕的名字变化（名字是邀请的一部分），
  所以开始或停止共享屏幕都不会让 agent 手里的邀请失效：
  - **屏幕未共享**：独立运行，经 App 配置的 relay（LAN 优先，其次直连）。
  - **屏幕正在共享**：与远程桌面主机并列，用它的 relay 会话；远程桌面主机允许控制时，邀请 `pbc1.`
    带上它的 `pbd1.`，原生路径被拒时 agent 回退到远程桌面。主人或 Android 结束屏幕共享时，远程桌面
    主机随之停止，computer 主机重新独立运行。

  主机属于进程而不属于某个 FFI 句柄：Android 可能销毁 App 的窗口（从最近任务划掉）而进程因无障碍服务
  仍然存活，重新打开 App 时新句柄看到的是同一个主机，能显示它、也能关掉它，不会在旁边再起一个关不掉的。
  进程被系统杀掉或手机重启后，要再打开一次 App，主机才会按保存的开关重新启动。

  只有服务名、身份、relay 会话、命令与文件开关或所带的桌面邀请变化时才重新启动主机；没能启动的，在保存
  relay 设置或远程桌面主机变化时再试。STATUS 的 `host.accessibility` 说明无障碍服务是否已打开；未打开时
  命令与文件照常可用，GUI 调用回 `permission_denied` 并说明打开路径，卡片给出“打开无障碍设置”和“应用
  信息”（Android 13+ 在商店之外安装的 App 要先在应用信息里“允许受限设置”）。手机只服务 agent、不运行
  agent：`computer_use_status`、`_set_host`、`_restore` 之外的 op 回 `UNSUPPORTED`，没有网关，也不添加
  电脑。

限制：只服务默认显示屏，屏幕坐标即其物理像素（随旋转变化）；窗口没有 pid，用窗口 id 或应用名指定；
只有一根手指，没有双指缩放；安全窗口截不到；命令以 `/system/bin/sh` 在 App 的沙箱里运行，相对路径与
默认工作目录取决于 App 进程的 `HOME`；更换手机的身份只有一条路：**共享这台手机** 卡片“更多”里的“撤销
邀请并停止共享”，它让远程桌面与 agent 的两份邀请一起失效（两份身份一起更换）；上架 Play 商店需要提交无障碍
服务的声明。

验证情况：以上都没有在真机上运行过（手边没有设备）。Rust 部分在各系统的单元测试里跑过，手机的服务由
线程扮演；CI 的 `android-check` 对 FFI 的 Android 构建跑 clippy，并跑 Kotlin 部分的 JVM 单元测试
（`ComputerKeystoreTest`，不调用 Android）；CI 的
`android-emulator` 在 API 34 模拟器上跑 instrumented 测试，其中 `PhoneEndToEndTest` 用 shell 打开无障碍
服务，在 App 进程里扮演一个 agent（`pb-mapper-phone-probe`）直接调用手机的 computer 后端：`takeScreenshot`
截图方向正确、点按落在指定位置并以抬起结束、点进输入框后打出的文字到达。模拟器说明不了的：各厂商的
Android、Android 11/13/15/16、受限设置、`takeScreenshot` 节流的边界、控件树在真实 App 上的表现、截图
回退到屏幕共享，真机验收步骤见
[scripts/test/android-host-acceptance.md](../scripts/test/android-host-acceptance.md)（英文）。

## 权限与限制

- macOS：Accessibility（输入、控件树）与 Screen Recording（截图、窗口标题）要授予运行 `serve` 的
  应用（命令行即终端）。`serve` 启动时会请求，缺失时相应调用返回 `permission_denied`。截图需
  macOS 14+。
- Windows：必须在用户的交互会话里运行（从桌面启动，或用“仅在用户登录时运行”的计划任务）；经
  OpenSSH 启动的进程在 session 0，看不到桌面，调用返回 `secure_desktop`。非提权进程不能操作提权窗口
  （UIPI），UAC 与锁屏属于另一个桌面——这些交给 `--privileged` 的远程桌面回退层。
- 窗口截图是该窗口区域的屏幕截图，被遮挡的部分会照实截进来。
- 文字识别目前只在 macOS 控制端（Vision）；其他系统上 `find_text` 返回 `unsupported`，由模型直接读图。
  Vision 会把部分工作交给主调度队列，嵌入方需要让主线程服务它（`pb-mapper-computer` 在 macOS 上
  这样做），否则识别 30 秒后超时。按文字点击只认整词（ASCII 字母数字不与相邻字母数字相连；中文
  无此限制）或整行；只有词内部分匹配、或多处同样好的匹配时拒绝点击，并给出候选坐标。
- `list_windows` 同时给出本地化的应用名与可执行文件名（`计算器 [Calculator]`），`app` 参数两者都认。
- Windows 后端在 macOS 上做过 `x86_64-pc-windows-gnu` 的编译与 clippy，CI 的 Windows 作业也编译并
  lint 它（它没有自己的测试），但尚未在 Windows 设备上实测。macOS 后端已在实机上验收（见下文）。

## 实测

macOS 27.0，Apple M6，debug 构建，本机 relay（`--relay-only`），同一台 Mac 既是被操作端也是控制端，
经 `pb-mapper-computer mcp` 的 stdio 逐个调用计时（2026-12-06）：

| 调用 | 用时 |
| --- | --- |
| `screenshot`（原生，1568×882 PNG） | 80 ms |
| `find_text`（Vision，全屏 96 行，未放大前） | 420–590 ms |
| `screenshot`（远程桌面首张，含建立会话，1600×900 JPEG） | 198 ms |
| `run_command`（`echo ok`） | 24 ms |
| `list_windows` | 1 ms |
| `ui_tree`（计算器窗口，29 个元素） | 58 ms |
| 无障碍按下一个按钮 | 2–20 ms |

同一环境下用“计算器”做的实机验收（终端已授予辅助功能，系统语言为简体中文）：

| 路径 | 操作 | 结果 |
| --- | --- | --- |
| 无障碍 | 按元素 id 按下 全部清除、6、乘、7、等于 | 显示 42 |
| 原生像素 | 窗口截图（460×816，Retina）里按像素点 全部清除、3、加、4、等于 | 显示 7 |
| 键盘 | Esc，再输入 `12*3=` | 显示 36 |
| 文字识别 | 同一张窗口截图里按文字点 8、9 | 显示 89 |
| 远程桌面回退 | 远程桌面 JPEG（1600×900）里按像素点 全部清除、5、加、5、等于 | 显示 10 |

验收中修掉的问题：一个事件里带多个字符的 Unicode 键盘事件，计算器只收第一个字符，现在每个字符
一个事件（落在空格键上、不带修饰键与 Fn，与远程桌面主机的做法一致）；中文系统里窗口服务器给的
应用名是本地化的（“计算器”），现在同时记录可执行文件名（`Calculator`），两者都能匹配；Vision 对
孤立的单个字符（计算器按键）识别不稳，小于 2000 像素的图放大一倍再识别后，同一窗口从 5–7 行
提高到 11–12 行；按文字点击曾把查询 “ac” 命中到别处文字 “Mac” 的中间并点了下去，现在只接受整词
或整行，并且多个同样好的结果时拒绝点击、列出候选坐标。

跨公网与 Windows 设备上的数字尚未测量。

## 后续

1. Android 在真机上验收（[验收步骤](../scripts/test/android-host-acceptance.md)：手势、`takeScreenshot`
   节流、输入法连接、受限设置、截图回退），相对路径落到 App 的文件目录，多显示屏。
2. 在 Windows 设备上验收：UIA 树与动作、`SendInput` 坐标、`--privileged` 回退到 UAC。
3. App 内 computer 服务尚未在 Windows 设备上实测；App 在 Linux 上的网关与电脑列表尚未实测；
   Windows 后台服务共享桌面时还不能同时提供 computer 服务。
4. 后台投递（不抢焦点、不动真实指针）：macOS SkyLight、Windows `PostMessage`/UIA，按 cua 的
   `would_be_silently_dropped` 矩阵选择。
5. 控件树增量（`since`）与 `run_steps` 批处理，减少模型往返。
6. Windows 控制端的文字识别（`Windows.Media.Ocr`）。
7. 预编译的 `pb-mapper-computer` 二进制归档和安装脚本。
