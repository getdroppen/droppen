# remote-hand-server

Droppen（原名 remote-hand）的服务端，Rust + [gotcha](https://crates.io/crates/gotcha) 0.5.2
（axum 0.8 + 从类型派生的 OpenAPI）。由 `server/`（Hono + `@hono/zod-openapi`）
逐模块移植而来，唯一**刻意**没有移植的是 browsers（`/api/browsers*`）——那个功能连同
TypeScript 服务端一起退休了。

构建产物是**一个可执行文件**：`web/dist` 在编译期由 rust-embed 打进二进制，运行时不需要
Node、不需要静态资源目录。

数据目录 `~/.local/share/remote-hand` 与配置目录 `~/.config/remote-hand` 沿用 Droppen
改名前的名字:每套安装、launchd job / systemd 服务单元和更早的版本都按这些绝对路径找数据,
改名会把同一台机器上的数据分成两份。这两个目录名和它们下面的路径是兼容面,不是遗留。

以下命令都在仓库根目录运行（`--out` 等相对路径相对于根目录）：

```bash
cargo run -p droppen-server -- serve                                   # 127.0.0.1:8700
cargo run -p droppen-server -- export-openapi --out openapi/openapi.json
cargo run -p droppen-server -- replay --log <录像>.ndjson --home /tmp/replay   # 见「会话飞行记录器与 replay」
cargo test -p droppen-server
cargo clippy -p droppen-server --all-targets --all-features -- -D warnings
```

`web/dist` 缺席时 `crates/droppen-server/build.rs` 会把 embed 降级成一个「请先跑 pnpm build」的占位页，所以
在没构建过前端的干净 checkout 上 `cargo check` / `cargo test` 照样能跑。

## 布局

服务端 crate 只是入口：每个子系统都是 `crates/` 下自己的 crate，按 `layers.json` 给的层次依赖彼此。
子系统的路由跑在它自己的状态上，在 `crates/droppen-server/src/api/mod.rs` 里各占一行注册（大多是 `XxxState::routes`）；
`crates/droppen-server/src/api/state.rs` 是唯一知道 `AppState` 各字段的地方，从它造出每个子系统的状态。

| 路径 | 负责 |
| --- | --- |
| `crates/droppen-server/src/api/` | 路由：每个子系统的路由各占一行注册、`AppState` 与它造出的各子系统状态（`state.rs`），以及要同时读几个子系统的会话列表、详情、会话 websocket 和设置 |
| `crates/droppen-server/src/app.rs` | 应用装配：config / state / 用 `Gotcha` builder 组装 routes 与文档端点 / bind、本服务驱动的 CLI（`register_providers`、`transcript_sources`、`logins`），以及自己的 listener 与可停机 serve loop（gotcha 的 `run`/`bind` 不带 `ConnectInfo`） |
| `crates/droppen-server/src/app/adapters.rs` | 一个 crate 声明而由另一个 crate 的类型回答的端口 |
| `crates/droppen-server/src/stream_source.rs` | link 从本机会话复制的内容：agent 的 `StreamSource`，读会话与 drive 的实时状态 |
| `crates/droppen-server/src/cli.rs`、`crates/droppen-server/src/cli/` | 命令行：一棵 clap 树；`crates/droppen-server/src/export.rs` 是其中的 `export-openapi` |
| `crates/droppen-server/src/static_files.rs` | 打进二进制的前端 |
| `crates/droppen-server/src/desktop_app.rs` | 由桌面 app 启动的服务端 |
| `crates/droppen-server/src/shutdown.rs` | 让服务端停下的信号，以及停下时要收拾的东西 |
| `crates/droppen-server/src/provider_tests/` | 需要真 provider 的底座测试：在入口注册的 provider 上（`register_providers`），以及 spawn 闸门与运行的源码扫描 |
| `crates/droppen-server/src/accounts_tests/`、`crates/droppen-server/src/setup_tests.rs` | 账号规则与首次使用向导在入口构造的真实登录上的测试（`logins`） |
| `crates/droppen-notify/` | 服务端的两条提醒通道：会话自己决定「这件事值得打扰你」时走的 Bark，以及注进会话的 `rh-notify` 与 skill（`notify`）；服务端决定发的 Web Push 与同时转给 Bark 的分发（`push`） |
| `crates/droppen-base/` | 各子系统都用、却不属于任何一个的底层工具：时钟（`time`）、文本编码（`text`）、只有本用户可读的文件（`fsutil`）、「文件里那个 pid 还是当初那个进程吗」的两道守卫（`procs`）、出站 webhook 的守卫（`outbound`）、读环境变量（`env`）、spawn 的环境与输出脱敏（`process_env`）、二进制的两个名字（`program`） |
| `crates/droppen-instance/` | 实例的底座：各子系统共用的路径（`paths`）、一个服务端独占的实例目录与宣示所有权的 `flock`（`instance`）、改名也不变的服务端身份（`identity`），以及实例自己的 SQLite 状态库和只增不改的 schema（`db`） |
| `crates/droppen-http/` | 每个路由模块都站在上面的 HTTP 工具：错误体与状态码、出错即 `400` 的提取器、websocket 保活与限时发送、构建身份（`SERVER_VERSION`）、`substate!`；以及基于 gotcha `ConfigBuilder` 的配置加载（`config`，类型化默认值，loopback 8700，`PORT`/`HOST` 兜底层）、OpenAPI 文档归一（`openapi_ext`）和每个 `/api/*` 请求都要过的同源守卫（`origin`） |
| `crates/droppen-supervisor/` | `remote-hand-server up`：重启子进程、回滚坏二进制、收孤儿（`supervisor`）；`POST /api/server/self-upgrade`，以及 `<data>/bin` 这个二进制仓库（`selfupdate`） |
| `crates/droppen-auth/` | 本机账号：谁能和这个服务端说话。账号与 argon2id 哈希（`users`）、登录会话（`sessions`）、websocket 与下载用的短命票据（`tickets`）、失败锁定（`lockout`）、没有账号的实例的设置码（`setup`）、本机控制 socket 发的一次性令牌（`local_open`）、`/api/auth/*`（`routes`）、`user` / `setup-code` / `open` 命令行（`cli`），以及每个请求最先经过的登录守卫（`guard`） |
| `crates/droppen-files/` | `$HOME` 下的浏览、读取、下载与上传——客户端传来的路径只在这里被解析和收敛，经 Droppen 进来的设备另被挡在服务端自己的数据和配置目录之外（`FileRoots::fence`）；以及 transcript 里私有 GitHub 仓库图片的代理（`media`，走本机 `gh` 的登录） |
| `crates/droppen-workbench/` | 会话周围的窗格与布局：浏览器通过 websocket 驱动的 PTY（`terminals`）、每个 app 一个 code-server 及 iframe 用的 `/embed/{id}/*` 反向代理（`apps`，`crates/droppen-workbench/src/apps/embed.rs`）、持久化分屏布局（`screens`）、界面偏好（`prefs`） |
| `crates/droppen-plugins/` | 插件宿主：本实例装了哪些插件、哪些开着（配置 > 实例自己的决定 > 关）、它们的代码从哪里供给（`serve`，带实例级的能力密钥）、每个插件自己的文档存储（`store`）、安装包的校验（`install`）、`/api/plugins*`（`routes`）和 `plugin` 命令行（`cli`）；经 Droppen 进来的设备看不到任何插件 |
| `crates/droppen-sessions/` | 会话本身：各处共用的会话词汇与线上数据形状、会话列表、未读与已读标记（`attention`，`…/seen` 路由在 `attention::routes`）、标题、置顶、归档、本实例的会话归属（`owned_sessions`）、`index.db`（`index`）、transcript 加载器（`loader`）和 token 用量统计（`stats`）；每个 CLI 的 transcript 都经 `Transcripts` 端口读，由各自 provider 里的读取器实现 |
| `crates/droppen-accounts/` | 账号本身：服务端保存的多个登录（`store`）、会话从哪个账号启动、碰到限额换到哪个（`rotation`）、限额与休息（`limits`、`rest`）、本机自己的登录（`local_login`）、凭据保存前的验证（`verify`）、用量缓存与探测调度（`quota`）和 `/api/accounts*` 路由；与 CLI 有关的一切都经 `Login` 端口问各 CLI 的登录，由各 CLI 的 provider 实现（`droppen-provider-claude-code`、`droppen-provider-codex` 的 `login`） |
| `crates/droppen-provider/` | 各 CLI provider 共用的底座：`Provider` 与 `Run` 端口、provider 注册表、spawn 闸门与会话认领（`gate`）、运行日志（`runs`）与各 provider 的运行共用的宿主（`RunHost`）、会话 shim（`shim`）、排队、回执（`receipts`）、提问（`questions`）、草稿（`drafts`），以及模型列表的端口和路由（`models`）；`testing` 是给测试用的探针，只在 `test-support` 下 |
| `crates/droppen-provider-acp/` | ACP agent 的 provider：用户配置的每个 ACP agent 及其路由（`agents`，内置预设在 `acp-agents.json`）、每个会话一个 agent 进程（`conn`、`client`、`driver`）、协议消息（`protocol`）、模型列表（`models`）和 transcript（`sessions`）；不点名任何具体 agent，由入口注册 |
| `crates/droppen-provider-claude-code/` | Claude Code 的 provider：常驻驱动（`resident`）、模型列表（`models`）、会话读取器（`sessions`）、一次 spawn 跑在什么根目录下（`claude_roots`）、会话飞行记录器与它的 `replay` 子命令（`record`），以及它在账号里的那一部分：登录（`login`）、用量探测（`quota`）和两个登录向导（`setup_token`、`usage_login`） |
| `crates/droppen-provider-codex/` | Codex 的 provider：app-server 驱动（`app_server`）、Codex 线程的读取、工具卡片与跨实例认领（`sessions`）、模型列表（`models`）、额度读取（`quota`）和登录（`login`）；由入口注册 |
| `crates/droppen-drive/` | 驱动会话的路由，以及所有进程类子系统挂靠的 `Drive` 状态；`feed/` 是单会话 websocket feed；`feed/global.rs` 是 `GET /api/events` 背后的会话列表 feed；`chats/` 是即时聊天：锚点目录里的 CLI 会话，加上 BYO-API 后端与它的流式回复；`schedule/` 是定时任务：一条 cron 表达式（按**服务器本地时区**解释）到点新开一个会话；`runner.rs` 是那个五秒一跳、只在持有实例锁时才启动的循环；`testing` 是给服务端测试用的探针，只在 `test-support` 下 |
| `crates/droppen-setup/` | 首次使用向导：检测装了什么、登录了没有（`detect`、`locate`、`shell`）、在终端里跑的安装与登录（`tasks`、`commands`、`runner`）、最近用过的文件夹（`folders`）和向导进度（`progress`）；各 CLI 的登录经 `droppen-accounts` 的 `Login` 端口回答，由服务端实现 |
| `crates/droppen-aggregator/` | 设备角色：这台电脑以它跑 AI 的那个身份，作为账号的设备去控制其他设备。在 hub 上签到、取管理员封给它的其他主机的机器密钥（`controller`、`hub`、`keys`），按 `access` 选定的范围跟随它们的索引、状态和最新会话（`copies`），存进 `aggregator/copies.db`（`store`），并在内存里交给本机页面（`live`）；另有给 `docs/hub-api/` 契约检查用的流量记录（`traffic`）。它需要的入网状态经 `Enrollment` 端口由 agent 填上 |
| `crates/droppen-agent/` | 机器角色：这台电脑在账号里的身份（种子与机器密钥，`seed`、`fingerprint`）、用设备发的注册码加入账号（`enroll`）、到 hub 的连接与设备的端到端握手（`link`、`hub`）、账号链的状态与争议声明（`state`、`dispute`）、中继（`relays`）与直连路径（`direct`）、通道到本机回环 API 的桥接（`bridge`）、加密的流（`streams`）和身份密钥轮换（`rotation`）；`agent enroll` / `agent status` 的执行部分（`cli`）。推送密钥、账号变化提醒和要复制的会话经 `LinkHost`、`StreamSource` 端口由入口填上 |
| `crates/droppen-pty/` | 活过服务端重启的 pty：shim 进程（本二进制的隐藏子命令 `pty-shim`）、它的帧格式、环形缓冲与屏幕模型、留在磁盘上的边车文件，以及服务端这一侧的连接 |

## 集中在入口的几个模块

框架给不了的、或者只有入口才看得全的东西，集中在这几个文件里，而不是散落在各子系统：

- **`crates/droppen-http/src/openapi_ext.rs`** — 响应本身由 handler 上的
  `#[api(responses(..), errors(..))]` 声明；这里只剩整个文档的形状归一：注册 `bearerAuth`
  方案、把 `$ref` 旁的 `nullable` 提到组件上（`hoist_nullable_refs`）、把 `anyOf` 里的
  `null` 折回 `$ref`，以及恢复被容器级 `#[serde(default)]` 放松掉的 `required` 表。另有
  `Nullable<T>` / `Optional<T>` / `AnyValue` 这三个 zod 对齐包装和文档二进制的 `BinaryBody`。
- **`crates/droppen-server/src/export.rs`** — `export-openapi` 命令。用与线上服务相同的路由注册（`app::routes`）调
  `GotchaRouter::into_openapi` 生成文档再写盘：不起服务、不占端口、没有请求，也就不再需要
  实例锁或关掉登录守卫。`crates/droppen-server/tests/integration/probe.rs` 守住线上文档与 `openapi/openapi.json` 一致，
  `crates/droppen-server/src/export.rs` 的测试守住导出与线上文档一致。
- **`crates/droppen-server/src/shutdown.rs`** — 服务端自己 serve 之后的停机流程：SIGINT/SIGTERM、放在 state 里的
  `CancellationToken`（让活着的 websocket 与 listener 同时收到停机），以及按序拆掉 feeds /
  terminals / apps / 全局 watcher 的 `Cleanups`。listener 之所以是自己的：gotcha 0.5.2 的
  `run`/`bind` 虽然能用 `connect_info(true)` 带上三个守卫要的 peer 地址，但停机顺序不对——
  见下文「生命周期」。
- **`crates/droppen-server/src/static_files.rs`** — 挂在 router fallback 上的单个 tower `Service`，从二进制里取资源、
  深链接回落到 `index.html`、让 `/api/*` 的 404 仍然是真 404。

## 部署与运维注记

这些不是「填坑」，而是几条**必须由部署方式满足**的前提。破掉任何一条，重启存活就失效，
而且失效得很安静——终端还在网页上列着，只是背后的 shell 已经没了。

### 信号只能发给 serve 进程，绝不能发给进程组

pty shim、嵌入式 app、后台 CLI 都被刻意 spawn 进各自的进程组（`process_group(0)`），
就是为了活过服务端退出。**shim 自己不装任何信号处理器**——它没有 `SIGTERM` handler，
也不需要有：它靠的是「信号根本打不到它身上」。所以停止服务端时，信号必须精确地发给
serve 那一个 pid：

- `remote-hand-server up` 已经这么做了（`kill(child, sig)`，永远不是 `kill(-child, sig)`）；
- systemd 下必须写 `KillMode=process`。默认的 `control-group` 会把整个 cgroup 一起杀掉，
  也就是把所有 shim 一并带走；
- launchd 下必须在 plist 里写 `AbandonProcessGroup`（`<key>AbandonProcessGroup</key><true/>`）。
  没有它，job 停止时 launchd 会杀掉整个进程组。

反过来说：`up` 之所以能当容器里的 pid 1，正是因为这些进程在服务端退出后会被过继给它，
而它用 `waitpid(-1)` 无差别收尸。镜像里因此不需要 tini / dumb-init / `--init`。

### 退出码 75：实例锁被别人占着，不是二进制坏了

`serve` 发现实例锁已被另一个服务端持有时，提示文字不变，但退出码是 **75**
（`EX_TEMPFAIL`），其余任何失败仍是 1。`up` 把 75 当作「等持有者走」：不计入快速失败、
永远不会因此把二进制挪成 `.bad`，日志里写出持有者的 pid，按平常的退避（最长 30 秒）
反复重试，锁一空出来就接管。

最常见的来路是 `up` 自己被 `SIGKILL`（OOM、服务管理器停止超时）：它的 `serve` 按设计活了下来、
继续持锁并继续服务，服务管理器拉起的新 `up` 于是一直撞锁。以前这会在三次后把好好的二进制
回滚掉，没有 `.prev` 时服务就再也起不来。`up` 不去「收养」那个孤儿进程（它不是自己的子进程，
无法 `waitpid`，而锁文件里的 pid 只是提示、可能被复用），只认内核的 `flock`。

### `<data>/bin` 是按数据目录共享的，不是按实例

自我更新换的是 `<data>/bin/remote-hand-server`，而 `<data>` 由**同一个数据目录下的所有
实例**共享——`instances/<name>/` 才是每个实例独占的部分。这带来一个需要知道的语义：

- 在实例 A 上调用 self-upgrade，换掉的是所有实例都会用到的那个二进制文件，但**只有 A 会
  重启**（退出的是 A 的 serve 进程，A 的 supervisor 把它拉起来）；
- 实例 B 继续跑着旧二进制，直到它自己下一次重启为止；
- 因此「升级完成」在多实例部署里意味着「每个实例都重启过一次」。要立刻生效就逐个重启，
  或者干脆给每个实例配一个自己的 `DROPPEN_DATA_DIR`，让它们连二进制也不共享。

回滚阶梯（`.prev` → 镜像里那份）同样是共享的：A 触发的回滚会改变 B 下次重启时跑的东西。

### Web Push 要求 secure context，这条是浏览器定的

`crate::push` 的三条 REST 路由（`GET /api/push/vapid`、`POST`/`DELETE
/api/push/subscriptions`）在 HTTP 下**照常工作**——它们只是普通 JSON，诊断时正好可以直接
打。真正被卡住的是浏览器那一侧：`PushManager` 只在 secure context 里存在，也就是 HTTPS，
或者 `http://localhost`。局域网 IP 上跑纯 HTTP 时，`pushManager.subscribe` 根本无从调用，
网页因此显示「不支持」而不是静默地什么都不做。

能用的部署形态就这几种：

- 前面套一层带证书的反向代理（Caddy / nginx / Traefik），浏览器访问 `https://…`；
- Tailscale / Cloudflare Tunnel 之类自带 HTTPS 的隧道；
- 只在本机用时访问 `http://localhost:<port>`——`localhost` 被规范单独豁免，IP 形式不算。

前两种经过的名字（反向代理的域名、隧道的域名）要写进 `DROPPEN_ALLOWED_HOSTS`（逗号分隔），
否则服务端对发给这个名字的请求一律回 `403`（`crate::origin`「Which names the server answers
to」）。不用写的：IP 地址、`localhost` 和 `*.localhost`、本地网络的名字（不带点的单个名字、
`*.local`、`*.lan`、`*.home.arpa`、`*.internal`）和 tailnet 的 `*.ts.net`（`tailscale serve`
的名字也在其中）。本地网络的名字由这个网络自己的名字解析决定，所以同一网络里能控制名字解析的设备
仍能访问不需要会话的那几个接口（登录、首次设置、状态）；其余一切都要会话。

另外两条运维前提：

- **VAPID 私钥落在实例自己的 `state.db`（`0600`）的 `kv` 行里**
  （`~/.local/share/remote-hand/instances/<instance>/state.db`），首次有人调
  `/api/push/vapid` 时才生成。它是「这台服务端的身份」，换掉等于让所有已注册设备的
  订阅一次性作废；备份时要把实例目录一起带上，别只备份 `~/.config/remote-hand` 那几个。
  订阅归属于一个 origin，所以这个库按实例分开存：同机第二个实例有自己的密钥和自己的
  设备列表，不会把通知推到另一个实例的 PWA 上。老版本留下的
  `~/.config/remote-hand/push.json` 与实例目录里的 `push.json` 都不再被读入。
- **`DROPPEN_PUSH_CONTACT`** 覆盖 VAPID 的 `sub`（RFC 8292 §2.1：push service 出事时
  联系谁）。只接受 `mailto:` 或 `https:` 开头的值——Apple 的 push service 会直接拒掉别的
  形式——缺省是项目主页。

### 会话主动推送（Bark）：设备密钥永远不进会话

`crate::push` 是服务端替你判断「这一轮结束了」；`crate::notify` 是**会话自己**判断「这件事
值得打扰你」——卡在需要你决策、发现了你会想立刻停下来看的东西、长任务的里程碑、真的做完了。
这个判断只有 transcript 答得出来，文件系统答不出来，所以它是 agent 发起的，不是服务端推断的。

链路刻意绕了一圈：

```text
agent 跑 rh-notify ──POST /api/notify──> 本服务 ──> Bark ──> 手机
      （持会话 token）                    （持设备密钥）
```

把 Bark 的设备密钥塞进会话环境让 agent 自己 `curl` 是最省事的写法，也正是这个模块存在的
原因之所在——**不能那么做**：会话环境对 agent 跑的一切都可读，值会被引用进 transcript 与
总结，一个被要求排查网络问题的 agent 会大大方方把它打出来。所以密钥只留在
`~/.config/remote-hand/state.db`（`0600`；`notify` scope，与 `chat-provider` 同级，**全机共享**——
「你想收通知的那台手机」在哪个实例都是同一台），读接口只回掩码
（`https://api.day.app/••••Wc31`），写接口才收明文。作为交换，服务端是唯一同时知道两头的
一方，于是它能补上 agent 补不了的东西：会话标题，以及点开就回到那个会话的深链。

几条实现约束：

- **鉴权**：`POST /api/notify` **不豁免**。`crate::notify::token` 给每个会话签一个无状态的
  keyed MAC（HMAC-SHA256，密钥在上面那个库里），在 spawn 时注进环境；`auth::guard` 在这
  一条路径上多认这一种凭据，认出来的是 `NotifyCaller` 而不是 `AuthIdentity`——它不是身份，
  在别的任何路由上都换不到东西。无状态是因为常驻 claude 活得比服务端久，重启后没法把新的
  内存表递给一个已经在跑的进程。
- **不是 SSRF 跳板**：出站地址只来自服务端配置，请求体里没有 URL 可填。
- **限流**：每个会话 10 分钟 6 条，第 7 条 `429`，并且明说「留给真正需要的那条」。
- **`rh-notify` 是 Rust 子命令而不是 shell 脚本**：参数是模型写的散文，里面有引号、反引号、
  `$`、换行、CJK 和 emoji，手搓的 shell-JSON 编码器不是把请求体写坏，就是把
  「构建失败：`rm -rf $HOME`」变成一次事故。注进 PATH 的那一行 shell 只有
  `exec '<binary>' notify "$@"`——`"$@"` 是 POSIX 里唯一不重新分词、不重新展开的传参构造。
- **skill 只写进本服务自己的 Claude root**（`$CLAUDE_CONFIG_DIR/skills/rh-notify/SKILL.md`）。
  CLI 对 skill 的发现完全跟着 `CLAUDE_CONFIG_DIR` 走，没有回落到 `~/.claude` 这一说，所以跑
  在用户自己登录（本机 `~/.claude`）上的会话拿得到 `rh-notify` 命令、拿不到 skill：那个目录
  是用户的，往里撒文件的服务端是卸不干净的服务端。通道一关，下次 spawn 就把 skill 目录删掉，
  免得继续给 agent 广告一个只会被拒绝的工具。

## 会话飞行记录器与 replay

Session 页的渲染只能拿真实数据迭代，而值得拿来迭代的会话——四个子 agent 同时在写、一次
turn 卡住、崩溃中途 fork——要花一下午才能碰上一次，而且只碰得上一次。所以把它录下来。

`crates/droppen-provider-claude-code/src/record/` 给**每个 claude 会话**写一个只追加的 NDJSON：

```text
<data>/instances/<name>/session-logs/<session-id>.ndjson
```

跨 turn、跨进程、跨服务端重启都是同一个文件：settings 变了要重启 claude、升级换了服务端要
重新 attach，这些都只是往同一份录像里继续追加。每行一个事件，`v` + `at`（ISO-8601 毫秒
UTC）+ `kind` 三个公共字段，扁平结构，`jq` 一行就能看：

| `kind` | 内容 |
| --- | --- |
| `spawned` | selector（fresh/resume/fork）、pid、shim、cwd、model/effort/permission |
| `attached` | 收养一个上个服务端留下的 claude：pid、shim、journal 的 turn 标记、队列长度、待重放字节数 |
| `stdin` | 写给 claude 的整行（用户消息、`control_request`） |
| `stdout` | claude 写回来的整行，含非 JSON 的杂行；`replayed` 标记 shim 重放期间的历史 |
| `gap` | shim 环形缓冲溢出，`from`/`to` 之间的 stdout 永久丢失 |
| `lifecycle` | `turn-open` / `result` / `stalled` / `interrupt` / `escalate`(rung) / `respawn` / `recover`(selector + 死因) / `adopt` / `exit`(墓碑) |
| `transcript` | CLI 往 transcript 追加的每一整行：`file` 是 `main` 或 `agent:<id>`，`path` 相对于 Claude 配置根 |
| `sidecar` | CLI **整体重写**的文件：agent meta（单行、没有结尾换行，按行 tail 永远看不见它）与 `tasks/<id>/*.json` 检查清单 |
| `note` | 记录器自己说话（上限停录、游标丢失） |

**token 不会进录像，这是类型层面保证的**：账号 token 只活在 `process_env::Env` 里，spawn 时
`env_clear` 后整体套上，从不写进任何流；而记录器唯一能接受 spawn 信息的类型 `SpawnSummary`
根本没有能装环境的字段。剩下的 stdio 因此**原样记录、不做脱敏**：stdin 是用户自己的 prompt
和我们自己拼的 `control_request`，stdout 是 claude 的 stream-json——同样的内容 CLI 正在毫无
遮掩地写进两个目录之外的 transcript，而录像干的就是把那些文件抄下来。对它跑
`redact_secrets` 换不来任何安全，却会毁掉 replay 唯一依赖的性质：重建出的 transcript 与 CLI
写的那份逐字节相同。（脱敏仍然守着所有把子进程输出塞进 **API 响应**的路径，录像不是其中之一。）

几条运维事实：

- `DROPPEN_SESSION_LOG=0` 全局关掉；`DROPPEN_SESSION_LOG_MAX_MB`（默认 256，`0` 表示不限）是**单会话**
  上限。到顶是**停录**而不是轮转——录像只有从第一行开始才有意义，丢头保尾等于丢掉整份——
  停之前会写一条 `note` 说明，免得看起来像会话自己结束了。
- 旁边还有一个 `<session-id>.offsets.json`，记着每个 transcript 抄到了第几字节。没有它，每次
  服务端重启都会把整份 transcript 再抄一遍，replay 出来就是四份重复的对话。它要是丢了，
  transcript 会从**当前末尾**接着抄并写一条 `note`：录重了是静悄悄的错，录漏了是能被人看见
  并处理的不完整。
- 写入走一个独立 task + 无界 channel，成批 flush、**不 fsync**。记录失败永远只是沉默降级
  （目录建不出来、id 不像 id、文件打不开都退化成一个什么都不做的句柄），绝不会拖慢或拖垮
  会话本身。
- session shim 为了不截断 turn，留着 100 MiB 的 stdout 环形缓冲，每次 attach 都会整段重放。
  重放部分**最多只再录 8 MiB**，超出写一条 `note`：这些行上一个服务端已经写进同一个文件了，
  按重启次数重录会把上限全花在重复内容上，而录像一停，transcript 也跟着停——那才是 replay
  真正需要的一半。
- 会话被**归档**后 `find_claude_session` 就看不见它了，录像也就不再增加 transcript 行（记录器
  刻意走服务端自己的查找，好让它跟的永远是别处认定的那份文件）。取消归档即恢复。
- 只录 claude 的常驻会话。codex 是一次性 `exec` 运行、thread id 要跑起来之后才公布，没法在
  开跑时命名文件，暂时不录。

### 拿录像重放一遍

```bash
remote-hand-server replay --log <data>/instances/default/session-logs/<id>.ndjson \
                          --home /tmp/replay --max-gap 3 --speed 2
APP_HOME_DIR=/tmp/replay APP_SERVER__PORT=8701 remote-hand-server serve
```

replay 只做一件事：把 `transcript` / `sidecar` 事件按原始时间轴写回文件系统，在 `--home`
下按真实布局重建 `<data>/instances/<instance>/claude/projects/<project-dir>/<id>.jsonl` 与
`<id>/subagents/agent-*.jsonl`。它不渲染、不解析、不起服务——渲染要留给**真的服务端**，这
才是整件事的意义：真实数据流过真实管线。

- `--max-gap <秒>`（默认 3）把超过它的沉默压缩成它。会话跑六小时，其中五小时五十分在等人，
  这条参数是「几小时的会话不用等几小时」的全部原因。
- `--speed <N>` 把剩下的时间除以 N；`--instant` 完全不看表，一次写完。
- `--instance <name>` 决定 `managed` 的文件落进哪个实例的根，要和之后 serve 时的
  `APP_INSTANCE` 对上；两边默认都是 `default`。
- 同一个 `--home` 重放两次会**替换**而不是叠加：改渲染 → 重放 → 看效果这个循环，不该还要
  先删目录。
- 录像里的路径当作不可信输入处理：绝对路径、带 `..` 的、空的一律拒绝，replay 不能成为往
  `--home` 之外写文件的方法。

## 已经撞上的 gotcha 限制

按撞上的位置分组；括号里是上游出处，方便升级框架时逐条复核。响应声明都在 handler 的
`#[api(..)]` 上：成功侧由返回类型派生，错误侧用 `errors(..)` 声明；只改描述时用 0.5.1 的
简写 `responses(200 = "…")` / `errors(404 = "…")`，要指定 body 或状态码时用长写
`response(status = .., body = "..", description = "..")`。

### OpenAPI 响应派生

- 成功响应由返回类型派生一个；`Result` 的错误侧不再折进 `default`，而是由 `errors(..)` 逐状态
  声明——它替换整个 `Err` 分支，所以一个操作的所有错误状态写在同一个 `errors(..)` 里。
- 只改描述时用简写：`responses(200 = "…")` 沿用派生出的 body 与状态，`errors(404 = "…")`
  沿用错误类型的 body；没有派生 `default` 的 `Result` 操作必须写 `errors(..)` 或
  `drop_default`，否则 0.5 会把它加回来。
- 非 `200` 的成功状态用 `WithStatus<T, 201>` 发送，并在 handler 上声明
  `responses(201 = "…")`；`WithStatus` 单独不产生文档，必须配一条声明。
- 返回 `axum::response::Response` 的 handler 用 `skip_response` 关掉返回类型的派生，把每个
  状态都写进 `responses(..)`；二进制下载的 body 写成
  `droppen_http::openapi_ext::BinaryBody`，得到契约里的
  `{"type":"string","format":"binary"}`（gotcha 自带的 `Binary` 给的是 `contentMediaType`）。
- `Multipart` 抽取器派生不出请求体 schema，只有媒体类型；用
  `request_body(content_type = "multipart/form-data", body = "FileUpload", description = "…")`
  在 handler 上补上。

### schema 形状（与 zod 对齐）

- `<Option<T>>::required()` 恒为 `false`，表达不出 zod 的 `.nullable()`（一定在，但可以是
  `null`）（`gotcha_core-0.5.2/src/lib.rs:624`）→ `Nullable<T>`。
- `<Option<T>>::nullable()` 恒为 `Some(true)`，表达不出 zod 的 `.optional()`（可以缺省，但
  不会是 `null`）（`gotcha_core-0.5.2/src/lib.rs:627`）→ `Optional<T>`，配
  `#[serde(default, skip_serializing_if)]`。
- 两者都覆盖不到第三种：可缺省且不涉及 nullability 的 `z.any()` 盲盒 → `AnyValue`
  （`Screen.layout` 这类完全由客户端拥有的数据）。
- `Nullable<T>` 字段会把 `nullable` 写成 `$ref` 的兄弟键，而所有生成器都会忽略它 →
  `openapi_ext::hoist_nullable_refs` 事后把它提到组件上。

### 参数与宏

- `WebSocketUpgrade` 不是 `ParameterProvider`，`#[api]` 生成的
  `<WebSocketUpgrade as ParameterProvider>::generate(..)` 直接编译失败——websocket 路由
  根本没法标注（`gotcha_macro-0.4.1/src/route.rs:88`）→ 三个 socket 路由
  （`crates/droppen-server/src/api/mod.rs`、`crates/droppen-drive/src/feed/global.rs`、`crates/droppen-workbench/src/terminals/routes.rs`）都不标注、不进文档，与
  TypeScript 服务端的选择一致。SSE 同理：`crates/droppen-drive/src/chats/mod.rs` 的 `POST
  /api/api-chats/{id}/message` 也留在文档外。
- 元组 `Path` 抽取器到 0.5 已覆盖十六段（`gotcha_core-0.5.0/src/parameter.rs:257-272`），
  但元组元素只能用类型自己的 doc 当参数描述，字段的 doc 进不了文档；三段以上路径的
  参数描述写在字段上（`crates/droppen-sessions/src/sidecars.rs` 的 `AgentPath`、
  `crates/droppen-drive/src/routes.rs` 的 `QueuePath` 等）→ 仍用结构体。

### 路由组装

- `GotchaRouter::nest` 拼接时多一个斜杠，会把路径记成 `/api//sessions`
  （`gotcha-0.4.1/src/router.rs:161`）→ 所有路径都写成扁平的全路径。
- `GotchaRouter` 只有整体 `layer` / `route_layer`；只作用于单个路由的层得挂在该路由的
  method router 上（`gotcha-0.5.0/src/routing.rs:88`）→ `crates/droppen-http/src/origin.rs` 要管所有 `/api/*`，
  仍铺满全局，再在守卫第一行自己判断 `/api/` 前缀；各上传路由的体积上限则各自挂在自己的
  method router 上。
- 没有自己的静态文件支持，也没有 `nest_service`，只有 `fallback_service`
  （`gotcha-0.4.1/src/router.rs:236`）→ `crates/droppen-server/src/static_files.rs` 用一个 tower `Service` 占住
  fallback。
- 组合点因此只剩 `fallback_service` 与 `layer` 两个，而 fallback 已经被 SPA 占了；同时
  `routes` 在 state 存在之前就被调用，需要 state 的服务没法在那里注册 → `crates/droppen-workbench/src/apps/embed.rs`
  的反向代理改在 builder 的 `finish_router` 里组合：那时 state 已就绪、文档端点已挂好，
  这个 service 重新接管 fallback，把非 `/embed` 的请求转交给它包着的 SPA service。

### spec 获取

- `GotchaRouter::into_openapi` 消费 router 直接给出完整文档，走的是和文档端点同一条生
  成/变换管线，不需要 HTTP，也不再需要实例或登录守卫 → `crates/droppen-server/src/export.rs` 不再起服务再
  `GET /openapi.json`。

### 生命周期

- gotcha 0.5 有了停机流程（`bind`/`run` 的 `shutdown_signal`、`on_shutdown`、
  `http_shutdown_timeout`），0.5.2 起也能用 `connect_info(true)` 带上登录守卫、桌面 app
  窗口判定与 Peer 限流要的 peer 地址。但 `on_shutdown` 在 drain 之后才跑，drain 还会等已升级
  的连接——embed 代理转发的 websocket 不看取消信号，会把 drain 拖到时限；而桌面端在
  `SIGTERM` 之后 5 秒就发 `SIGKILL`（`desktop/src-tauri/src/shell.rs` 的 `STOP_GRACE`）。
  另外 `bind` 只收 IP，还会把 `config.server` 改写成绑定到的地址，而 Host 守卫读的正是它
  → `crates/droppen-server/src/app.rs` 仍然自己 bind，并用 `axum::serve(...into_make_service_with_connect_info...)`
  serve；`crates/droppen-server/src/shutdown.rs` 在收到信号时先跑 `Cleanups`，drain 连同收尾限时 5 秒。

### 配置

- `ConfigBuilder` 没有「插在配置文件与 `APP_*` 之间」的公开源位：`defaults` 永远压在文件之下，
  `env` 永远在最后，而托管平台通用的 `PORT` / `HOST` 必须夹在中间 → `crates/droppen-http/src/config.rs` 取出 builder
  的 `ConfigState`，把它们作为一个 `Defaults` 源插到 `APP_*` 之前，再用
  `ConfigBuilder::from_state()` 重建，于是它们和其他源一起合并、强转、做 `${VAR}` 替换，
  `APP_SERVER__HOST` / `APP_SERVER__PORT`（任意大小写拼法）照旧压过它们。

### 错误

- `GotchaError` 把一切失败渲染成裸 `500` + 文本 body，既不携带状态码，也不是 web 客户端读
  的 `{ "error": string }`（`gotcha-0.4.1/src/error.rs:57`）→ `crates/droppen-http/src/error.rs` 自带
  `ApiError`（状态码 + JSON body）。

### 非 gotcha、但同源的几处

- axum 的抽取器拒绝请求时返回 `text/plain` 与飘忽的状态码（`422` / `415` / `400`），而
  `@hono/zod-validator` 一律 `c.json(result, 400)` → `crates/droppen-http/src/extract.rs` 用
  `ApiJson` / `ApiPath` / `ApiQuery` 包一层，并转发 `ParameterProvider`，OpenAPI 贡献不变。
- serde 的 `missing_field` 会让一个朴素的 `Nullable` 字段悄悄变成可缺省 → `openapi_ext` 加
  了 `deserialize_with`，缺 key 直接报错。
- `rust-embed` 的 derive 在目录缺失时直接让构建失败 → `crates/droppen-server/build.rs` 判断 `web/dist` 是否存在，
  以 `web_dist_missing` cfg 的形式交给 crate 选择占位实现。

`crates/droppen-server/tests/integration/probe.rs` 里有一条测试专门守住文档与声明的一致性：断言
`GET /api/sessions/{source}/{id}` 由 `errors(..)` 声明的 `404` 在、派生出的 `default` 不在，
并把线上文档与 `openapi/openapi.json` 逐值比对。升级 gotcha 后先看它。
