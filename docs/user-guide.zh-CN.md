# pb-mapper 使用手册

[English](user-guide.md) | [中文](user-guide.zh-CN.md)

## 概览

pb-mapper 通过“服务 key”将本地 TCP/UDP 服务暴露到公网中继。统一的 `pb-mapper` 二进制提供 `server`、`register`、`connect`、`status`、`admin` 五类命令，并保留可选的 Flutter GUI。

## 运转机制

中继默认仍为 TCP。服务端添加 `--quic-listen 0.0.0.0:7667`，注册端或连接端添加 `--relay-transport quic` 可显式启用 QUIC。保留 TCP 7666 用于认证发现，并开放 UDP 7667；NAT 端口映射可用 `--quic-advertise-port` 指定。此选项独立于直连策略和业务 TCP/UDP 类型，`--relay-only` 不禁用显式配置的 QUIC 中继。详见 [QUIC 中继、SDK 和可观测接口](relay-quic.zh-CN.md)。

```mermaid
flowchart LR
    A["本地 TCP 或 UDP 服务"] --> B["pb-mapper register"]
    B --> C["V2 控制连接池"]
    C --> D["pb-mapper server"]
    E["pb-mapper connect"] --> F["本地监听端口"]
    G["远程用户应用"] --> F
    F --> E
    E --> D
    D --> C
    C --> B
    B --> A
```

`server` 角色是公网会合点。`register` 进程为一个服务 key 注册本地服务，并向中继保持一组长期存在的控制连接。`connect` 进程在对外暴露本地监听端口前，会先确认目标服务 key 下面存在 healthy 的控制连接。

当用户连接 connect 侧的本地监听端口时，该进程会向中继订阅目标服务 key。中继选择一个健康的已注册控制连接，让对应的 register 进程打开数据流，等待 ack 后再把 client 数据流和本地服务之间的字节双向转发起来。

```mermaid
sequenceDiagram
    participant S as pb-mapper register
    participant R as pb-mapper server
    participant C as pb-mapper connect
    participant U as user app

    S->>R: Register V2 with service key
    R-->>S: conn id and generation
    loop Control lease
        S->>R: PingV2
        R-->>S: PongV2
    end
    C->>R: Status Service key
    R-->>C: healthy control connections
    U->>C: connect local listener
    C->>R: Subscribe service key
    R->>S: Stream request
    S->>R: Stream ack
    S->>R: Data stream
    R-->>C: subscribe ready
    C-->>U: forward service bytes
```

控制连接同时使用租约和接收超时。register 超过容忍窗口后会独立探测精确的 `conn_id` 和 `generation`；注册丢失会触发重连。超过容忍窗口加宽限期仍没有入站控制消息，也会触发重连，即使 status 中还存在这条连接。relay 对单次慢 ACK 先标记 suspect，并等待宽限期内的认证消息确认，不立即注销整个服务。connect 的本地监听持续保留，健康探测在后台进行，控制连接重建也不关闭仍健康的数据流。具体期限、资源上限和故障测试见[弱网恢复设计](weak-network-recovery.md)。

### 直连（默认）

每条新连接都先尝试 P2P 路径：消费端向 relay 申请会话授权，两端通过 relay 的 STUN 服务获知各自的公网 UDP 地址，打通各自的 NAT，再建立双向认证的 QUIC 连接；提供端只在收到 StartDirect 后拨号本地服务。在提交点之前失败会改走中继；提交后失败不会重放或再次拨号后端。回退之后，这条隧道接下来的连接会直接走中继一段时间（10 秒起，翻倍到 5 分钟；直连成功或网络切换时清零）。

双层 NAT 不一定阻止直连，关键是各层的映射和过滤规则。客户端会保留 IPv4/IPv6 候选，并验证认证探测的实际来源地址，因此可以利用部分与 STUN 结果不同的对端映射。公网 IPv6 可达时也能绕开 IPv4 NAT；这仍要求防火墙允许 UDP。双方都无法接收第一包或 UDP 被封锁时继续使用中继，不保证任意 NAT 都能打洞。

打洞失败时，隧道会用 PCP、NAT-PMP 或 UPnP 请求本网络的路由器映射直连所用的 UDP 端口，并在之后的会话里把映射地址放在候选首位，让对端的首包也能穿过拦截陌生来源的 NAT。这是默认行为（`auto`）：打洞能通的网络里，路由器永远不会被请求。`always` 从第一个直连会话起就请求，`off` 从不请求。库负责续租，本机网络变化时重新寻找路由器，隧道停止时释放租约。映射从不阻塞会话：打洞失败的那条连接走中继，之后的连接才用上映射。仅中继的隧道不会请求。只映射家用路由器无法穿过上游运营商 NAT，那需要上游允许打洞、自行映射端口，或提供 PCP 代理等机制。

- CLI：`register` 或 `connect` 加 `--port-mapping off|auto|always`；不带值即 `always`。
- Rust SDK：在 `RegisterOptions` 或 `ConnectOptions` 中设置 `port_mapping: PortMapping::{Auto, Always, Off}`。`port-mapping` Cargo feature 默认开启；关闭后 `Auto` 不会请求，`Always` 会被拒绝。
- Node：在 `register` 或 `connect` 请求中设置 `portMapping: "auto" | "always" | "off"`。
- 应用：隧道「更多选项」里「允许直连」（或「优先直连」）下方的「端口映射」：关闭、自动或始终。选择随隧道保存，关闭直连时也会保留。iOS 应用不做端口映射：在那里「自动」从不请求路由器，「始终」会被拒绝，因为查找网关的库无法为 iOS 构建。

两台电脑在同一 Wi-Fi 或局域网时，直连会先尝试这个网络：先探测对端在其中的地址，并在 20、50 ms 后补发；一旦确知局域网存在（对端提交的地址足以证明，或某个局域网地址已回应认证探测），其他路径最多等它 150 ms。两个家庭只是网段编号相同，彼此的探测永远不会有回应，因此不会等待。默认开启，每一端各自决定；由发起连接、负责拨号的一端选路。关闭后，按对端提交的顺序探测，哪条路径先回应就立即拨哪条。各端提交的地址、路径的上报方式都不变。

- CLI：`register` 或 `connect` 加 `--no-lan-first`。
- Rust SDK：在 `RegisterOptions` 或 `ConnectOptions` 中设置 `lan_first: false`。
- Node：在 `register` 或 `connect` 请求中设置 `lanFirst: false`。
- 应用：「设置 → 直连 → 优先尝试局域网」，对之后启动的隧道和远程桌面生效；运行中的隧道会提示重启。

同一局域网内的路径默认与所有直连一样走 QUIC。发起连接的一端也可以改选 TCP：TLS 1.3 over TCP，证书与会话绑定和 QUIC 相同。此时顺序为：局域网 TCP → 局域网 QUIC → 互联网 QUIC → 中继。开启「优先尝试局域网」时 QUIC 会等 TCP 300 ms；关闭时两者同时竞速。提供端默认提供 TCP，但只在局域网内的消费端第一次请求时才打开 TCP 监听（端口号尽量与直连 UDP 端口相同），并且只提交局域网地址：跨互联网的路径（无论是否打洞）始终是 QUIC。早于此选项的提供端或中继会让会话继续走 QUIC。

TCP 需要提供端的防火墙允许入站 TCP；QUIC 不需要，因为提供端自己的探测包会为消费端打开防火墙。本项目不会添加任何防火墙规则：在 Windows 上，第一次打开 TCP 监听会在提供端桌面弹出防火墙提示，后台服务则不会有提示。在允许 TCP 之前，请求了 TCP 的会话会在 300 ms 内改走局域网 QUIC，之后的会话会暂停请求 TCP 一段时间（10 秒起，翻倍到 5 分钟），且不会触发中继的回退暂停。对同一局域网内的消费端，无论双方用的是哪个中继，TCP 监听都开在所有网卡上；只有在同一台电脑上、且中继在回环地址时，消费端才会得到只绑定回环地址的监听，这种情况不会弹出防火墙提示。

- CLI：`connect --lan-transport tcp`（默认 `quic`）；`register --no-lan-tcp` 拒绝 TCP。
- Rust SDK：在 `ConnectOptions` 中设置 `lan_transport: LanTransport::Tcp`；在 `RegisterOptions` 中设置 `lan_tcp: false`。
- Node：在 `connect` 请求中设置 `lanTransport: "tcp"`；在 `register` 请求中设置 `lanTcp: false`。
- 应用：「设置 → 直连 → 局域网传输」选择 QUIC 或 TCP，对本机之后发起的连接和远程桌面生效；本机作为提供端或被控端时按对方的选择提供。走 TCP 的路径显示为「局域网 · TCP」。

观察隧道：Rust 句柄有 `subscribe_events()`，Node 句柄有 `subscribeEvents()`，先给出隧道保留的结果事件，再实时给出每个事件，包括中继阶段、直连阶段和端口映射的每次变化。每个读者有独立的有界队列，读得太慢时会被告知漏掉了多少条。应用里，运行中的隧道可从菜单或总览面板打开「诊断」，实时查看同样的内容，并可复制为 JSON 报告。PCP 和 NAT-PMP 的释放只报告「已发送」，因为这些路由器不会确认；UPnP 在路由器响应后才报告已释放。

直连不需要任何配置：relay 在与 TCP 相同的端口号上监听 UDP，所有角色默认都允许直连。在 `server`、`register` 或 `connect` 上加 `--relay-only` 即可关闭对应一侧的直连。已建立的直连会话归两端所有：relay 重启或凭据吊销只阻止新的建连，不会切断它；停止本地隧道才会关闭它。

## 环境准备

- 可选：Flutter SDK（用于 `ui/` 图形界面）
- 可选：Docker/Compose（容器部署见 `DOCKER_README.md`）

## 安装（推荐）

从 GitHub Releases 下载预编译二进制并解压：

- Releases：https://github.com/acking-you/pb-mapper/releases

每个平台只有一份产物：类 Unix 系统为 `pb-mapper-<target>.tar.gz`，Windows 为 `pb-mapper-<target>.zip`。解压后将 `pb-mapper` 添加到 PATH，或从解压目录直接运行。

### 通过 Cargo 安装

如果机器上已有 Rust 工具链，可以直接从 crates.io 安装同一个统一可执行文件：

```bash
cargo install pb-mapper-cli --locked
```

crate 名称是 `pb-mapper-cli`，安装后的可执行文件名为 `pb-mapper`。它已包含
relay server 以及全部 client/admin 角色，因此 relay 和客户端机器都只需执行
这一条安装命令。

## 从源码编译（可选）

### Rust 二进制

需要 Rust 工具链（版本以 `rust-toolchain.toml` 为准）。

编译 Rust CLI：

```bash
cargo build --release
```

通过 Makefile 编译 CLI：

```bash
make build-pb-mapper
```

交叉编译 musl CLI：

```bash
make build-pb-mapper-x86_64_musl
```

二进制产物位于 `target/release/pb-mapper`。

### Flutter UI（可选）

```bash
cd ui
flutter run
```

## 运行（CLI）

如已加入 PATH 可直接运行，否则前面加 `./`。

### 1）启动中心服务器

```bash
pb-mapper server --port 7666
```

relay 监听 `7666/tcp`，并为直连监听 `7666/udp`。请在防火墙和云安全组同时放行两者；不放行 UDP 时，所有连接仍可经中继工作。

画面经互联网直连传来的远程桌面查看端，会经 relay 保留一个暂停的备用会话（见[应用里的远程桌面](#应用里的远程桌面)）：每个这样的查看端多占一条 relay 流，与其他流一样计数；它承载被共享电脑每秒一次的统计、计时探测和心跳，在探测每 250 ms 一次的回环测试中双向共 6.8 kbit/s；直连失效后则承载整个画面。

可选参数：

- `--relay-only`（别名 `--disable-direct`）：只提供中继，不开 UDP 端口
- `--direct-listen <ADDR>`：把直连协调绑定到其他地址（默认是 relay 地址的 UDP）
- `--direct-advertise <IP:PORT>`：UDP 端口与 TCP 端口映射不一致时，告诉客户端应使用的公网地址（默认使用客户端拨通 relay 的地址）
- `--ipv6`：开启 IPv6 监听
- `--keep-alive`：开启 TCP keep-alive
- `--tcp-congestion <NAME>`：在 Linux 上指定 relay 发送所用的 TCP 拥塞控制算法，例如 `bbr`（默认沿用内核的设置；见[调优 Linux relay](#调优-linux-relay)）
- `--auth-state-dir`：认证状态目录（Linux 系统服务默认 `/var/lib/pb-mapper/auth`；无特权 Linux、macOS 与 Windows 使用当前用户可写的应用目录）
- `--max-temporary-keys`：临时 key 固定槽位容量，默认 `65536`
- `--max-temporary-key-ttl`：临时 key 最大 TTL，默认 `30d`
- `--legacy-protocol allow|deny`：旧协议初始接入策略
- `--use-machine-msg-header-key`：明确启用旧版机器派生 key 兼容模式

### 调优 Linux relay

有两项内核设置决定 relay 在停顿之后、以及在丢包链路上发得多快。两者都只影响 relay 发出的数据，例如远程桌面发往查看端的画面；被共享的电脑发往 relay 的数据走那台电脑自己的网络栈。直连不受影响。

**空闲后慢启动。** Linux 会在 TCP 连接空闲一段时间后重置它的拥塞窗口（`net.ipv4.tcp_slow_start_after_idle = 1`，默认值），所以画面静止之后的第一帧又要从慢启动开始。该设置开启时，relay 启动时会记录 `relay_tcp_idle_restart`。关闭方法：

```bash
echo 'net.ipv4.tcp_slow_start_after_idle = 0' | sudo tee /etc/sysctl.d/90-pb-mapper.conf
sudo sysctl -w net.ipv4.tcp_slow_start_after_idle=0
```

这会作用于本机的所有 TCP 连接。安装脚本会询问是否写入这个文件（`PB_MAPPER_TCP_TUNING=yes` 或 `no` 可预先作答），Docker Compose 文件则只对容器本身设置它（需要 Linux 4.15 或更高版本）。

**拥塞控制。** `--tcp-congestion bbr` 或 `PB_MAPPER_TCP_CONGESTION=bbr` 让 relay 接受的每条 TCP 连接都用 BBR 发送：跨境或移动网络这类长链路上的随机丢包不会像拖慢 Linux 默认的 Cubic 那样拖慢它。它默认关闭，因为在拥塞链路上 BBR 与 Cubic 流分享带宽不够均衡。

以 root 运行的 relay（安装脚本装的服务和 `services/pb-mapper-server.service` 即是）可以选用内核自带的任何算法，内核会自行加载对应模块。这些服务会读取 `/etc/pb-mapper/server.env`：

```bash
sudo mkdir -p /etc/pb-mapper
echo 'PB_MAPPER_TCP_CONGESTION=bbr' | sudo tee -a /etc/pb-mapper/server.env
sudo systemctl restart pb-mapper-server
```

其他 relay 需要先加载 `tcp_bbr` 模块（`sudo modprobe tcp_bbr`，并在 `/etc/modules-load.d/` 下的文件里写上 `tcp_bbr`，重启后仍会加载），并且要么把 `bbr` 加进 `net.ipv4.tcp_allowed_congestion_control`，要么给 relay `CAP_NET_ADMIN`（Docker 中为 `cap_add: [NET_ADMIN]`）。内核拒绝时，relay 会以 error 级别记录 `relay_tcp_congestion_unavailable` 及修复方法，并沿用默认算法；`RUST_LOG=info` 时，设置生效后还会记录 `relay_tcp_congestion`。`PB_MAPPER_TCP_CONGESTION` 不是合法的算法名时，relay 记录 `relay_tcp_congestion_invalid` 并忽略它。在其他系统上，这个选项只会记录它无法生效。

### 管理员密钥与临时凭据

中继首次启动时会在认证状态目录生成随机管理员密钥（`admin.key`）。Linux 系统服务
默认写到 `/var/lib/pb-mapper/auth/admin.key`；无特权 Linux、macOS 与 Windows
桌面构建则使用当前用户可写的应用目录。系统不再提供内置默认 key。管理员密钥留在
中继机器上，用它为业务签发临时凭据：

```bash
export MSG_HEADER_KEY="$(sudo cat /var/lib/pb-mapper/auth/admin.key)"
pb-mapper admin --server "your-server:7666" \
  key issue --ttl 24h --label my-service
```

把输出的 `pbmt1_...` 凭据导入 register 与 connect 两端。临时 key 只能看到并操作
自己的命名空间：

```bash
export MSG_HEADER_KEY='pbmt1_...'
pb-mapper register tcp --server "your-server:7666" --key "my-service" --addr "127.0.0.1:8080"
```

续期不会改变凭据文本；吊销或到期会立即关闭对应的控制连接与数据连接。完整生命周期、
命名空间、V2 帧格式和迁移步骤见
[`authentication-v2.zh-CN.md`](authentication-v2.zh-CN.md)。

已有部署仍可显式启用机器派生 key，但不建议新安装继续使用：

```bash
pb-mapper server --port 7666 --use-machine-msg-header-key
```

升级时，如果新管理员密钥和 `MSG_HEADER_KEY` 都不存在，中继会自动导入
`/var/lib/pb-mapper-server/msg_header_key`，旧客户端无需立刻换 key。

### 2）注册本地服务

注册 TCP 服务：

```bash
pb-mapper register tcp \
  --server "your-server:7666" \
  --key "my-service" \
  --addr "127.0.0.1:8080"
```

注册 UDP 服务：

```bash
pb-mapper register udp \
  --server "your-server:7666" \
  --key "my-udp" \
  --addr "127.0.0.1:8211"
```

如需为中继流量启用 AES-256-GCM 加密，请在 register 命令中加入 `--codec`。直连会话始终由 QUIC 加密。

加上 `--relay-only` 可以让这项服务的所有会话都只走中继。

### 3）远程客户端连接

```bash
pb-mapper connect tcp \
  --server "your-server:7666" \
  --key "my-service" \
  --addr "127.0.0.1:9090"
```

完成后，远程机器可通过 `127.0.0.1:9090` 访问目标服务。

连接默认先尝试直连（`--path auto`）。使用 `--relay-only`（或 `--path relay-only`）可让这条隧道始终走中继。

### 状态命令

```bash
pb-mapper status remote-id --server "your-server:7666"
pb-mapper status keys --server "your-server:7666"
pb-mapper status sessions --server "your-server:7666"
```

`status sessions` 列出本命名空间内的会话及各自走的路径（`direct` 或 `relay`）。这些是端点上报的观测，带有时间与 `stale` 标记，不代表存活证明。

管理员可明确查看或连接某个临时命名空间：

```bash
pb-mapper status keys --server "your-server:7666" --namespace 4294967296
pb-mapper connect tcp --server "your-server:7666" --namespace 4294967296 \
  --key "my-service" --addr "127.0.0.1:9090"
```

管理员要在临时命名空间注册服务，还必须增加 `--force`。

### 管理命令

```bash
pb-mapper admin --server "your-server:7666" status
pb-mapper admin --server "your-server:7666" key list
pb-mapper admin --server "your-server:7666" key reveal 4294967296
pb-mapper admin --server "your-server:7666" service list --all
pb-mapper admin --server "your-server:7666" connection list --all
pb-mapper admin --server "your-server:7666" connection retire my-service --all
```

自动化场景可使用 `--output json` 输出单个 JSON 文档，或用 `--output ndjson` 流式输出。
默认每页 100 条，最大 1000 条。

`connection retire` 会断开服务器仍为某个服务保留的控制连接。若某个服务明明已经没有
实例在跑，注册却一直返回 `service_connection_limit_exceeded`，说明连接配额被本该消失的
连接占满，此时使用该命令。`--all` 断开该服务的全部连接，健康连接也会被一并中断；
`--conn-id` 只断开 `connection list` 中列出的某一条。服务器本身会定期回收过期租约，
所以这条命令属于手动兜底，而非常规操作。

一条注册结束后，服务器会把它的连接 ID 保留 10 秒，期间不交给别的连接，所以服务替换
上来的新连接不会拿到它所替换那条连接的 ID，`--conn-id` 指向一条已经不在的连接时什么
也不会断开。过了这 10 秒，同一个 ID 可能已指向一条更新的连接：按 ID 断开之前，先用
`connection list --output json` 确认它的 `generation` 仍是你看到的那个。

## 运行（GUI）

Flutter UI 无需命令行即可共享与连接服务。启动方式：

```bash
cd ui
flutter run
```

首次启动时会询问中继地址和本机的连接凭据。也可以从另一台电脑复制配置串，再选择 **从剪贴板导入配置**，自动填入地址和凭据，并保留中继传输方式和保活选项；点击继续后才会保存。随后应用会引导你共享一个服务或连接一个服务。之后共有六个页面：

- **总览**：隧道星图。本机与中继是两颗恒星；每条隧道、中继上的每个服务都是一颗行星，运行中显示为绿色。运行中的隧道是一道光弧：流量经中继时，光弧落进中继这颗恒星；直连时，光弧通体发亮，越过中继直达那项服务的行星。点击行星即可启动、停止、编辑或连接；详情面板会画出流量的路线，并在直连没成功时说明为什么走了中继。
- **隧道**：本机共享的服务和本机连接的服务。每条运行中的隧道都标明流量怎么走：**直连**、**中继**、两者兼有时各自的数量、建立直连时的 **正在直连…**，或 **仅中继**。**新建隧道** 只有一张表单，用“共享 / 连接”切换：服务 Key、本地地址、TCP 或 UDP。
- **远程桌面**：已记住的电脑，可查看或操控，粘贴或扫描对方的邀请即可添加。标题栏末端的圆形按钮代表这台设备：点开它可以共享本机（Windows 电脑，或 macOS 12.3 及以上的 Mac）或这台手机（Android 11 及以上），在 **AI 代理** 里让 Claude Code、Cursor 等 AI 代理使用本机和其他电脑，或添加电脑；详见[应用里的远程桌面](#应用里的远程桌面)和[远程桌面](remote-desktop.md)（英文）。
- **中继**：中继是否在线、上面的服务与连接；持有管理员密钥时还有凭据与安全管理。
- **日志**：Rust 侧日志，可按级别和关键词筛选。
- **设置**：中继地址与连接凭据、可在另一台电脑粘贴的配置串、主题与语言。

应用的直连行为与 CLI 相同：每个连接先尝试直连，不通再经中继；每个共享都允许连接直接到达。在隧道表单的 **更多选项** 里可以为单条隧道关闭直连，效果等同 `--relay-only`。

关闭窗口后应用会留在托盘中。可以从托盘菜单退出；在 macOS 上，也可以在 Dock 或应用菜单中选择「退出」，或按 **⌘Q**。

### 熄屏后保持服务可连接

在运行 pb-mapper 的电脑上打开 **设置 → 电源 → 防止电脑自动睡眠**。开关立即生效并自动保存。即使窗口已收进托盘、无人连接，隧道、中继和远程桌面仍可等待新连接，屏幕可以正常熄灭。保持电脑唤醒会增加耗电，因此默认关闭。

独立运行命令行服务时可加 `--keep-awake`，例如 `pb-mapper server --keep-awake`。进程退出时会释放电源请求。Windows 用户可在远程桌面页的 **这台电脑** 里更新已安装的桌面服务。启用后台共享后，服务会自行持有电源请求，即使退出应用也能生效。

Mac 合盖或手动睡眠仍按系统设置执行。Mac 已锁屏时（只要当前账户仍持有控制台会话），若已授予“辅助功能”权限，获授权控制的观看端可直接远程唤醒屏幕并输入登录密码解锁恢复采集；否则需机主在本地解锁。Windows 使用电池时，现代待机策略可能限制保活时间。Linux 需要可执行的 `systemd-inhibit`、系统总线、logind 和阻止休眠的权限。Linux 的电源请求在释放前也可能影响手动挂起。

### 应用里的远程桌面

**页面与这台设备。** 远程桌面页列出已记住的电脑。这台设备自己能做的事，从页面标题栏末端的圆形按钮打开，按钮上是电脑或手机的图标：设备正在共享时它带一圈绿环，允许本机的 AI 代理连接时带一个小圆点。点它，周围会展开至多三项，每项都写着现在的状态：**这台电脑**（手机上是 **这台手机**）、**AI 代理** 和 **添加电脑**。点其中一项打开它的卡片；点外面、按 Esc 或返回键即可关闭。

**共享本机。** 从这个按钮打开 **这台电脑**，点 **开启远程控制**。邀请能打开的能力会一起开启：**控制**、**AI 代理**（原生工具、命令和文件）、**文件**（和消息）、**剪贴板** 和 **SSH**。每一项是一块磁贴：亮着表示可用，带小圆点表示还差一步，磁贴下方的一行提示可以直接去完成。点磁贴即可关闭；文件和 SSH 点开后在里面关闭。在旧版本里设置过的共享不会自动打开新能力，点 **全部开启** 即可。用 **复制邀请** 或 **二维码** 交给对方：拿到它的人可以使用已开启的全部能力，请私下传递。显示器、AI 代理的命令与文件、名称和撤销邀请都在 **更多设置** 里。在 Windows 上还可以 **改用后台服务**：在 Windows 同意后一次性安装桌面服务，能操作 UAC 提示和本机锁屏，但只支持画面和控制。无论哪种方式，有人查看时显示器和电脑都保持唤醒，显示器已经关闭的，观看者连接或继续观看时会重新点亮；选择 **睡眠**，或合上设为睡眠的笔记本盖子，电脑仍会睡眠。卡片提示桌面服务需要 **更新** 时请更新：本版本需要辅助协议 17。在 Mac 上（macOS 12.3 及以上），卡片会列出 macOS 尚未授予的权限：点 **去允许** 会直接打开对应的“屏幕录制”或“辅助功能”面板，并在窗口下方浮出带 pb-mapper 图标的授权卡片——把图标拖进列表并打开开关即可立即生效（若系统提示退出并重开，点“稍后”即可，无需重启 pb-mapper）。辅助功能同时用于远程键鼠控制与锁屏时远程唤醒输密解锁。Mac 在应用运行时共享，有人查看时显示器保持常亮。Mac 的显示器已经睡眠的，观看者连接或继续观看时会重新点亮；有人查看时被关闭的，熄灭满一秒后也会重新点亮；若 Mac 已锁屏，获授权控制的观看端可在锁屏卡片上直接输入登录密码远程点亮并解锁屏幕；MacBook 合着盖子时，只点亮外接显示器。从 macOS 的屏幕共享指示器停止采集会结束当前观看会话。再次观看需要手动连接。

**共享手机**（已在 CI 的 Android 14 模拟器上运行，尚未在真机上试过）。在 Android 手机上（Android 11 及以上），点远程页上的圆形按钮，再点 **这台手机**，选择 **共享这台手机**，在 Android 询问时同意。控制、文件和剪贴板会一起打开，每一项都可以单独关闭。每次开始共享 Android 都会询问，并显示屏幕正在共享，通知里的 **停止共享** 可以停止它；重启后不会自动共享，但邀请保持不变。远程控制需要 pb-mapper 的无障碍服务（**设置 → 无障碍 → pb-mapper 远程控制**），卡片会打开那里；Android 13 及以上，在应用商店之外安装的 App 要先在应用信息里 **允许受限设置**，卡片也会打开应用信息。服务打开之前，观看者只能看。共享期间屏幕一直保持常亮，长时间共享请接上电源：较新的 Android（Pixel 上是 15 QPR1 起，多数手机是 16 起）里，手机一锁屏共享就会结束，这时会留下一条 **屏幕共享已结束** 的通知，回到应用里重新共享即可。App 标记为安全的窗口显示为黑色。卡片提示时，请允许 pb-mapper 在后台不受限制地运行，否则手机休眠时 Android 可能切断连接。观看者的鼠标左键就是你的手指（单击是点按，按住是长按，拖动就是拖动），右键是返回，中键是主屏幕，滚轮用来滚动，**快捷键** 里有 **返回**、**主屏幕**、**最近使用的应用** 和 **通知栏**。

**添加并记住电脑。** **添加电脑**（在列表里，或从圆形按钮）接收你粘贴的邀请，手机上也可以扫码。**记住此电脑** 在 Windows、macOS、Linux 和 Android 上默认打开，第一帧画面到达后把这台电脑留在列表里，邀请加密保存在本机：Windows 用 DPAPI，macOS 用登录钥匙串里的密钥，Android 用 Android Keystore 包裹的密钥，Linux 用一个只有你的用户可读的文件里的密钥，它挡得住这台电脑上的其他用户，挡不住以你的身份运行的程序。iPhone 和 iPad 暂时还不能记住电脑。

**查看。** 应用在 Windows、macOS、Linux、Android 和 iOS 上都用硬件解码 H.265 或 H.264 显示画面；设备没有解码器时退回 JPEG，最高 8 FPS。Linux 用 GStreamer 解码，应用本身不带它，解码后的画面在 GPU 上转换颜色；GStreamer 1.24 及以上时，若驱动允许，VA-API 解码器的画面会一直留在显存里（尚未在真机上试过；`PB_MAPPER_VIDEO_DMABUF=0` 可关闭）。有两块显卡的电脑（如带 Intel 或 AMD 核显和 NVIDIA 独显的笔记本）上，会先试绘制应用窗口的那块显卡上的硬件解码器，再试另一块显卡上的，另一块显卡因此可以保持休眠（尚未在这样的电脑上试过）；连接质量面板会写明解码器所在的显卡。GStreamer 1.24 之前（Ubuntu 22.04、Debian 12），Intel 和 AMD 显卡要装上表中列出的 `gstreamer1.0-vaapi` 才会硬件解码。缺少下列软件包时会用 JPEG（包名来自各发行版的打包，并非每个都试过）：

| | Debian / Ubuntu | Fedora | Arch |
| --- | --- | --- | --- |
| 必装 | `gstreamer1.0-plugins-base gstreamer1.0-plugins-bad` | `gstreamer1-plugins-base gstreamer1-plugins-bad-free` | `gst-plugins-base gst-plugins-bad` |
| 软件解码 | `gstreamer1.0-libav` | `gstreamer1-plugin-openh264`（仅 H.264）或 RPM Fusion 的 `gstreamer1-libav` | `gst-libav` |
| Intel 显卡 | `intel-media-va-driver`；GStreamer 1.24 之前另加 `gstreamer1.0-vaapi` | `intel-media-driver` | `intel-media-driver` |
| AMD 显卡 | `mesa-va-drivers`；GStreamer 1.24 之前另加 `gstreamer1.0-vaapi` | RPM Fusion 的 `mesa-va-drivers-freeworld` | `mesa` |
| NVIDIA 显卡 | 专有驱动 | RPM Fusion 的 `akmod-nvidia` 与 `xorg-x11-drv-nvidia-cuda-libs` | `nvidia-utils` |

装上某个软件就能让画面更好时，连接质量面板顶部和 **显示 → 编码** 会提示，直到选择 **不再显示**，这台电脑会记住。Windows 上，显卡能解码 H.265 却缺少微软的 HEVC 视频扩展、会话因此只用 H.264 时，**获取 HEVC 视频扩展** 会在 Microsoft Store 中打开它，它在 Store 中是付费应用；厂商已预装它的电脑不会出现这条提示。Linux 上，缺少 GStreamer 的视频解码器（画面此时是 JPEG）时，提示会给出在 Debian、Ubuntu、Fedora 或 Arch 上安装表中前两行的命令；没有 H.265 硬件解码器时，提示指向显卡那几行：视频驱动，以及 GStreamer 1.24 之前 Intel 和 AMD 显卡还需的 `gstreamer1.0-vaapi`；**安装指南** 打开本节。H.265 相关的提示只在 **编码** 为 **自动** 时出现。应用每次启动只查找一次解码器，所以装好后请（从托盘）退出应用再重新打开。

**另一块屏幕。** 对方电脑有不止一块显示器（例如接了外接显示器的 Mac）且你正在控制时，**显示 → 远程显示器** 会列出这些显示器，编号与那台电脑卡片上的一致；手机上在 **更多** 里。选中一块，立即改为查看并操控那块显示器，无需重连；正在查看的那块被拔掉时，菜单里仍有其余还连着的显示器可选。正在查看这台电脑的所有人都会和你一起切换，你在原来那块显示器上改过的分辨率会先恢复。所有人都断开后，下一次连接重新从那台电脑卡片上选定的显示器开始。两台电脑都需要本版本；以 **开启远程控制** 共享的 Windows 电脑只共享卡片上选定的那块显示器。

**打字。** **快捷键 → 输入法** 按电脑选择键盘怎么输入。**本机**（默认）由你自己的输入法组字，中文、日文、韩文都可以，候选窗出现在远程指针旁边，上屏的文字发给对方；单独按一下 Shift 或 Ctrl+Space 仍在本机切换输入法。有些输入法（例如 Windows 上的微信输入法）把按住 Shift 点鼠标也当作这一切换，所以 Shift+点击之后本机输入法可能变成英文，在其他程序里也一样；再单独按一下 Shift 即可切回。**远程电脑** 按键位发送按键，由对方的键盘布局和输入法打字；快捷键里的 **切换输入法** 向 Windows 发送 Win+Space，向 Mac 发送 Ctrl+Space。对方是 Mac 时，快捷键换成 Mac 自己的 **切换应用**（⌘Tab）、**强制退出**（⌥⌘Esc）和 **聚焦搜索**（⌘Space），手机的修饰键栏显示 ⌃ ⌥ ⇧ ⌘。Mac 与其他电脑之间默认互换 Cmd 和 Ctrl（同一菜单里的 **Cmd 键用作 Ctrl** 或 **Ctrl 键用作 Cmd**）。对方的 pb-mapper 版本较旧时，字母、数字和空格作为按键发送，其余作为文字发送。

**全屏**（Windows 上的应用）：画面拥有键盘焦点且你在控制时，本机系统的快捷键只发给远程电脑——Win 键和 Alt，连同按住它们时按下的键（Alt+Tab、Alt+F4、Win+D、Win+Space），以及 Ctrl+Esc、Ctrl+Shift+Esc、F10 和 Print Screen；单独按一下 Win 键打开的是远程电脑的开始菜单。本机输入法照常组字。从顶部工具栏退出全屏，或用鼠标切到别的程序，这些快捷键就回到本机。Ctrl+Alt+Del 和 Win+L 仍会作用于本机：Windows 在任何程序之前处理它们。

**滚动**（尚未在真机上试过）。鼠标滚轮转一格，远程电脑就滚动一格，滚得和对方自己滚一格一样远，在 Windows、macOS 和 Linux 上都是如此。在触控板上快速一划，手指离开后远程电脑仍会继续滚动，并像应用自己的列表那样逐渐减速（在 Mac 上像 iPhone 的列表，其他系统上像 Android 的列表），直到你再次触碰触控板、点击或转动滚轮为止。对方是本版本的 Windows 或 Mac 时，触控板滚动会跟着手指平滑地发过去；对方版本较旧时，按一格一格滚动。

**保持连接。** 画面经互联网直连传来时，查看端会经 relay 再保留一条通往同一台电脑的暂停连接。直连路径不再传来任何数据而 relay 仍然可用时（防火墙开始丢弃 UDP、路由器改了那台电脑的地址），查看端在约 1.5 s 收不到任何字节后切换到这条连接（链路慢时更久），不必等 4 s 会话结束再重连；对方电脑的查看者列表里仍是你，你的操控权和它改过的分辨率也都保留。画面从新的关键帧恢复。反过来，因直连一时失败而只能先走 relay 的会话，会在旁边继续尝试直连（不早于这种失败后直连的暂停期，起初 10 s），一连上就切换过去。本机自己的网络变化时（例如从 Wi-Fi 换到移动数据）两者都无济于事：两条连接都会断开，查看端照旧重连。同一局域网内的会话、只走中继的会话，以及对方是旧版 pb-mapper 时，都没有第二条连接。

**指针** 会显示对方的形状（文字上是 I 形光标，链接上是手形，窗口边缘是缩放箭头）。在桌面端操控时，你自己的指针移到画面上就会变成这个形状；你的系统没有的形状（某个程序自己的光标，或 Mac 上的忙碌指针）直接用对方的指针图像，指针依旧和鼠标一样跟手；手机上则把它画出来。对方的 pb-mapper 版本较旧时显示普通箭头。

**监督 Agent 操作。** 远程桌面默认先旁观。在共享端选择「分别邀请旁观者、所有者和 Agent」后，原邀请失效，新的普通邀请仅供旁观。请将所有者邀请（`pbo1.`）交给监督人，为每个 Agent 签发独立邀请（`pba1.`）。这两类专用邀请一小时后过期，停止共享或改为仅观看会立即失效。从 Windows 后台服务切回应用共享会保留分角色设置，请重新签发邀请。

**操作成员与人数上限** 显示正在使用和已预留的名额。默认总计最多 4 位操作者，真人和 Agent 各自最多 4 位。4 个观看席位另计。每份 Agent 邀请都会预留一个名额，撤销闲置邀请即可腾出名额。画面中每位操作者的指针以颜色和编号区分，所有人共用系统鼠标和键盘焦点。所有者可开启 5 分钟的共同操作，真人输入时 Agent 暂停。确认后可允许 Agent 继续，也可接管并断开 Agent，满员时仍能接管。

**AI 代理。** 在 macOS、Windows 和 Linux 上，点远程桌面页上的圆形按钮，再点 **AI 代理**：打开的面板里是下面这些卡片。Android 手机上只有 **这台手机**。

- **AI 代理能在这台电脑上做什么**，由 **这台电脑** 里的 **AI 代理** 磁贴决定，适用于由应用共享的 Mac 和 Windows 电脑。它提供无障碍工具；**运行命令** 和 **读写文件** 在 **更多设置** 里各有开关，点 **开启远程控制** 时一起打开。Windows 后台共享支持截图，允许控制时也支持鼠标和键盘操作。电脑未分角色共享时，持有邀请的人都能使用已开启的工具。仅向可信的人授权。
- **这台手机 → 允许 AI 代理使用这台手机**（Android 11 及以上；已在 CI 的 Android 14 模拟器上运行，尚未在真机上试过）：电脑上运行的 AI 代理可以经同一个无障碍服务看到手机屏幕、点按、滑动、输入，按返回键和主屏幕键，并读取应用显示的内容，与是否共享屏幕无关。在那台电脑的 **AI 代理可用的设备** 里用这台手机的 AI 代理邀请添加它。邀请在重启后保持不变；你以“允许控制”共享屏幕期间，它还能让 AI 代理退回到远程桌面。手机锁屏时，点按和输入会被拒绝。持有邀请的人都能这样使用这台手机，请私下传递；它与给观看者的邀请不是同一份，拿到共享屏幕邀请的人不能凭它以 AI 代理的方式使用这台手机。
- **连接 AI 代理**：启动一个只有这台电脑能访问的接口（`127.0.0.1`，默认端口 47391，可在“更多选项”里更换），凭令牌访问：MCP 在 `/mcp`，REST 在 `/v1` 下。随后给出 Claude Code 的命令、Cursor 等 MCP 客户端的配置和 curl 示例。这台电脑上拿到令牌的程序可以使用列表里的每台电脑：请妥善保管，疑似泄露时 **重置**。
- **AI 代理可用的设备** 列出可用的本机和已记住的电脑。选择 **添加** 时可粘贴专用 Agent 邀请（`pba1.`）、原生邀请（`pbc1.`）或桌面邀请（`pbd1.`）。在设备的菜单里，**测试连接** 检查连接，**看一眼画面** 获取截图，两者都可能短暂占用观看席位。添加的电脑在 macOS 和 Windows 上由系统加密，在 Linux 上使用仅当前用户可读的密钥文件加密。

接口的路径和 `pb-mapper-computer` 命令见[电脑操作](computer-use.zh-CN.md)。

**已在 Mac 真机上验证**内置 Retina 屏和外接屏采集，以及在 macOS 查看端观看共享画面。未授予辅助功能权限时，应用会以仅观看模式开始新的共享。共享 Android 手机，以及让 AI 代理使用手机，已在 CI 的 Android 14 模拟器上运行，还没有在真机上运行过。iPhone 和 iPad 仍待真机验证。Linux 查看端只在 WSL 下运行过。各项在哪里验证过见[远程桌面](remote-desktop.md#measurements-and-remaining-acceptance)（英文）。

**在 Windows 上安装与更新。** 安装程序会安装 pb-mapper（允许管理员提示时为所有用户安装），并在开始菜单添加「pb-mapper」。0.11.0 的安装程序让快捷方式启动的是桌面辅助程序，它不显示任何窗口，于是 pb-mapper 看起来没装上，登录时也不会启动：请手动安装一次 0.12.0（0.11.0 的应用内更新仍走旧流程），如果固定过任务栏，请重新固定。从 0.12.0 起，应用里的 **更新** 会保持应用打开，直到 Windows 允许安装，然后重新打开应用。如果在桌面服务共享本机时手动升级，请退出旧窗口，从开始菜单打开 pb-mapper，再在远程桌面页的 **这台电脑** 里更新桌面服务。

## 环境变量

- `PB_MAPPER_SERVER`：CLI 默认服务器地址
- `MSG_HEADER_KEY`：32 字符管理员密钥或 `pbmt1_` 临时凭据
- `PB_MAPPER_AUTH_STATE_DIR`：中继认证状态目录（Linux 系统服务默认 `/var/lib/pb-mapper/auth`；无特权 Linux、macOS 与 Windows 使用当前用户可写的应用目录）
- `PB_MAPPER_AUTH_MAX_TEMP_KEYS`：临时 key 固定容量，默认 `65536`
- `PB_MAPPER_AUTH_MAX_TEMP_TTL_SECS`：临时 key 最大 TTL，默认 30 天
- `PB_MAPPER_LEGACY_PROTOCOL`：`allow` 或 `deny`，默认 `allow`
- `PB_MAPPER_MAX_SERVICES_PER_NAMESPACE`：每命名空间 service 数，默认 `256`
- `PB_MAPPER_MAX_REGISTER_CONNECTIONS_PER_SERVICE`：每 service 控制连接数，默认 `16`
- `PB_MAPPER_MAX_STREAMS_PER_NAMESPACE`：每命名空间活动 stream 数，默认 `1024`
- `PB_MAPPER_NEW_STREAMS_PER_SECOND`：每命名空间持续新建 stream 速率，默认 `100`
- `PB_MAPPER_NEW_STREAMS_BURST`：每命名空间新建 stream 突发量，默认 `200`
- `PB_MAPPER_KEEP_ALIVE`：启用 TCP keep-alive（设置为 `ON`）
- `PB_MAPPER_TCP_CONGESTION`：未给出 `--tcp-congestion` 时，Linux 上 relay 的 TCP 拥塞控制算法，例如 `bbr`；不设置则沿用内核默认值
- `PB_MAPPER_LOG_FORMAT`：tracing 输出格式，可选 `pretty`（默认）、`compact` 或 `json`
- `PB_MAPPER_CONTROL_IO_TIMEOUT`：通用控制 I/O 超时，默认 `30s`；恢复建连采用更短的自适应/总期限，上限 `5s`，配置更小值仍然生效
- `PB_MAPPER_STREAM_ACK_TIMEOUT`：stream ACK 的初始/最小等待预算，默认 `300ms`；各控制连接根据实测延迟和超时调整预算，再切换候选
- `PB_MAPPER_STREAM_READY_TIMEOUT`：收到 ACK 后的最小数据流等待时间，默认 `1s`；至少覆盖自适应 ACK 预算的两倍，并受建流总期限约束
- `PB_MAPPER_STREAM_RECOVERY_TIMEOUT`：等待替代注册的最小窗口，默认 `2s`；同时覆盖 suspect 宽限期 + 初始 ACK 预算 + `200ms`，并受 `5s` 建流总期限约束
- `PB_MAPPER_CONTROL_CONN_POOL_SIZE`：每个注册服务并行保持的服务端控制连接数量，默认 `2`，最大 `16`
- `PB_MAPPER_CONTROL_HEARTBEAT_INTERVAL`：register 角色控制连接心跳间隔，默认 `2s`
- `PB_MAPPER_CONTROL_HEARTBEAT_TOLERANCE`：已注册控制连接多久没有收到入站控制消息后进入 suspect 并触发远端注册探测，默认 `6s`
- `PB_MAPPER_CONTROL_SUSPECT_GRACE`：控制连接持续无入站消息时的额外宽限期，也是 relay 确认失效的最小宽限期，默认 `2s`；status 中仍有记录不能延后接收期限
- `PB_MAPPER_REGISTRATION_PROBE_TIMEOUT`：register 角色每次远端注册状态探测的超时时间，默认 `1s`
- `PB_MAPPER_SERVER_LEASE_TIMEOUT`：server 侧 V2 已注册控制连接的空闲租约超时，默认 `15s`
- `PB_MAPPER_SERVER_LEASE_SWEEP_INTERVAL`：server 回收租约已过期的已注册控制连接的扫描间隔，默认 `5s`。填 0 会回退到默认值：每次扫描都要遍历全部注册，周期为 0 反而会拖垮它本该保护的流量
- `PB_MAPPER_REGISTRATION_REJECT_BACKOFF_MIN` / `_MAX`：register 角色被服务器*拒绝*注册（例如连接配额已满）后的重试等待时间，区别于连不上服务器时的传输重试，默认 `5s` 与 `80s`。任一端填 0 都会回退到默认值；上限低于下限时退化为固定间隔
- `PB_MAPPER_CLIENT_HEALTH_CHECK_INTERVAL`：client 侧本地 listener 重新确认远端 service key 仍已注册的间隔，默认 `15s`
- `PB_MAPPER_CLIENT_HEALTH_CHECK_TIMEOUT`：client 后台 key 健康检查的最长等待时间，默认 `5s`；自适应建连预算可以缩短该期限
- `PB_MAPPER_CLIENT_HEALTH_FAILURE_THRESHOLD`：连续多少次健康检查失败后将状态标记为 `retrying`，默认 `3`；本地 listener 保持监听
- `PB_MAPPER_TUNNEL_IDLE_TIMEOUT`：TCP 隧道双向完全空闲后的关闭时间，默认 `1h`
- `PB_MAPPER_HALF_CLOSE_IDLE_TIMEOUT`：TCP 隧道半关闭后另一方向无数据时的关闭时间，默认 `60s`
- `RUST_LOG`：日志级别，例如 `info` 或 `debug`

超时值支持纯秒数，也支持 `ms`/`s`/`m`/`h` 后缀，例如 `500ms`、`60s`、`10m`、`1h`。

## Docker 部署

服务器容器部署请见 [`DOCKER_README.md`](../DOCKER_README.md)。
