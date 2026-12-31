# Droppen

[English](../README.md) | [简体中文](../README.zh-CN.md)

Droppen —— 远程浏览与管理本机的 Claude Code / Codex 会话。

> Droppen 原名 remote-hand。产品改了名，有些内部名字没改：可执行文件 `remote-hand-server`（`droppen` 是同一个程序的另一个名字）、数据目录 `~/.local/share/remote-hand` 与 `~/.config/remote-hand`、`APP_*` 环境变量都照旧，下文的命令请原样输入。这两个目录名是兼容面：每套安装、launchd job / systemd 服务单元和更早的版本都按这些绝对路径找数据，改名会把同一台机器上的数据分成两份。服务端自己的环境变量已改叫 `DROPPEN_*`；原来的 `RH_*` / `REMOTE_HAND_*` **从 v0.2.135 起不再生效**：请改用同值的 `DROPPEN_*` 名字。

## 功能

- **插件**：Droppen 的核心不带任何插件；插件按实例安装，装好后默认开启（配置 `[plugins] enable/disable` 可强制），由该实例自己的服务器提供给它的页面（桌面应用窗口、服务器自己的浏览器页面），droppen.app 上不出现。每个插件另有一个「在 droppen.app 上显示」开关，默认关，只能在本机打开（`plugin cloud <id> on|off`）；droppen.app 显示插件的部分还没做，见 [droppen.app 上的插件](plugins/cloud.md)。在「设置 › 插件」里可从 `.tgz` 文件安装、卸载或开关；页面在 `/p/<插件 id>/`，数据在插件自己的文档存储 `instances/<实例>/plugins/<id>/store.db`。SDK 是 `packages/plugin-sdk`（`@droppen/plugin-sdk`）与 `crates/droppen-plugin-sdk`，MIT OR Apache-2.0。见 [运行时插件](plugins/runtime.md)、[文档存储协议](plugins/storage-protocol.md)。

- **会话置顶**：列表右键菜单或会话详情标题栏可置顶／取消置顶。置顶会话显示在整个列表最上方（目录分组之前），仍遵守搜索与来源筛选，置顶项内部沿用原列表顺序。状态保存在实例自己的数据库，通过实时 feed 同步到手机和电脑；不修改 CLI 的会话文件。

- **Agent 名称**：运行中的 Claude Code CLI 会在它的 config root 里登记自己（`<root>/sessions/<pid>.json`），其中的 `name`（如 `droppen-e1`）就是别的 agent 会话用 `ListAgents` / `SendMessage` 给它发消息时用的名字；会话 ID 不是这个地址。会话详情标题栏第二行用一个 `@` 小标签显示它，点一下复制（tooltip 说明用途）；列表右键菜单有「复制 agent 名称」。只在那个 CLI 还活着时出现：pid 还在；macOS 上还要求那个 pid 上的进程不晚于登记里的 `startedAt` 启动（内核在 fork 时记下的启动时间不随改时钟变，借此认出 pid 被别的进程复用后留下的残留文件）。Linux 上只看 pid 是否还在：那里能换算出的启动时间会随时钟跳变（虚拟机恢复、NTP 首次校时）整体移动，拿它判断会把活着的 CLI 当成已退出。`startedAt` 不像毫秒时间戳（早于 2001 年）时同样只看 pid。离线时显示的副本不带名字。每次列表和详情都现读、不缓存：名字是 CLI 启动时自己取的，Droppen 重启常驻进程后会换一个，界面几秒内跟着变。读的是本机登录态（`~/.claude`）和本实例的 root；账号自己的目录（`accounts/<id>/claude`）只跑额度与模型探针，不是会话。`ListAgents` 在重名时附带的 `[ref]` 不在登记文件里，这里也没有。Codex、ACP 会话没有这个名字。API：会话摘要的可选字段 `agentName`。

- **连接日志**（droppen.app）：这个浏览器到各设备的连接做了什么，逐条事件记在页面内存里（最近 2000 条事件，请求与 websocket 另记最近 2000 条，采样与探测另记最近 7200 条，都不超过 30 分钟），弱网下断线、重连时可以整份发给别人分析。从顶栏右侧的连接日志图标（宽度 ≥ 640px）、实时连接时路径指示卡片里的「连接日志…」，或「我的设备 › 这台设备 › 连接日志」打开；默认只看事件（不含每秒的采样与探测），也可以看全部，或只看问题（警告与错误）。记的有：云端与中继 websocket 的连接、关闭（关闭码、原因、由谁关：`by=socket` 是对端或网络，`by=page` 是本页自己的计时器）、重连与退避；中继的测速、候选与选择、票据；每个设备通道的尝试、握手、打开与关闭（`rule` 说明本页按哪条规则关的，如 `relay_silent`；`by=link` 是下面的连接断了）；直连（WebRTC）的尝试、建立、失败、断开与重试；每个探测的发出与应答（`probe.answer` 是实测往返；云端/中继路径上一个探测过了一个探测间隔还没回答时记一次 `probe.late`，带它的年龄和这条路径多久没收到东西，不当作往返）；中继路径的判定（`relayPathGone`：最老的探测满 10 秒且路径也满 10 秒什么都没收到才算断了）两种结果都记：断了是 `timeout`（`decision=gone`），慢但留着是 `path.slow`（`decision=kept`），都带 `relayProbeAgeMs` 与 `relayQuietMs`；每个触发的计时器（`timeout`：哪个常量、过了多久、在哪个对象上；直连的两个期限还带上这次的期限是怎么算出来的：`limitMs` 实际期限、`floorMs` 下限、`loadMs` 负载加的时长、`aheadBytes` 排在前面的字节、`rateBytesPerSec` 按多快算的（`rateMeasured=false` 表示还没测到、按假定值算）、未确认字节、往返，以及算进去的是哪一路的大块数据）；设备代理在页面之后才说它也放下了直连时记 `path.peerDown`，带它的原因（例如 DataChannel 先被它关掉时，它的 `timeout`）；页面计时器被挂起（后台标签页）；连接条的每次状态变化；页面在设备与离线副本之间的切换与之后的重新拉取；连接期间每秒一次的流量采样（收发字节、websocket 与 DataChannel 的 `bufferedAmount`、在途与未确认字节、排队字节、页面计时器的延迟；什么都没动的秒不记，每 15 秒仍记一条）；经通道的每个请求（方法、路由模板、状态、首字节与总耗时、大小、错误）与 websocket；对云端 HTTP API 的每个请求（`hub.req`：方法、路由模板、状态；`ttfbMs` 是到响应头的时间，不是到响应体收完，`declaredBytes` 是响应声明的 `Content-Length`，不是实际收到的字节，浏览器缓存给的也照记）；离线副本从云端下载检查点页的开始、至多每 10 秒一次的进度和结束（`stream.checkpoint`／`stream.progress`／`stream.done`：哪类副本、多少页、前台 `fg` 还是后台 `bg`、为什么下载——`gone` 是本机的位置已被压缩掉，`fresh` 是本机还没有，`behind` 是落后了——以及实际收到的字节、耗时，完成、失败还是取消）；下载队列为实时请求让路的暂停与恢复（`pages.pause`／`pages.resume`，`cause=live` 或 `opened`）和按网络定的并发（`pages.limits`）；设备通道没能为某个请求开出流（请求头太大或流已用满，`pipe.refused`，请求以 4499 失败，和通道断开的 4502 分开）；网络类型与带宽、在线/离线、页面可见性。「复制」得到当前视图最新的部分（最多 60,000 个字符，放得进 issue 或聊天），带页头（网页构建、设备代理版本、浏览器、网络、此刻的连接状态和隐私说明），「下载」把整份存成 `.txt`，「清除」清空。页面关闭或刷新时，最近的日志存进 `sessionStorage`（≤ 256 KB），刷新后的页面接着显示，单独标出。只在浏览器里记，不发给任何服务器。隐私：不记令牌、密钥、票据、cookie、会话或消息内容、文件名与路径、设备与账户名称、IP 地址与主机名、SDP 与 ICE 候选、完整 URL。原因、错误这类自由文字只在是 Droppen 自己的话（一张白名单）时才记，云端、中继、设备代理或浏览器给的文字一律记成 `<withheld>` 加长度，错误另记类名与代码；路由只记模板（`/api/sessions/{source}/{id}/history?before=1200&fp`），查询参数只留 API 列出的键名和位置、数量类数值；设备 ID 记成加了本浏览器随机盐的 6 位哈希（`#3fa9c1`，不分大小写，别的浏览器算出来不同），账户、这台设备和各设备的 ID 出现在任何文字里都换成哈希；其余字段再统一去掉 URL、路径、文件名、主机名、IP、邮箱和像令牌的串。

- **离线副本的下载给实时连接让路**（droppen.app）：设备的离线副本在云端被重建或压缩后，这个浏览器要把一个会话的检查点页（每页约 60 KB）整个重新下载一遍，加起来可能是几十 MiB。这些页现在走整个页面共用的一条下载队列：有人正在看、本机却还没有副本的走前台，排在最前、不暂停：设备不在线、页面显示它的副本时，页面上正显示的会话——主视图里的，以及分屏里旁边那格的（读者等了一阵放弃了也照样，直到副本到了或离开这个会话）——以及这台设备还一份都没有的会话列表和设备状态；离开这个设备（不在视图里、也没有分屏用着它）、或它恢复在线（内容直接来自设备）就回到后台。其余的——常驻的最近几个会话、其他设备的列表和状态——走后台。弱网（浏览器报 `saveData`、3g 或更慢、下行不到 5 Mbps 或往返 ≥ 250 ms；浏览器不报网络信息时按实测吞吐判断，测够之前按弱网算）下后台一次只下 1 页、前台 2 页，其余情况各 4 页。任一设备通道上有请求在途时、请求结束后 2 秒内、通道刚打开的 10 秒内，后台不开始新的页（已经在下的照常下完）；一直不得空时每 15 秒仍放一页过去，副本总会下完。后台页以低优先级（`priority: low`）请求。一页 30 秒什么都没收到（不是慢，多半是连接已经断了；标签页在后台被冻结的那段不算）就放弃这页，这次下载算失败，按原有的退避重来，不会一直占着弱网下唯一的后台名额。各段时长按单调时钟算，系统时间往回调也不受影响。会话不再被跟随（切走、关掉）时，它还没下的页不再下载，在途的中止；一页失败时这次下载的其余页同样取消，等在途的都停了才重新开始。

- **子代理树**（默认关闭，在「设置 → 偏好」里打开「子代理树」；关闭时服务端根本不去查找子代理，列表和以前完全一样）：会话委派出去的子代理挂在它那一行下面，不单独占一行、不算进会话数和未读数，也不推通知。标题前的箭头展开 / 收起（默认收起；第二行的「🤖 N」是子代理总数，收起时把里面有在跑的、在问你的、未读的也标在这里），展开后是一棵树：子代理用 `├` / `└` 连接线挂在父会话的主干上，子代理自己再委派的也一层层缩进、各自有箭头；展开状态按设备记在浏览器里，刷新和重连后还在。每个子代理一行：状态（运行中、在问你、完成 ✓、失败 ✗）、名称、角色、未读方块和最近活动时间。关系只取 CLI 自己记下的父子信息：Claude Code 的 `<session>/subagents/agent-*.meta.json`（`parentAgentId` 给出嵌套），codex 的 `state_5.sqlite` 里的 `thread_spawn_edges`（名称用 `agent_nickname`，角色用 `agent_role`）；codex 的 guardian 审查线程没有委派边，不显示。fork 出来的会话、续接的会话都不是子代理，照旧是独立的会话行。点开 codex 子代理就是打开那个线程（只读，标题栏「子代理，来自 …」回到父线程）；点开 Claude 子代理进 `/sessions/claude/<id>/agents/<agentId>`，标题栏的返回和「子代理，来自 …」回到委派它的会话或上一层子代理。已读：子代理写完之后它自己或任何一层上级被打开过就算读过（Claude 子代理的已读记在 `POST /api/sessions/{source}/{id}/agents/{agentId}/seen`）。
- **Sessions**：支持来源过滤、标题 / 路径搜索、单个会话重命名（列表右键或详情页右上角）；transcript 归一化渲染（user / agent / thinking / tool call / tool result，工具明细可折叠）。可直接在网页里发消息驱动 agent。列表行、文件夹标题、分屏窗格边框、屏幕图标和浏览器标签页都会标出哪些会话在工作（含本轮已运行时长）、排队、后台运行或在问你（agent 用 `AskUserQuestion` 提问、还没人回答时才算；一轮正常结束的会话不算，只看未读数；codex 不会进入这个状态），以及每个会话有几条未读的 agent 消息（服务端计数，上限 99+）。打开会话、切回这个标签页 / 应用、聚焦分屏窗格或点开关于它的通知时若有未读，会出现「↑ N 条未读 · 跳到第一条」按钮：这次进入时发出的已读上报会带回它覆盖掉的**上一次**已读时间（`POST …/seen` 的 `previousReadAt`），按它找到第一条未读的 agent 消息（`GET …/first-unread?after=`，扫整份 transcript，超过 99 条也照样找到最早那条、数字是准确的），必要时自动加载更早的历史并高亮它；跳转中显示进度、可以停止，到不了会提示；点过、自己滚到那条或滚过它之后按钮消失。
  - **归属（owned / external）**：一个 server 的会话列表 = **它自己创建的会话**。主要看目录：账号会话落在本实例私有的 config root（`~/.local/share/remote-hand/instances/<name>/claude`）即为 owned。目录答不上来的两种情况靠**归属登记**（`instances/<name>/owned-sessions.json`，创建时写入）：codex（只有一个 `~/.codex`，没法隔离），以及**用本机登录态新建的 claude 会话**（`accountId: null`、或没设默认账号的 instant chat——它本来就该写进你自己的 `~/.claude`）。其余 `~/.claude` 里的会话（你在终端里自己跑的、另一个 Droppen 服务端建的）一律是 external。
  - 登记只决定**谁能续写**，不改变**用哪个登录态续写**：登记为 owned 的本机会话 resume 时依旧不带 `CLAUDE_CONFIG_DIR`，用的还是你自己的 `~/.claude`。登记是每实例的，所以实例 B 只会在 external 里看到 A 用本机登录态建的会话。
  - External 会话**可读不可驱动**：详情、transcript、websocket 全部照常，发消息、改名、归档都返回 `409 {"error":"external_session"}`（带 `hint`）。要继续这样的会话，回到启动它的地方（终端里的 `claude --resume`、另一个实例）。早期版本有「接管已有会话」（adopt，把 transcript 复制进本实例的 root），现已移除；当时接管过的会话就是本实例 root 里的普通会话，照常列出、打开、发消息、续写和归档。
  - 给一个本机登录态的会话**绑账号**会返回 `409 local_session_cannot_use_account`（带 `hint`）：账号 spawn 必须跑在本实例的 root 下，而把 transcript 搬过去会分叉对话。要换账号，用**「换个账号继续」**（`POST /api/sessions/claude/{id}/continue`，`{accountId}`）：把这段对话复制进本实例 root、换一个**新的会话 id**（每行的 `sessionId` 改成新 id，其余原样），绑定到该账号，下一条消息就在那个账号上 `--resume` 接着聊；原会话和 `~/.claude` 里的原文件一个字节都不动。只限本实例自己用本机登录态建的会话（external 返回 `409 external_session`，已在本实例 root 的返回 `409 session_not_on_local_login`）。会话头部的「本地」徽章和发送失败提示里都有这个入口。
  - **本机登录态的状态**：`GET /api/accounts` 带 `local.claude` / `local.codex`（`state: signed_in | signed_out | unknown` 和本机登录的 `rest`）。证据按时间取最新：本机登录上某轮因凭据被拒（`auth` 休息）、或 `/usage` 探针答「未登录」算 `signed_out`；之后只要本机登录又读到一次额度窗口（重新 `/login` 后跑一轮）就回到 `signed_in`，不需要手动清除。Codex 没有额度读数可用，改为本机登录上有一轮成功跑完就结束它的 `auth` 休息——有顶替账号时没指定账号的启动不会跑在本机登录上，所以 `codex login` 之后要在本地登录上跑一次聊天或会话，才会切回来。没指定账号的启动（新建会话、即时聊天、定时任务）都走服务端同一条规则（`accounts::rotation::start_for`）：有默认账号用默认账号（Claude 的默认账号在休息或快用完时照旧换到池里另一个账号）；在设置里**选了**「本地登录」作默认（`PUT /api/accounts/default` 传 `null`，记为一个选择，`local.<cli>.isDefault`）就一直用本地登录，哪怕它未登录；选「自动」（`automatic: true`，清除默认，新装时就是这样）时用本机登录，但本机登录是 `signed_out` 时改用**参与自动轮换**、没在休息的账号（Claude 按所请求模型的系列判断休息范围；有最近额度读数的按余量最多的优先，没有读数的按列表顺序）——不在轮换池里的账号（env 网关、API key，以及默认不进池的 Codex 账号）不会被拿来顶替；池里没有空闲账号时仍是本机登录，第一轮会报凭据错误并说明怎么重新登录。换到顶替账号时服务端日志会记一行 from/to/reason。`GET /api/accounts/start?provider=&model=` 返回这条规则此刻的答案（`accountId`、`reason`），新建会话、即时聊天和定时任务表单显示的就是它；没存过模型时 composer 的默认模型是该账号列表的第一个，而模型的系列又可能决定账号，所以这时用 `chooseModel=true` 让服务端把账号和模型一起选（按启动顺序逐个账号、在它自己的列表里找第一个按规则会落回它本身的模型），返回的 `model` 就是要发的模型；页面不指定账号、发这个模型，服务端按同一条规则放回同一个账号，画面上的账号和模型与实际运行的一致。找不到这样的组合时 `placed: false`，页面就直接指定该账号。答案到达之前，没指定账号的启动会等它（新建会话先挂起、即时聊天先禁用发送），按下发送时还会再问一次，答案变了就先显示新的再发；最多再问 3 次、最多等 8 秒，之后不指定账号直接发出，由服务端在启动时放置。等待期间切换 CLI（或设备）会取消这次发送。服务端为 `chooseModel` 询问各账号的模型列表时一次最多并发 3 个，找到合适的组合就不再继续问。新建会话和即时聊天里本机登录仍可手动选（`POST /api/chats/new` 也接受 `accountId`，`null` 即本机登录），显示为「本地登录（未登录）」并提示在这台设备的终端运行 `claude` 再 `/login`；定时任务表单会写明这期间它跑在哪个账号上，没有可顶替的账号时也会说明。设置页里没选默认、本机登录又未登录时，本地登录那一项不再显示为已选，并说明此刻没指定账号的新会话会在哪个账号上启动。另外，本实例 root 里没绑账号的会话（用的是 root 自己的登录）撞到的限额不再记在 `local:claude` 名下，免得把你自己的 `~/.claude` 误判成未登录。
  - `GET /api/sessions` 的 `scope=owned|external|all` 选择看哪一半，**默认 `owned`**；全局 feed 仍是一条流，每行自带 `scope`。
  - **worktree 分组**：每行带 `repoKey`（该 cwd 的 `git rev-parse --git-common-dir` 规范化路径），同一个仓库的多个 worktree 共享一个 key，客户端可以把它们收进一个标题下；不在 git 里则为 `null`。纯展示用，不影响任何 server 能看见什么。新建会话的目录候选（`recent-cwds`）按 `repoKey` 去重，每个仓库只留最近开工的那个 worktree。已经不在磁盘上的目录（合并后删掉的 worktree、被清理掉的临时仓库）由 `GET /api/sessions/gone-cwds` 列出（结果保留 30 秒，期间的请求共用同一次检查；`stat` 不确定或超时时算还在，上一次还没返回的目录不重复 `stat`），新建会话页不再把它们列为候选；它们的会话照常留在列表里。系统临时目录下的目录（`TMPDIR`、`/tmp`、`/var/tmp`，macOS 上还有 `/var/folders`，各按原名和解析后的路径，见 `/api/settings` 的 `tempDirs`；包含 home 的那个不算）即使还在也不列为候选：那是 harness 为一次任务建、用完就删的地方。
  - **附件**：支持上传**任意类型**文件（点纸夹图标或直接粘贴）——图片显示缩略图，其他文件（md / csv 等）显示为可下载的文件卡片；Claude 用 Read 工具读取，Codex 图片走 App Server 的 `localImage`、其余在 prompt 中给出路径。
  - **Codex App Server**：每个受管会话持有常驻 `codex app-server`，通过原生 `turn/start`、`turn/steer`、`turn/interrupt` 驱动。忙时消息进入服务器持久队列，⚡ 将消息递送到当前回合，不再以终止进程模拟 steer。服务器重启后通过 session shim 重连原进程并回放确认；旧版 `codex exec` 会运行至结束，下一次发送才迁移。未获确认的递送不会自动重发；CLI 异常退出后保留队列，需查看 transcript 后再撤回或重发。使用当前 Codex CLI（已验证 0.153.4）；App Server 仍是上游持续演进的接口。
  - **ACP agent**：新建会话时可以选任何一个已配置的 ACP agent——只要在 stdio 上说 [Agent Client Protocol](https://agentclientprotocol.com)（JSON-RPC）的程序都行，可以同时配置多个。「设置 → 智能体与账号 → ACP」里每个 agent 一张卡片：添加时可以从内置预设（[`crates/droppen-provider-acp/src/acp-agents.json`](../crates/droppen-provider-acp/src/acp-agents.json)，只描述 id、名称、命令行和说明，添加之前不会运行）里选一个已知的 agent，也可以填任意 agent 的命令；每个 agent 有自己的 id（小写字母、数字和 `-`）、显示名称、可执行文件、参数和额外环境变量（`GET /api/acp/agents`、`PUT`/`DELETE /api/acp/agents/{id}`，某个回合还在运行、或有消息在等它的回合时，删除会被拒绝（409）；变量只回显名字、不回显值，填写新的内容会整体替换，`PATH`、`LD_PRELOAD` 等与账号环境块相同的变量被拒绝；从远程设备修改需要管理员权限）。「检查」（`POST /api/acp/agents/{id}/check`）用它的环境变量启动它（在它自己的进程组里：不论是自己退出、超时还是请求被取消，它启动的进程都随它一起结束）、发送 `initialize`、读出它声明的名称、版本和能力，然后停掉，不会向模型发任何东西；结果（可用、找不到命令或启动失败，附带 stderr 的末尾和它查找的 PATH，变量的值会被去掉；这段原文只发给能管理这台电脑的设备）记在 agent 上，命令行或环境变量改动后作废；检查失败的 agent 在新建会话时仍可选，但会以红字提示。agent 的图标按 id 取 `web/src/features/sessions/presets/icons/<id>.svg`，没有则用通用图标。每个会话记下它运行的 agent（会话行的 `acpAgent`），重新打开和继续时总是用这个 agent，不受之后改了哪个 agent 的影响；改了这个 agent 的命令行、参数或环境变量（或删除后重新添加同一 id）时，会话的下一条消息以新配置启动它：空闲的进程立即结束，正在运行的在当前回合和改动时已排队的消息完成后结束，这期间再发给这个会话的消息会被拒绝（409），等这一回合结束后再发；会话 id 由 Droppen 自己生成（agent 给的 id 记在 transcript 头部的 `agentSessionId`，与 agent 通信时用它），所以两个 agent 给出相同的 id 也不会冲突。移除一个 agent 不会删除它的会话：会话仍在列表里、可以查看和归档，但不能继续，直到再次添加同一 id 的 agent。每个会话一个 agent 进程：新会话用 `session/new`，重新打开用 `session/load`；忙时消息在服务端排队，回合结束后依次发送，⏹ 发送 `session/cancel`。agent 可以在 ACP 回合里通过客户端运行 shell 和读写文件（`terminal/*`、`fs/*`），Droppen 以运行 agent 的同一用户在本机执行，每个终端是独立进程组，会话进程退出时一并结束；`session/request_permission` 转给用户在任一已连接的设备上允许或拒绝。transcript 由 Droppen 自己写在实例目录的 `acp-sessions/<agent id>/<会话 id>.jsonl`（流式文字、思考、工具调用与结果、上下文用量），会话视图读的就是它；这份 transcript 丢失时，重新打开会用 agent 自己 `session/load` 回放的历史补上。模型和推理强度可以在输入框里选：列表是该 agent 自己通过 ACP 配置项公布的（类别 `model` 和 `thought_level`），`GET /api/models?source=acp&acpAgent=<id>` 第一次被问到时，在临时目录里开一个会话读出选项再用 `session/close` 关掉，结果按 agent 缓存，该 agent 的设置改动后重新读取；发送时与会话当前值不同的选择会先用 `session/set_config_option` 下发再开始回合，agent 没有公布的值直接拒绝，会话实际在用的模型和强度记在 transcript 的 `config` 记录里。权限和账号由 agent 自己的配置决定，请求里带了会被拒绝。协议客户端（`crates/droppen-provider-acp/src/`：连接、客户端方法、驱动；消息类型在 `crates/droppen-provider-acp/src/protocol.rs`）与具体 agent 无关，代码里没有内置任何特定 agent。没有使用官方 Rust SDK `agent-client-protocol`：它会给整个构建打开 `serde_json` 的 `preserve_order`，改变 Droppen 所有 JSON 的字段顺序。第一版的限制：只列出由本实例创建的会话（不发现在 Zed 等其他客户端开的会话）；agent 是本服务进程的子进程，不经 session shim、不写 journal，服务重启会中断进行中的回合（已输出的内容保留），排队的消息不会自动重跑，下次启动时在对话里说明是哪几条（最多列前 5 条，其余给条数；Antigravity 同理），下一条消息重新 `session/load`；空闲后按设置页「空闲进程退出」（默认 60 秒）退出，它启动的进程一并结束；切换模型或推理强度 60 秒内没有回应时，这条消息失败，agent 进程被当作已退出；不支持 steer、定时任务和即时聊天。
  - **Antigravity**：忙时消息在服务端排队，回合结束后依次发送。`agy` 1.6.7 起可以把排队的消息送进当前回合（`send_message` 的 `delivery: "steer"`，或 `POST /api/sessions/agy/{id}/queue/{qid}/steer`）：agy 做完手上这一步就读到它，正在跑的命令不受影响；送进去的消息不能再撤回，也不会重发。以下情况不送，消息留在队列里等下一回合：`agy` 版本更早，正在等你批准权限，回合正在停止，或者消息要换账号、模型、推理强度、权限模式。送进去的消息还没被读到、当前回合就出错停下时，agy 会停着不动；约 10 秒后 Droppen 把排在最前的消息送进去，没有排队的消息就让它继续（对话里有一条说明）。
  - **额外 MCP 服务器（ACP）**：每个实例可以配置额外的 MCP 服务器（`GET /api/mcp-servers`、`PUT`/`DELETE /api/mcp-servers/{id}`，`http` 带请求头，或 `stdio` 带环境变量，`POST /api/mcp-servers/{id}/check` 检查连通性）。ACP 会话启动时，Droppen 经本机回环代理（`/api/mcp-proxy/{id}`）和 `droppen mcp-bridge` 把它们交给 agent；`stdio` 服务器由 Droppen 自己启动并托管，在 home 目录下运行：每个服务器给每个 agent 进程起一个（bridge 重启时可能短暂有两个；一个服务器超过 16 个或总数超过 64 个时直接拒绝，不排队）。托管进程在这些情况下结束：空闲 10 分钟；会话归档；服务器被删除、停用或改成 `http`；命令、参数、环境变量或超时改了。agent 进程退出后，最多约 30 秒内结束。只改名字不会结束它。它的环境变量只在这个托管进程里。请求头、环境变量等凭据只由 Droppen 保存和使用，不进 agent 的环境、`session/new` 或命令行；agent 拿到的是绑定这次会话进程的令牌，进程结束即失效，agent 可能把它存进自己的会话记录。防护范围见「安全边界」。
  - **幂等发送**：每条消息在创建时生成一个 `clientMessageId`（UUID），和消息一起存在本机待发队列里，每次重试都带同一个 id；服务端在入队**之前**按 id 占位（本实例 `state.db` 的 `client_messages`，保留 7 天），重复的 id 只回放第一次的结果（`duplicate: true`）、不再入队，`/api/sessions/new` 重试拿到的是同一个会话；被 4xx 拒绝的尝试不记录。每条外发消息标四种状态：**已保存**（只在本机，还没发出）、**已收下**（服务端已收下，在它的队列里等）、**已执行**（已交给 agent）、**未知**（发出去了但没收到回应）。网络错误、超时或认不出的 5xx 一律记为未知，**不会被自动重发**，它后面的消息也先不发；恢复连接后客户端用 `GET /api/sessions/{source}/{id}/receipts?ids=` 问服务端：收到过就采用服务端的状态，从没见过就标「未送达，可安全重发」，一键重发沿用同一个 id。会话 `state` 帧和 `SessionDetail` 带最近两小时（最多 100 条）的 `receipts`。claude 与 codex 都支持。
  - **agent 提问（`AskUserQuestion`）**：受管的 claude 会话现在能真正向你提问并等你回答。常驻进程带 `--permission-prompt-tool stdio` 启动，模型调用 `AskUserQuestion` 时 CLI 把它作为 `control_request` 发给服务端、整轮停住等答案（没有超时）；服务端把问题记进本实例 `state.db` 的 `session_questions`（按 CLI 的 `request_id`），会话行与窗格立刻标成「在问你」（即使这一轮仍在 working），并推一条通知（每个问题只推一次，Bark 走 time-sensitive）。transcript 里的问题卡片变成可交互：单选点一下就提交，多选勾完再提交，每题都能填「其他」自由文本，也可以「让 agent 自己决定」（告诉它你不回答、按它的判断继续）。卡片里勾的、在「其他」里打的字存在这个浏览器里（按设备、会话和这一次提问分开存），切走、刷新后回来还在。哪个页面把回答或「让 agent 自己决定」发出去，那个页面收到设备的确认就把它删掉；除此之外，卡片显示已结束、回答被拒、别的页面都不会删它。没发出去的、发了没等到确认的、在别处回答了的，从最后一次改动起 7 天后，在下一次打开页面时清掉。同一个提问被重新问一次（新的一次提问）时，卡片从空白开始，不带上一次打的字。两个页面改同一张卡片时以最后一次改动为准，页面之间不实时同步；读不出来的草稿（比如更新的版本写的）不恢复，也不清掉。回答是对数据库的一次 compare-and-set（`pending → answered`），**先**落库再写进 CLI 的 stdin，所以两台设备同时回答时后到的一方拿到 `409 question_settled`，卡片显示谁、何时已回答。问题挂着时输入框的发送会**停住**（还能打字，草稿保留），提示「先回答上面的问题」，直到卡片里答完、拒答或问题结束；问题记录一到就停，卡片还没画进 transcript 时也一样，免得之前打好的一句话被当成答案。只有不带 `tool_use` id、永远画不成卡片的问题记录不停：这时在输入框里发的消息会**直接作为这道题的回答**（`response` 自由文本）送进去，而不是排在被卡住的那一轮后面；输入框上方会写明这一点。接口：`POST /api/sessions/{source}/{id}/questions/{requestId}/answer`（`{answers: {题目原文: 字符串 | 字符串数组}, notes?, response?}`，多选数组由服务端用 `", "` 拼接、`questions` 原样回传给 CLI）、`…/dismiss`、`GET …/questions`；会话 `state` 帧和 `SessionDetail` 都带 `questions`。问题挂着期间：卡顿看门狗、「transcript 说已结束」的幽灵轮次判定、空闲退役、设置变更重启和提前换号都会让路；点停止会把问题标成已取消。进程没了（崩溃、换号重启、空闲退役……）问题就**过期**——`--resume` 不会再问一遍——但仍可回答，答案会作为一条普通消息（「Answer to your question "…": …」）发给会话。服务端重启不影响：进程在 session shim 后面活着，重启后回放 stdout 重建挂着的问题（库里已答、但答案还没写进 stdin 的，会把存下的答案再写一遍，CLI 会忽略重复的 `request_id`）。已在跑的常驻进程不会为此被强制重启，等它下一次因为别的原因重启（换设置、换号、崩溃、空闲退役）时才带上新参数。codex 不受影响（它以 `approvalPolicy: never` 运行，不会提问）。
  - **下载按钮**：agent 回复里提到的、真实存在于 `$HOME` 内的文件，会在消息底部生成一键下载卡片，省去去文件列表里翻找。
  - **断线续传**：会话 websocket 断线重连时不再整页重发。每个 transcript 帧都带 `endIndex` 和 `prefixFp`（服务器对前 `endIndex - 3` 条的指纹），客户端重连时带上 `?since=<endIndex>&fp=<prefixFp>`；指纹仍然对得上、落后不超过 2000 条（且不超过 4 MiB）就只补一个从 `since - 3` 开始的 `delta`（末尾 3 条重发，覆盖事后被改写的条目），已加载的更早历史和滚动位置都保留，否则才回到整页 `snapshot`。判断只依赖文件本身，服务器重启后照样能续。实测 1000 条的会话：重连从约 108 KB 降到约 3 KB（无新内容）/ 7 KB（8 条新内容）。「加载更早」也改为只校验 `before` 之前的前缀，会话在增长时不再失败。
  - **思考计数（只追加的 transcript）**：claude 写完一个块（thinking、正文、工具调用）要等整个 API 响应结束才写进 transcript，思考中更是什么都不写。常驻进程跟着 stdout 的 `system:thinking_tokens` 记下正在进行的 thinking 的 token 数，经会话 websocket 的 `draft` 帧推给页面（约 80 ms 节流，接入时随首帧补发；帧里只有这一个计数块，思考结束就是空帧，codex 会话没有）。输入框上方的状态条把「最近活动」换成「思考中… ~50 tokens」（「28 条消息 · 思考中… ~50 tokens · 7m14s」，计数在固定宽度的槽里右对齐，手机上省掉「tokens」字样），思考结束后「最近活动」从计数最后一次变化算起。transcript 只追加已经写入的条目，不再在最后一条消息下方画临时气泡——那个气泡一轮里反复出现、变高、变矮、消失，整个信息流跟着跳；代价是大文件 `Write` 之前说的那句话要等 transcript 写入才出现。计数不进 transcript 窗口，不算未读、搜不到、不影响断线续传。旧版页面收到新帧只画一行「思考中…」，新版页面收到旧版 agent 带正文和工具调用的帧只读其中的计数。一轮开始和结束也会立即推送 `state` 帧，不再等 2 秒轮询。
  - **弱网下的会话切换**：会话 feed 不再各开一条 websocket，而是挂在页面本来就有的 `/api/events` 上（`?v=2`：先收到 `hello`，再用 `sub`/`unsub`/`resync` 按订阅号收发，帧带 `"sub":N`；`ping`/`pong` 识别看似还开着、其实已断的连接），切到新会话不用再握手、不用再换 ticket；断线重连时所有订阅在一条消息里各自带断点续传。`&z=1` 时 ≥1 KB 的帧以 raw deflate 二进制帧发送（经 tunnel 的 websocket 没有任何压缩），新会话首屏只发最新 100 条，更早的照旧按页加载。最近看过的 8 个会话窗口留在内存里，切回去立即显示、只补差量，其中最近 3 个保持订阅；最近 5 个窗口和会话列表另存一份在本机 IndexedDB，冷启动先画这份副本（标明「正在显示本机保存的副本」）再从它续传，登出时清空。前端：第三方库单独分包，设置、统计、终端按需加载；service worker 预缓存当前版本的启动资源，服务端报告新版本时提前在后台拉好，点「重新加载」不用再等；`index.html` 和图标带 ETag（未变就 304），带 `?v=` 的图标长期缓存。旧页面继续走 `/api/sessions/{source}/{id}/ws`，新页面遇到不认识 `v=2` 的旧服务端会自动退回每会话一条 socket。实测（400 ms RTT、800 kbps）：首次打开一个会话约 5 s → 1.1 s（330 KB → 52 KB）、打开含 3 个会话的分屏 6.6 s → 1.2 s，刷新页面 5.9 s → 1.4 s 出内容，发版后刷新 7.7 s → 1.4–2.0 s。
  - **会话内搜索**：会话页按 Cmd+F（macOS）/ Ctrl+F，或点标题栏的放大镜，打开搜索条。搜的是**整个** transcript（`GET /api/sessions/{source}/{id}/search?q=&limit=`），不只是页面里已加载的那几百条：空格分隔的词须同时出现在同一条里，不区分大小写，中日文按子串匹配；覆盖消息正文、thinking、工具名与调用摘要、工具输入和输出。计数从最新的一条数起，Enter 跳到更早的一条、Shift+Enter 跳回更新的一条，也可以从下拉列表点选；目标还没加载时沿用「加载更早」逐页补齐（可取消），自动展开所在的折叠步骤并高亮命中。会话在跑时新消息不会把你拉走，再按一次 Enter 或改一下关键词才刷新计数。搜索框已有焦点时再按一次 Cmd+F 交还给浏览器自带的查找；分屏时作用于最近操作过的那个会话窗格。external 会话同样可搜。
- **Screens**：sidebar 可新建持久化的分屏工作区，把 session / 终端 / 聊天任意拼在一起（Cmd+D 左右分屏、Cmd+Shift+D 上下分屏）。布局存在服务端该实例自己的 `state.db`（`~/.local/share/remote-hand/instances/<instance>/state.db`，每个实例各存各的：布局里引用的终端 id 只有本实例认得），切走、刷新、换浏览器都不丢；已打开的屏幕在会话内保持挂载，终端滚动位置和连接切回来原样还在。同一个屏幕在手机和电脑上同时打开时，一边的改动会实时推到另一边；两边同时改，后保存的一方不会悄悄覆盖先保存的，而是同步到最新并提示一句，保存失败会在屏幕标签上标「未保存」并自动重试。删除屏幕只删布局，不会关闭里面引用的资源。
- **定时任务（Scheduled tasks）**：给一条 cron 表达式、一个目录和一句 prompt，到点自动**新开一个会话**跑它。设置页里配置，存在 `~/.local/share/remote-hand/instances/<instance>/scheduled-tasks.json`（mode 0600，每个实例各存各的——共用一份会让机器上每个 server 都触发一遍，一次到点跑出两个会话）。
  - **给已有会话发消息**：通过会话页 ⋯ 菜单里的「定时发消息」、`POST /api/schedules` 或会话的 `create_schedule` 工具，任务也可以到点给一个已有的会话发消息（`action.kind` 为 `send_message`，字段 `target`、`message`、`ifBusy`）。消息用目标会话自己的账号、模型和权限模式，目标没在运行就先启动它；不插队，不打断。目标必须是 Droppen 管理的、没有归档的会话，不能是即时聊天，也不能是只读的外部会话。保存时检查一次，触发时再检查一次：那时已归档或收不了消息，就记一次失败，取消归档后下次照发。会话可以给自己建这种任务。目标正忙时，`ifBusy` 为 `queue`（默认）就排到队尾，为 `skip` 就跳过这次；同一任务的上一条还在目标队列里时，两种都跳过，所以不会越积越多。消息的信封由 Droppen 署名，写明任务、运行编号、计划时间和晚了多久，并用 `written-by` 写明正文和目标最后是谁写的（人是 `user`，会话是它的 ref）。运行记录里 `delivered` 表示目标当场收下，`queued` 表示发出时在排队，`qid` 是这条消息的编号。
  - **失败时通知会话**：任务可以写 `notifyOnFailure`（会话的 ref 或名字；会话的工具里还可以写 `self`；改成空字符串或 `null` 是取消）。到点那次没开成会话、消息没送到，或会话开了但它的 `reportTo` 已归档，就给这个会话发一条消息说明原因。只在开始失败或原因变了时说一次，中间成功过才再说；人或会话手动「立即运行」的那次不说，因为当场就看得到结果。这条消息的信封是 `kind="schedule_failure"`，和发消息的任务走同一条路，也算进目标会话每小时的条数。通知自己也没送到，就写进那次运行记录的 `warning`，不再转告别人，下次失败再试。手机上的失败提醒照旧，每次失败都可能响，和这个设置无关。
  - **`auto` 模式用不了时**：在 `auto` 模式下，Claude 执行命令这类操作前，会先请求一次安全检查。账号或自建网关不支持这个检查时，操作不会执行，这一轮按失败结束。运行记录、会话里的提示、手机推送和状态回执都会写明这个原因。改法是编辑任务，把提示词下方的权限换成 `acceptEdits`。代价是遇到要批准的命令会停下来等，没人在场就一直等着，默认设置下后面到点的那几次也会因此跳过，所以它不适合必须无人值守跑完的任务。会话输入框上方的「改用 acceptEdits」只改这一个会话，不改新会话的默认值，也不改任务。同一轮里如果还有别的失败（例如断网），两个原因都会列出。会话自己开的会话（`start_session`）也一样。检查只是临时出错时，Claude 给的标记相同，所以提示写的是「可能不支持」。旧版 Claude Code（例如 2.1.312）不给这个标记，认不出来。
  - **待批准会推到手机**：会话新建或修改的任务变成「待批准」时，手机会收到一条提醒，走浏览器推送和 Bark，和「会话在等你回答」是同一套设置。只在开始等的那一刻响一次，等的期间再改不会响；10 分钟内最多 3 条，和失败提醒分开算。锁屏上只有固定的一句话和任务名：名字去掉换行、看不见的字符和方向控制符，最长 40 个字；不显示提示词、目录和权限。
  - **归档会话时提示相关任务**：在网页上归档一个会话前，如果还有启用中（或批准后就会启用）的任务会发到这里、汇报到这里或失败时通知这里，会先列出它们的名字并问一句；没有这样的任务就直接归档。归档整个目录时，这句话加在原来的确认框里。任务列表读不到，或 2 秒内没读到，照常归档。还没问人就去了别的页面，而且确实有这样的任务，就不归档，并在会话列表上方写明哪个会话没有归档、还有几个任务。会话用 `archive_session` 归档别的会话时，如果还有启用中（或批准后就会启用）的任务会给它发消息、把回执发给它、或失败时通知它，返回里的 `schedulesTargetingSession` 会列出这些任务的编号和名字。归档照常完成，任务不会被改动。
  - **表达式是五段**（分 时 日 月 周），**按服务器本地时区解释**：`0 9 * * *` 就是服务器所在时区的早上九点。若一律按 UTC 算，东八区用户的「早九点」会跑在下午五点。不引 `chrono-tz`、不做 per-task 时区：表单上多一个字段、二进制里多一份时区库，换来的只是「人和自己的服务器不在同一个时区」这个对本地 CLI 工具来说并不常见的场景。带秒的六段表达式会被**拒绝**而不是被当成秒来解释——每次触发都是一个真实的 CLI 进程和真实的 token。夏令时不做特殊处理，交给 croner 按 wall clock 解析：跳过的那一小时里没有触发点，重复的那一小时只匹配一次，和 `cron` 本身的行为一致。
  - **错过的不补跑**。服务器起来时会按**当前时间**重算每个任务的下次触发，文件里存的旧时间直接丢弃；笔记本睡了一觉醒来，超过 5 分钟没人管的触发点记一笔 `skippedMissed` 而不是补一发。理由是同一件事说两遍：早上九点的「过一遍昨晚的改动」在下午四点跑出来，问的已经是一个别人替你过完了的昨晚；停机一夜之后一口气补上一打，就是一打 CLI 同时开跑、同时烧额度。
  - **设置页列出这台设备的全部任务**，包括一次性的、给已有会话发消息的、会话和插件建的。每行写名称、下次什么时候、什么时候做什么、上次结果，右边是开关和 ⋯ 菜单（立即运行、编辑、复制、删除）。「等你批准」在最上面，已结束的收在最下面折叠起来；这个网页或这台设备认不出的任务照样列出，写明原因，只能删除。点开一行看运行记录：每次的时间、结果、晚了多久、是不是手动运行，和打开那次会话的链接；桌面每次给 10 条，手机 5 条，可以继续往前翻。周期任务的时间是设备的时区，能确定它和浏览器差几小时的时候，页头写明差多少；一次性任务、下次时间和运行记录按浏览器的时间显示，两边时区可能不同的时候页头会写明。读取失败时保留上次的列表并说明原因。
  - **新建和编辑新开会话的任务**，用的是和新建会话相同的输入框、agent、模型、推理强度、权限、账号和目录选择，只是没有发送，也只能写文字。在这里选什么只存进任务，不改新建会话的草稿和下次打开的默认值。什么时候：每天、每周哪几天、每隔几小时、一次性，或直接写 cron 表达式；一次性的时间按浏览器的时区，周期的按设备的时区，下面写明下次是什么时候。「更多」里有名称、会话标题、第一轮结束后归档、汇报给谁、失败通知谁、错过了怎么办、上次的还在跑怎么办、到什么时候和最多几次；收起时写明设了几项。每个表单有自己的地址，刷新后还是这个表单，但没保存的内容不留；没保存就离开（返回、浏览器后退、切到别的页面或设备、刷新）会先问。正在保存时离开也会问：已经发出去的会继续存，结果回列表里看。
    - 保存前会重新读一次任务：别处改过就列出改了什么，可以用最新的重新填，也可以仍然保存自己的；别处删掉了，可以另存为新任务。
    - 选了什么都不问的权限（`bypassPermissions`、`full-access` 等）会确认一次。待批准的任务可以改，保存不等于批准。
    - 旧版接口建的任务不能选账号、标题、汇报对象和 ACP agent，表单里不出现这些，可以「复制成新任务」：新的保存后先关掉旧的，再问要不要删；旧的没关成会说明两个都开着，离开表单后列表最上面也会说明，可以在那里再关一次；没删掉也会说明。
    - **给已有会话发消息的任务**：在会话页的 ⋯ 菜单里点「定时发消息」来建，桌面是弹窗，手机占满屏幕，建完还在这个会话里；默认是下一个整点发一次。只问内容、什么时候、会话正忙时怎么办，和「更多」里的几项；不选账号、模型、权限和目录，因为用的是会话自己的。在设置页的列表里可以编辑和复制，那里还能换目标会话。只有 Droppen 管理的会话有这个入口；v0.2.160 及更早的设备不支持，不出现入口。
    - 设备版本不支持的选项不会出现，或写明要更新设备。设备版本较旧、没有运行记录接口时，设置页显示原来的列表和表单，并提示更新设备。
  - **点「等你批准」的浏览器推送**，直接打开设置里的定时任务。
  - **claude 和 codex 都能跑**，任务上存 `source`。两边的 model / effort / permission 取值不同，**创建和编辑时就按所选 CLI 校验**（claude 是五档 effort 且按模型收窄，codex 的档位读它自己写的 `models_cache.json`；这台机器从没跑过 codex 就不拦，免得挡住新模型的新档位）。校验放在保存那一刻，因为凌晨三点发现 `cwd` 打错了的定时器没人可以告诉。注意 `rh-notify` skill 是 Claude Code 的机制，只注入 claude 会话——定时开出来的 codex 会话里没有这个工具，但**调度器自己**的失败通知与 CLI 无关，照发。
  - **`skipIfBusy`（默认开）**：到点时如果上一轮开出来的会话还在干活（claude 看 resident 的 phase 和队列长度，codex 看那一轮进程是否还活着），这一次就跳过并记 `skippedBusy`。Droppen 的队列从不拒绝消息，只是等，所以没有这道闸的话，一个每半小时触发、每次要跑四十分钟的任务会安静地堆出一条只增不减的 backlog。
  - **失败可见**：任务行上记 `lastRunAt` / `lastStatus` / `lastError` / `lastSessionId`。**调度器级**的失败（连 CLI 都没起来，因而不存在任何一个 turn 会去报告它）额外推一条 Bark 通知——走的是 `notify` 那条配置好的通道，自带 10 分钟 3 条的限流（它绕过了 `POST /api/notify` 的限流，所以得自己带一个）。turn 级的失败本来就由 push 的回合结束通知覆盖，不重复。
- **Files**：浏览 home 目录下的文件系统，支持路径输入/面包屑、前后导航、当前目录筛选、排序和隐藏文件切换；可预览文本（上限 256 KiB）与图片、上传/下载文件。普通 Tab、临时分屏与保存的屏幕共用文件管理，每个分屏独立保存目录和预览位置；窄分屏及手机可一键返回列表。不提供文件编辑或删除操作。
- **鉴权**：本机账号 + bearer token（`remote-hand-server user add`），账号**按实例**存放。**某个实例没有账号时它的 API 依然全开**——升级兼容，第一条 `user add` 才关上那个服务端的门；新实例会一次性继承本机原有的账号，不会凭空敞开。详见[运维 › 鉴权](#鉴权)。
- **Settings**：服务器与数据源信息、会话计数、健康状态。
- **Accounts**：注册多个账号，**claude 和 codex 各自一套**，新建会话时选择用哪个账号跑，会话头部可随时切换；composer 旁的配额 popover 按账号展示 5h / 周 / 按模型的剩余额度。
  - **两种模式**。一种是**OAuth 授权**（`kind: oauth_token`，仅 claude）：`claude setup-token` 向导跑一遍，拿到的 token 存起来。另一种是**本地 env 模式**（`kind: env`）：你自己写一段环境变量，spawn 时原样注入子进程。两种模式共用一个账号列表、一套绑定和一套切换 UI，区别只在凭据是怎么来的。
  - **env 模式就是一个多行输入框**，每行一条 `KEY=VALUE`，没有「key 字段 + base URL 字段」那套猜测——因为那套猜的永远是别人的配置：网关要一个 token 加一个 base URL，Bedrock 要四个变量而且根本没有 token，中转站的 key 叫一个谁也想不到的名字。它们唯一的共同点是「这些变量，放进子进程的环境里」，所以存的就是这个。claude 常见写法：

    ```
    # 官方 API key
    ANTHROPIC_API_KEY=sk-ant-…

    # 或者自建网关签发的 bearer token
    ANTHROPIC_AUTH_TOKEN=…
    ANTHROPIC_BASE_URL=https://gw.example.com/v1
    ```

    解析规则刻意做得很窄（就是一个 `.env` 的子集，没有插值、没有转义、没有多行值）：空行和 `#` 开头跳过；可以带 `export ` 前缀；按第一个 `=` 切分；KEY 必须匹配 `^[A-Za-z_][A-Za-z0-9_]*$`；VALUE 两端的成对 `"` 或 `'` 会被去掉（里面的内容一个字符都不改），允许为空。**读不懂就报错，绝不跳过**——不是注释、不是空行又不是键值对的行会带着行号 400，重复的 KEY 也是 400：静默丢一行等于存进一个缺了变量的块，而你以为设过了。上限 64 个变量 / 8 KiB，空块不收。
  - **不许设的变量**：`CLAUDE_CONFIG_DIR`、`CODEX_HOME`、`HOME`、`PATH`，以及 `NODE_OPTIONS`、`LD_PRELOAD`、`LD_LIBRARY_PATH`、`DYLD_INSERT_LIBRARIES`、`DYLD_LIBRARY_PATH`、`DYLD_FRAMEWORK_PATH`（400 并点名）。前四个是「我的 token 没生效」和「Droppen 再也找不到我的会话了」之间的区别——前两个决定 transcript 落在哪里，后两个一次搬走所有东西。后六个是因为账号在整台机器上共用：一个账号块能让加载器往 CLI 进程里塞代码，那它就会在**别的实例**绑到这个账号的每个会话里跑起来。
  - **codex 的块会被翻译**。`codex app-server` 不读 `OPENAI_API_KEY`，也不读 `CODEX_API_KEY`，它只认 `CODEX_HOME/auth.json`；而搬 `CODEX_HOME` 会把 `sessions/`、`state_5.sqlite` 一起搬走，Droppen 就再也找不到你的会话了。唯一既能隔离凭据、又让 `~/.codex` 原地不动的办法是**自定义 model provider**：所以 codex 账号的块除了照常整块注入之外，还会取 `OPENAI_API_KEY`（没有就取 `CODEX_API_KEY`）的值塞进 `DROPPEN_CODEX_API_KEY`，并加上 `-c 'model_providers.remote_hand={…,env_key="DROPPEN_CODEX_API_KEY",…}' -c model_provider=remote_hand`；块里有 `OPENAI_BASE_URL` 就用它当 provider 的 `base_url`，否则用 `https://api.openai.com/v1`。两个 key 变量一个都没有 → 400 并说明 codex 需要 `OPENAI_API_KEY`（或 `CODEX_API_KEY`）。`base_url` 必须是 `http(s)://<host>…`、不许空 host / 空格 / 引号 / 反斜杠——它会被插进行内 TOML 里，能闭合字符串的字符就是一条注入路径。实测这个 provider 压得过 `auth.json` 里已有的登录态，因此账号选择是确定的，不会被机器上的既有登录抢走。
  - codex 的注入 provider **写死 `wire_api = "responses"`**。只支持 chat-completions 的中转站因此用不了——症状是添加账号时显示「已保存，但未能验证」，而不是一条看得懂的配置错误；换一个支持 Responses API 的端点，或者就用官方 `base_url`。
  - **值只进不出**。API 只回 `envKeys`（变量名，按你写的顺序），从不回值——包括回给写它的人：想读回一个已存的值，唯一的用途就是把它读到它不该在的地方。改块是**整块替换**：文本里没有的变量就是没设。改块和换 token 一样要重新跑一次真实验证——一个块里任何一条变量都可能是让它失效的那条。
  - **老账号自动转换**。v0.2.58 的 `api_key` / `auth_token` 账号在读取时就变成它一直以来的简写形式：claude 是 `ANTHROPIC_API_KEY=…` 或 `ANTHROPIC_AUTH_TOKEN=…`（设过 base URL 再加一条 `ANTHROPIC_BASE_URL=…`），codex 是 `OPENAI_API_KEY=…`（+ `OPENAI_BASE_URL=…`）。升级前能用的账号升级后照常能用，下一次写入时新形状落盘。
  - **每个 CLI 各自的默认账号**（`defaultAccountId` / `defaultCodexAccountId`）：新会话跟自己那一套走，另一套动不了它。一个 CLI 没配默认账号、跑在本机登录上时，它的 spawn 与从前逐字节相同——不多一个参数，不多一个环境变量；只有设成「自动」、本机登录被判定为未登录、池里又有空闲账号时，没指定账号的启动才会改在那个账号上（见上文「本机登录态的状态」）。
  - **codex 账号没有额度、没有 usage login**：配额面板和「启用额度」都是 `claude auth login` 那条链路上的东西，codex 账号在这些入口一律 409 并说明原因，行为与 claude 的 env 账号一致（只显示标签）。
  - 一个活着的 `codex app-server` 就是它启动时那个账号，socket 上换不了 key。所以**切账号 = 换进程**：空闲时优雅关掉再以 `thread/resume` 起一个新的，正在跑 turn 时拒绝（和「已有消息在跑」同一个回答），不砍你正在看的那一轮。
  - 账号会话运行在**本实例私有**的 Claude config 目录（`~/.local/share/remote-hand/instances/<name>/claude`；token 只在 spawn 时以环境变量注入；该目录里若有 `.credentials.json`（这个 root 自己的登录态）只记一条警告、不再拒绝——实测 claude 2.1.266 环境变量凭据压过文件凭据，`CLAUDE_CODE_OAUTH_TOKEN` / `ANTHROPIC_AUTH_TOKEN` 都排在文件之前，`ANTHROPIC_API_KEY` 在 `-p` 下必用）。没选账号的 owned 会话同样跑在这个 root 下，只是不注入 token，用这个 root 自己的登录态。
  - **自动压缩窗口（claude 账号）**：每个 claude 账号（OAuth 和 env 都可以）在设置页有一项「自动压缩窗口」，值就是 Claude Code 的 `CLAUDE_CODE_AUTO_COMPACT_WINDOW`：CLI 判断何时自动压缩上下文所依据的窗口大小（token 数）。账号会话跑在上面这个私有 config 目录里，终端里的 `/autocompact` 和 `~/.claude/settings.json` 都管不到它们，所以要按账号在这里设。
    - **怎么填**：`500k`、`500000` 都可以（不带单位的数字一律按 token 算，不按千）。只收 100k–1M，这是 CLI 自己接受的范围。留空就是不设，CLI 用它自己的默认值。codex 账号没有这一项（API 返回 400）。本机登录（不选账号）的会话也没有。
    - **大约在哪里触发**：约为 窗口 − min(模型最大输出, 20k) − 13k。在 1M 上下文的模型上填 500k，大约 467k 时压缩。模型窗口更小时，CLI 按模型自己的窗口算，比如 200k 的模型约在 167k 压缩；填的值比模型窗口大，也会被截到模型窗口。这是按 CLI 现在的规则估算的，以 CLI 实际行为为准；设置页里显示的也是这个估算。Droppen 不替你反算：填的就是窗口，不是触发点。
    - **优先级**：env 块里自己写了 `CLAUDE_CODE_AUTO_COMPACT_WINDOW` 时，以块为准，设置页这一项置灰。之前存过的值照样显示（标明被块覆盖、没在用），可以清除；从块里删掉这个变量以后，存着的值才生效。块里声明了 `CLAUDE_CODE_MAX_CONTEXT_TOKENS` 时，取两者中较小的一个：网关上的模型 CLI 往往不认识，窗口不能比网关的真实窗口大。最终注入的值不低于 100k。当 env 块和账号设置都没写 `CLAUDE_CODE_AUTO_COMPACT_WINDOW` 时，Droppen 不再给 OAuth、本机登录、直连官方 API key 或反代官方 Claude 模型的会话自动注入该变量，交由 CLI 默认值、会话内 `/autocompact` 与对应 `settings.json` 决定；仅在 env 显式声明了正整数 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`（按声明值注入），或设置了非官方 `ANTHROPIC_BASE_URL` 且命中非 Claude 官方的 `[1m]` 模型（含请求模型、`ANTHROPIC_MODEL` 及 `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL` 映射，按 `1000000` 兜底）时才自动补上，以避免第三方网关未知长上下文模型触发无法识别的 400 溢出。
    - **什么时候生效**：新会话立即生效。已在运行的会话：这个值属于常驻进程的指纹，下一条消息到来时，进程用 `--resume` 重启一次，带上新值；只是保存设置不会重启任何进程。会话有后台任务（后台 Bash、Agent、Monitor 等）在跑时，不会为这个设置重启，消息也不排队等：消息照常进当前进程，进程继续用旧值，直到后台任务结束后的下一条消息才重启生效，或者进程因为别的原因换掉（空闲退出、换账号、改模型）时换成新值。升级前就在跑的进程，记录里没有这个值，等同于没设，所以升级本身不会引起重启。
    - **API**：`PATCH /api/accounts/{id}` 的 `autoCompactWindow` 有三种写法：不传表示不变，`null` 表示清除，整数表示设置。`POST /api/accounts` 不接受这个字段，带了也会被忽略。`GET /api/accounts` 只在设了值时带上这个字段。
  - 老版本共用的 `~/.local/share/remote-hand/claude` 会在 `default` 实例启动时**自动搬进** `instances/default/claude`（只搬一次，其他实例名不碰；两边都存在时都不动并告警）。
  - **setup-token 向导不会替你打开浏览器**（服务器上弹出的窗口，手机端的你也看不见）：向导把 CLI 打印的授权 URL 以可复制文本呈现，你自己去授权，再把拿到的 code 粘回输入框，服务端替你敲进 pty。向导的 pty 固定跑在 400 列且不接受前端 resize，避免 CLI 按终端宽度硬折行把 token 截断。
  - **re-auth / 编辑 env**：账号列表每行都有操作：OAuth 账号是「重新授权」，可以重跑 setup-token 向导；env 账号是「编辑」，打开时通过 `GET /api/accounts/{id}/env` 把已存的整段环境变量读回来填进编辑框，改一行不用整段重打，保存时整段替换，**原地更新凭据**——account id 不变，因此 `sessionAccounts` 里绑到它的会话可以直接继续跑（额度用完换号的主场景）。列表本身仍然只带变量名（`envKeys`），不带值。
  - 新增和 re-auth 存库前都会用该凭据跑一次真实的最小请求验证（claude 是隔离 config 目录里的 `claude -p`，codex 是隔离 `CODEX_HOME` 里的 `codex exec`，都不碰你自己的 `~/.claude` / `~/.codex`）；被 Anthropic 拒绝的 token 不入库，错误原文（脱敏后）返回给 UI。探测本身跑不起来（没装 CLI、超时、429、CLI 自己崩了）不算拒绝：凭据照存，但 UI 会明确显示「已保存，但未能验证」，不会假装验过。
  - 唯一的例外是**折行导致一条 token 有两种读法**时：这种情况下必须由 Anthropic 裁决，探测跑不起来就整个失败、什么都不存（宁可让你重跑向导，也不赌一个会 401 的账号）。
  - **额度读数来自会话本身**：claude 每轮之前写的 `rate_limit_event`（`allowed` 也算，不只是被拒的那条）都带 `unifiedWindows`，驱动把每一条都当成该会话所用登录的一次读数——绑了账号就记到那个账号，跑在你自己的 `~/.claude` 上就记到本机登录，托管 root 里没选账号的会话（用的是那个 root 自己的登录态，不是任何一个已知登录）不记。窗口按标签与 `/usage` 的读数合并：`five_hour` → `5h`、`seven_day` → `weekly`、`seven_day_opus` → `weekly (Opus)`、`seven_day_sonnet` → `weekly (Sonnet only)`（与 `/usage` 的字样一致），`seven_day_overage_included` → `weekly (Fable)`——这一条是推断，依据只有一次实测（那次命中的文案是 "You've reached your Fable limit"）。每个窗口带自己的读取时间（`updatedAt`）和来源（`session` / `probe`）：会话新读数替换它带的那几个窗口，并清理不在新读数里且重置时间已过的旧窗口；一次成功的 `/usage` 探测作为完整快照替换已存窗口（仅保留自该次探测开始起收到的会话窗口）；已过重置时间的窗口不会返回或展示，完全按实际返回的窗口动态渲染（没有 5h 就不画 5h 行，空闲或全部过期时显示「暂无当前数据」）。读数存在机器级的共享文件里（账号是 `~/.local/share/remote-hand/accounts/<id>/usage.json`，本机登录是 `~/.local/share/remote-hand/local-usage.json`；加锁读改写、写临时文件再 rename），同一台机器上的每个实例都读它；同一登录的会话读数最多每 15 秒落盘一次。没开探测的账号（包括 env 账号）只要有会话跑过，也显示会话读到的窗口。
  - **`/usage` 探测只是可选兜底**：活跃账号的额度直接来自 1 年期 setup-token 会话里的 `rate_limit_event`，不需要单独做 `/usage` 登录；读数仍新鲜（10 分钟内）时，composer 卡片不弹「用量登录已失效」提示（仅在设置页保留状态与入口），只有读数变旧后才在卡片上提示。只有在账号开了「启用额度」、最新窗口超过 15 分钟没更新（`DROPPEN_USAGE_FALLBACK_MS`）、且没有挂着 `not_logged_in` 或 30 分钟内的临时失败退避（探测失败 / 429）时，才会在该账号隔离目录上跑一次 `claude -p /usage`。一旦探测返回 `not_logged_in`，停止 30 分钟重试循环，直到重新 `usage-verify` 验证通过（会清掉 `probeError`）——本机登录在有更新的本机会话读数后会自动解除。持有实例锁的实例每 60 秒扫一遍，打开配额面板时按同样的规则触发。**整台机器同一时刻只有一个进程能探测或登录同一个配置目录**：账号用 `<usage 目录>/.rh-probe.lock`、本机登录用 `<data>/local-usage.probe.lock`，`/usage` 探测、模型列表探测以及 `usage-login` / `usage-verify` 都拿同一把锁；所有探测子进程退出或超时都走 stdin EOF → `SIGTERM` → 宽限后 `SIGKILL`，避免在刷新 token 途中被直接强杀而吊销登录。env 模式账号没有订阅额度，没有会话读数时只显示标签。
  - **限额日志与休息状态（第一阶段：记录）**：claude 一轮的 `result` 报错（含 CLI 标成 success 的 `You've hit your session limit · resets 2:30am (Asia/Tokyo)`）、被拒的 `rate_limit_event`、因鉴权失败退出的进程，以及 codex 失败的 turn 和满额的 `account/rateLimits/updated`，都会被分类成 `session` / `weekly` / `rate` / `credit` / `auth` / `other`，原文脱敏后截到 500 字记进本实例 `state.db` 的 `account_limit_events`（最多留 500 条），并给该账号（本机登录记为 `local:claude` / `local:codex`）写一条 `account_rest`：有重置时间就休到那时，没有就按类别默认（session 30 分钟、weekly 60 分钟、rate 1 分钟、credit 30 分钟、auth 直到手动清除或换凭据、other 连续出现才休并从 1 分钟翻倍到 10 分钟封顶）。上下文超长一类错误先被排除，不算限额。休息范围默认是整个账号（`all`，含普通的 weekly limit——它就是所有模型共用的 `seven_day` 窗口），只有文案或事件点名了模型家族（`Opus weekly limit`、`You've reached your Fable limit`、`seven_day_opus`）才按家族记；`seven_day_overage_included` 这类没写明覆盖哪些模型的周窗口只记事件（scope `unknown`）、不单独休息，由同一会话 10 秒内紧随其后的 `result` 定范围、借用它的重置时间。同一会话 10 秒内同类同范围的重复上报（CLI 一次被拒会先发 `rate_limit_event` 再发 `result`）只记一条，休息取更晚的结束时间。`GET /api/accounts` 的每个账号带 `rest`（仅生效中的），`GET /api/accounts/limit-events`、`GET /api/accounts/{id}/limit-events` 看日志，`DELETE /api/accounts/{id}/rest[?scope=]` 手动清除；重新授权会清掉 `auth` 休息。这些记录本身不重试、不动队列；换号由下一条（第二阶段）决定。休息状态按实例各记各的，不跨实例共享。
  - **自动轮换（第二阶段）**：claude 会话**自己的一轮**以 `session` / `weekly` / `credit` / `auth` 类限额结束时（`rate` / `other` 不换；子任务失败不算），driver 先扣住队列——不再把排队消息喂给刚拒绝的账号——再决定换到哪个号。**轮换池**是账号上的 `rotation` 开关（`POST/PATCH /api/accounts` 可设）：claude OAuth 账号默认在池里，env 账号和所有 codex 账号默认不在；只在池内账号之间换，**codex 会话和本机登录的会话不换**。若进程还在旧账号上时会话已被手动绑到别的账号，就直接换到那个账号（它也在休息时才回到常规挑选）。候选排除当前账号和休息范围覆盖本会话模型家族（`all` 或 `fable` / `opus` / `sonnet` / `haiku`，先看 `system:init` 报的模型名；认不出家族时，任何按家族记的休息都算覆盖）的账号，30 分钟内有读数且实际报告的相关窗口（`5h`（若有）、`weekly` 及该家族的周窗口）都低于 98% 的按最紧窗口的剩余排前，没读数或读数过期的按列表顺序其后，≥98% 的垫底。**等待策略**：整号范围的限额（5 小时、普通周额度、余额、凭据）立即切换，不等后台子任务（它们用的是同一份耗尽的凭据）；只限某个模型家族的（如 Fable 周额度）先让后台子任务跑完，沿用改设置时的等待（`DROPPEN_AWAIT_BACKGROUND_MS` 封顶）。切换 = 把会话绑到新账号、排队消息改用新账号的环境、用 `--resume` 在新账号下重开进程，然后不重发原消息（它已在 transcript 里），而是在队首放一条中文续写提示（被中断的后台子任务逐条列出，附输出文件），沿用原消息的模型/effort/权限。同一条消息链最多自动换 3 次；到上限或没有可换的账号时，这一轮照旧 Failed，队列保持扣住（不丢）：扣住期间同一账号再报限额不算新决定、不再推送；每个 watchdog 周期（60 秒）以及有账号的休息被清除、账号新增或重新授权、读数显示有余量时重新挑选，一出现可换的账号就换过去；该账号自己的限额恢复（休息到期或被清除）而没换号时，先在队首放一条同账号的续写提示（`账号 A 的额度已恢复……请从中断处继续`）再放行；有人发新消息或插队也会放行。扣住状态和挂起中的续写提示都写进 run journal，服务端重启（自我更新）后照样扣住 / 在绑定的新账号下重开。每次决定写进本实例 `state.db` 的 `session_rotations`（每会话留 20 条），`SessionDetail.rotation` 和会话 feed 的 state 帧带最新一条，并推送一条不受 60 秒节流的通知（Web Push，以及配置了的 Bark）。新建会话 / 定时任务 / 即时聊天用默认账号时，若默认账号（在池内）正休息且范围覆盖所请求的模型，改用第一个候选。已知限制：已经 steer 进旧进程 stdin 的消息仍在旧账号上跑（管道里的内容收不回来）；一次限额会推送两条通知（先是 Run failed，再是轮换结果）；切换中途失败（新账号的 recipe 或绑定写不进去）按 `no_candidate` 记，会话留在原账号扣住。立即切换时，已插队进旧进程的消息会被放回队列，但旧进程退出前可能还会为它开一轮（同样被拒），于是新进程里会再收到同一条消息（未对照 CLI 在 stdin 关闭时的行为验证）；切换时按旧账号**当前**的 env 块移除变量，若进程启动后从块里删过某个键（如 `ANTHROPIC_BASE_URL`），它的旧值会留在新环境里。
  - **提前轮换**：池内账号的某个相关窗口（`5h`、`weekly`，及会话模型家族自己的周窗口）在 15 分钟内的读数里已用到 `DROPPEN_ROTATE_AHEAD_PERCENT`（默认 95，设 `0` 关闭）且尚未重置时，会话在安静点（一轮正常结束后、或空闲会话开始下一轮前，且没有后台子任务在跑）就换到所有相关窗口都低于阈值 −10 的已知读数账号，下一条消息用 `--resume` 在新账号下跑、不加续写提示，每会话 30 分钟最多一次、手动改绑后 30 分钟内不动，记录为 `SessionRotation.trigger: "ahead"` 并推送「已提前从 A 切换到 B（A 的 5 小时额度已用 96%，23:10 重置）」；新建会话的默认账号快用完时同样改用这样的账号。
  - **常驻进程空闲退出（Claude / Codex / ACP 统一）与归档清理**：在设置页「空闲进程退出」（`Prefs.idleExitSeconds`，默认 `60` 秒，允许 `0` 关闭自动退出或 `10..=86400` 秒，服务端与桌面端通用；环境变量 `DROPPEN_RESIDENT_IDLE_MS` 作为覆盖优先且在设置页如实提示）与「置顶会话保持常驻」（`Prefs.keepPinnedAlive`，默认关闭）下统一生效；进程内设置与置顶变动通过共享缓存与 watch 通道即时生效，跨进程修改 `config.db` 通常在 30–60 秒内生效（不轮询 SQLite）。并发批量空闲退出受共享信号量（上限 8，获取失败后按 1–2 秒抖动退避）限流。一轮结束后会话若无排队消息、待处理权限/提问、后台任务（Claude 的后台 Bash / Agent / Monitor 与会话内定时任务 `CronCreate` / `/loop` / `ScheduleWakeup`、Codex 的活跃子代理线程且读库失败时 fail-closed、ACP 的运行中 client terminal）或非 MCP 子进程，等待宽限期后退出；仅当空闲会话被**首轮开始前就已存在的启动阶段非 MCP 子进程（及其衍生子孙进程）**持续阻塞超过 `DROPPEN_IDLE_CHILD_BLOCK_MAX_MS`（默认 30 分钟，设 `0` 关闭上限）时才打 warn、记录可见提示并触发优雅退出兜底（turn 期间启动的后台子进程绝不会被兜底清理）。退出方式：Claude 与 Codex 先关 stdin 等待 `DROPPEN_CLOSE_GRACE_MS`（默认分别为 15 秒 / 2 秒），未退出再发 `SIGTERM` 并等待 `DROPPEN_RETIRE_TERM_GRACE_MS`（默认 5 秒），自动空闲退出从不 `SIGKILL`；Claude 与 Codex 中唯一的 `SIGKILL` 例外是 Codex 进入 `TimedOut` 后用户或接口**显式归档**该会话时——在发信号前当场严格校验进程启动 token 一致（缺失或不一致即拒绝并返回错误），且**只对主进程 PID 发 `SIGKILL`**（不发整组），其子进程仍走三项核对后的 `SIGTERM` 流程（进程表不可读时如实上报子进程状态未知），强杀的主进程以 `pid + 可执行文件名` 记录在归档响应的 `forceKilled` 与审计日志中；未显式归档时 Codex 超时后保持会话占用并继续观察进程退出，进程退去即自动清理恢复。ACP 沿用原有进程收尾策略：先关闭连接等待最多 10 秒，超时后对其独立进程组发 `SIGKILL` 清理。空闲退出不产生 `exit` 状态回执且 UI 状态保持空闲，下次发消息透明冷恢复（Claude `--resume`、Codex `thread/resume`、ACP `session/load`）。三家冷恢复仅还原用户通过 composer 设置或新建会话明确选过的模式（单次消息 API 携带的一次性权限覆盖不会自动持久化，默认值或 agent 自行切入的也不还原；在已运行的温进程上切换 Claude / Codex / ACP 权限会立即落库并显示在 UI 中，并从下一条用户消息或冷恢复时生效，在此之前到达的跨会话总线消息仍按温进程当前模式执行）；归档时统一清除危险模式并保留安全权限/模型/effort；ACP 与 Codex 在冷恢复跳过已失效设置时会向用户展示可关闭的本地化提示并一次性清除该失效配置（保存对应字段的有效设置后仅清除同类失效提示，不影响其他提示）。归档会话在有进行中 turn、排队消息、待处理权限/提问或被追踪的后台任务时拒绝（`archive_session` 的 `force=true` 仅中断当前 turn 并清空排队消息，不会强杀被追踪的后台任务）；其余情况立即优雅退出常驻进程，自动取消会话内定时任务，并在主进程退出后复查记录到的同进程组非 MCP 子进程（校验 `(pgid, 启动时间, 命令行)` 三项一致后仅发 `SIGTERM`，从不 `SIGKILL`；核对失败或未结束的如实归入 `survivingChildren`），在归档结果与审计日志中分别列出被取消的定时任务、强杀的主进程（`forceKilled`，仅上述 Codex `TimedOut` 显式归档例外）、已结束子进程（`terminatedChildren`）与仍在运行的子进程（`survivingChildren`，日志与审计仅记录 `pid + 可执行文件名`；缺少 `/bin/ps` 时也能正常归档）。启动接管时已归档的空闲进程按并发上限 `DROPPEN_BOOT_RETIRE_CONCURRENCY`（默认 `8`）异步依次清理；停在陈旧 turn/提问上且转录超过 `DROPPEN_STALE_ARCHIVED_MS`（默认 `600000` 毫秒即 10 分钟）无更新且无队列/后台/定时任务时同样取消提问并优雅退出。
  - 账号数据存在机器级的 SQLite 库 `~/.config/remote-hand/state.db`（mode 0600）的 `accounts` / `session_accounts` 表里；老的 `~/.config/remote-hand/accounts.json` 不再被读入（0.2.125 及更新的安装早已把这些数据放进数据库，更老的安装需要重新添加账号）。Droppen 永远不读、不写、不复制 `~/.claude/.credentials.json` 和 `~/.codex/auth.json`——codex 账号靠自定义 provider 的 `env_key` 注入，正是为了不碰后者。

## 架构

- `crates/droppen-server/`：Rust + [gotcha](https://crates.io/crates/gotcha)（axum + OpenAPI 派生），监听 `127.0.0.1:8700`，OpenAPI 文档位于 `/openapi.json`。**单个可执行文件**：前端产物在编译期由 rust-embed 打进二进制，运行时不需要任何 Node 依赖。框架填不上的洞（额外状态码、zod 的两种「可缺省」、spec 导出、优雅停机、静态资源）集中在少数几个模块里，见 [`crates/droppen-server/README.md`](../crates/droppen-server/README.md)。同一个二进制还负责**看住自己**：`remote-hand-server up` 是一圈极简的 supervisor loop，起一个 `serve` 子进程守着——干净退出就立刻重新拉起（自我更新正是这样切进新二进制的），反复起不来就退避并逐级回滚，同时用 `waitpid(-1)` 收掉所有被过继过来的孤儿进程。
- `web/`：Vite + React + TanStack Router / Query + Tailwind CSS v4 + Base UI，shadcn 风格紧凑三列布局，开发端口 `5180`（`/api` 与 `/embed` 代理到后端）。
- `openapi/openapi.json`：由后端导出的契约，`openapi-typescript` 生成前端类型，`openapi-fetch` 提供强类型客户端。

## 开发

需要 Node 22 + pnpm 与一套 stable Rust 工具链。

```bash
pnpm install
pnpm dev:server   # cargo run -- serve, http://127.0.0.1:8700
pnpm dev:web      # http://localhost:5180
```

`pnpm dev:server` 首次编译需要几分钟；此时 `web/dist` 通常还不存在，二进制里嵌的是一个
提示「请先构建前端」的占位页，但 API 全部可用，配合 `pnpm dev:web` 的代理即可开发。

`web/dist` 缺失默认会**直接构建失败**——否则 `cargo build --release` 会悄悄产出一个只会
显示占位页的二进制。`pnpm dev:server` / `pnpm gen:api` / `pnpm test` 都已带上
`DROPPEN_ALLOW_MISSING_WEB_DIST=1`，直接跑 `cargo` 时若不需要前端，也请自行加上。

测试与构建：

```bash
pnpm test         # web 的 node:test + cargo test
pnpm typecheck
pnpm build:web    # 必须先于 build:server：SPA 要嵌进二进制
pnpm build:server # cargo build --release
```

`pnpm test` 里的 `cargo test` 是单进程多线程跑的，在 macOS 上随手跑一遍没问题；CI 和提 PR 前要过的是 cargo-nextest
（在仓库根目录 `cargo nextest run`，每个测试一个进程：这些测试会改进程的环境变量，Linux 上同一进程里多线程跑可能卡住），
具体命令见 [`CONTRIBUTING.md`](../CONTRIBUTING.md#run-the-tests-before-you-open-a-pull-request)。

## 契约更新流程

契约的唯一来源是 Rust 服务端的路由与类型定义。后端路由 / schema 变更后：

```bash
pnpm gen:api      # export openapi.json from the server + regenerate web/src/api/schema.d.ts
pnpm typecheck
```

`gen:api` 会在 0 号端口上把真实的 router 跑起来、`GET /openapi.json`、再写盘——gotcha 没有
别的途径拿到装配好的 spec，而这么做也顺带保证导出的文件与线上服务的文档逐字节一致。输出经
`serde_json` 重新序列化，key 顺序稳定，改动可 diff。`openapi/openapi.json` 与
`web/src/api/schema.d.ts` 都是生成物，请连同后端改动一起提交。

## 运维

服务端由自己的 supervisor 看护:进程模型、二进制的播种与回滚、自我更新,与部署在哪无关。

`remote-hand-server up` 是一圈只做三件事的 supervisor loop:**重启**(serve 子进程干净退出就
立刻再拉起来,自我更新就靠这一下切进新二进制)、**收孤儿**(终端 shim、嵌入式 app、后台 CLI
都被刻意放进各自的进程组,好活过服务端重启;服务端一退,它们被过继给 supervisor,由它
`waitpid(-1)` 收割)、**转信号**(SIGTERM 只转给 serve 子进程,绝不发给整个进程组,否则那些
「活过重启」的进程会被一起带走)。

supervisor 真正执行的二进制在 `~/.local/share/remote-hand/bin/`:

- 首次启动时把当前调用的那份**播种**过去,此后**永不覆盖**——升级只通过自我更新或手动替换。
  想降级:删掉 `bin/remote-hand-server` 让调用的那份重新播种,或者直接传一个旧二进制上去。
- 升级时旧的留成 `remote-hand-server.prev`,新的用 `rename` 原子换上,不存在「换了一半」的
  中间态。
- 连续 3 次快速失败,supervisor 会把它挪成 `remote-hand-server.bad`(留着排查,不删)换回
  `.prev`;没有 `.prev` 就退回最初调用的那份。退避从 2s 涨到 30s,每降一级都会以 `[rh-up]`
  前缀在日志里大声说出来——「你的升级被回滚了」不该靠版本号自己发现。

### 自我更新

`POST /api/server/self-upgrade` 用 multipart 上传一个新的服务端二进制。它先落在 `bin/` 下的
临时文件里,校验 `sha256`(可选,给了就必须对得上),再让它**自证能在这台机器上跑**——
`--version` 与 `preflight` 都必须退 0,也就是架构不对、传坏了、或读不了当前配置的构建都会在
这一步被拒掉,而此时在跑的仍是老的那个。通过之后才 `rename` 换上,并在**响应发出之后**才优雅
退出,由 supervisor 拉起新的(先回响应再退出,否则客户端分不清「升级成功」和「服务端崩了」)。

```bash
sha256sum ./remote-hand-server | cut -d' ' -f1   # -> <digest>

curl -sS -X POST http://127.0.0.1:8700/api/server/self-upgrade \
  -H "Authorization: Bearer $RH_TOKEN" \
  -F binary=@./remote-hand-server \
  -F sha256=<digest>
```

（`$RH_TOKEN` 见下面的「鉴权」；这台机器上还没有账号时可以省掉那一行。）

响应里的 `restart` 有两种取值:

- `restarting`:这台服务端由 `up` 看着,几百毫秒后自行退出,supervisor 换成新二进制拉起来。
- `manual`:没人看着(例如直接 `remote-hand-server serve`),二进制已经换好了,但得你自己
  重启它才会生效。

换二进制的过程中,**终端、agent 运行、嵌入式 app 都不断**——它们本来就活在各自的进程组里,
只是底下的服务端换了一个。网页这边也不会自己刷新:websocket 重连时发现 `serverVersion` 变了,
只弹一条横幅让你自己点重新加载,免得在「什么都没丢」的那一刻把 composer 草稿和终端回滚缓冲
一起丢掉。版本号形如 `0.1.0+g<commit>`,同一个 crate 版本的两次构建靠这个后缀区分。

### 鉴权

本机账号 + bearer token。账号**按实例**存放在
`~/.local/share/remote-hand/instances/<实例>/users.json`(mode 0600),密码是
argon2id(m=64 MiB, t=3, p=1)的 PHC 串。

早先的设计是全机共用一份账号,理由是「一台机器上的多个实例是同一个人的多个视角,不是多个
租户」。这个前提在把某个实例交给别人的那一刻就不成立了:同一台机器上跑着两个实例,自己用的
`alice` 和开给另一个人的 `bob`,只为 `bob` 加的那一条账号会把**两个**服务端一起关进同一个
密码后面——自己的服务端从此挡在别人的密码后面,而且没有办法给两个人两套登录。所以账号跟着
实例走。

这不是沙箱:两个服务端跑在同一个操作系统账号下,`bob` 的账号照样读得到全部 `$HOME`。它买到
的只是「两个人、两个密码、可以单独吊销其中一个」。真要隔离,请开两个 Unix 账号或两台机器。

```bash
APP_INSTANCE=bob remote-hand-server user add bob     # 或写 --instance bob
remote-hand-server user add ada --instance alice     # 两次输入,不回显;非 tty 时从 stdin 读一行
remote-hand-server user list --instance alice
remote-hand-server user passwd ada --instance alice  # 顺带撤销该用户在**这个**实例上的会话
remote-hand-server user rm ada --instance alice      # 该用户在这个实例上的 token 立即失效
                                                     # 删最后一个用户账号要加 --yes(会先说清后果)
remote-hand-server setup-code --instance alice       # 再看一次服务端保存的一次性设置码
remote-hand-server open --instance alice             # 没有账号时:以这台设备主人的身份打开页面
```

不写 `--instance` 时用的就是服务端启动时那个 `$APP_INSTANCE`(默认 `default`);如果默认出来
的实例在本机根本没有目录,命令会直接拒绝并把现有实例列给你看——把账号加到没人在跑的实例上,
等于报告了成功却让真正在跑的那个服务端继续停在设置状态。

升级不会开门:某个实例第一次读自己的账号表时,会**一次性**继承原来全机那份账号
(`~/.config/remote-hand/state.db` 的 `users` 表,表空时回落到 `~/.config/remote-hand/users.json`)。
全机那份**只冻结、不删除**——回滚到旧二进制时它得还能找到账号、继续 fail-closed。代价写在
`crates/droppen-auth/src/users.rs` 的模块注释里:升级之后吊销的账号只会从实例里消失,回滚后旧
二进制仍然认它。这个方向是故意选的:它可能让一扇本该换锁的门还能被开,但绝不会让一扇门根本
没有锁。

#### 谁需要登录

| 实例的状态 | 浏览器怎么进来 |
|---|---|
| 有至少一个用户账号 | 登录 |
| 没有用户账号(桌面 App 的应用内部账号不算) | 在这台设备上用 `remote-hand-server open`(桌面 App 的实例:App 的「在浏览器中打开」);其他设备用一次性设置码建第一个账号(桌面 App 的实例没有设置码) |
| `APP_AUTH__ENABLED=false` | 什么都不问(⚠️ 仅供开发和测试,启动时会大声警告) |

**没有任何请求因为「从哪儿连进来」而被放行。** 从 127.0.0.1 连进来不代表坐在这台设备前:
`ssh -R`、frp、ngrok tcp、socat、Clash / Surge 的「允许局域网」这类 TCP 转发,会让陌生人的
连接以回环地址到达,`Host` 想写什么写什么。所以没有账号时,所有接口都要一个会话:没有会话的
请求只能碰状态接口、两条「进门」的接口(设置码、local-open)和 SPA 外壳——这就是**设置状态**。

**local-open(本机能力)**:服务端在 `instances/<实例>/control/` 下开一个 unix socket(目录
0700、socket 0600,连接时还核对对端 uid),只有运行服务端的那个系统用户够得着——也就是 AI CLI
以其身份运行、本来就能读一切的那个用户。`remote-hand-server open` 经这个 socket 要一个一次性
令牌(256 位随机,只能用一次,60 秒内有效,服务端只在内存里存它的 sha256),再让浏览器打开
`http://127.0.0.1:<端口>/#local-open=<令牌>`:令牌通过一个 0600 的跳转页交给浏览器,不出现在
任何进程的命令行里(别的系统用户 `ps` 看不到)。页面启动时先把令牌从地址里抹掉,再放进请求体
`POST /api/auth/local-open` 换成一个普通的长期会话,身份是 `local:owner`(这台设备的主人),
所以刷新和重启服务端都不掉。没有图形界面时 `open --print` 把链接打印出来;浏览器打开成功后链接
不再打印(输出可能被包装脚本、日志或 AI CLI 读到),打开失败时打印链接并以非零状态退出(桌面 App
据此改为打开普通页面)。网页上给出的 `open` / `setup-code` / `user add` 命令会带上这个服务端的实例
(`APP_INSTANCE=…`)和非默认的数据 / 配置目录,复制即可用于第二个实例或第二套安装。`open` 只信这台设备
自己服务端的回答:socket 所在目录必须是本用户的 0700 目录、对端 uid 必须是本用户、页面必须是
`127.0.0.1` / `[::1]` 上本实例记录的端口、跳转页必须是控制目录里本用户的普通文件,否则一律拒绝,
什么都不交给浏览器。页面地址取监听实际绑定的地址字面量,不用配置里的主机名(防局域网 DNS 冒充)。
所以只绑定在某一个局域网 / Tailscale 地址上的服务端(`APP_SERVER__HOST=100.x.y.z`),`open` 会拒绝:
那里用设置码,或者在设备上 `user add`。监听 `127.0.0.1`、`::1` 或全部地址(`0.0.0.0` / `::`)都可以用。

⚠️ 控制 socket 对**同一系统用户的任何进程**都可达——包括 AI CLI 自己,除非它的沙箱不让它连任意
unix socket。给 AI CLI 配沙箱时,请拒绝访问 `instances/<实例>/control/` 和 `/tmp/droppen-<uid>-*/`
(以及较早版本的服务端可能仍在使用的 `/tmp/remote-hand-<uid>-*/`)。
设置码文件 `instances/<实例>/setup-code` 同理。所以**桌面 App 的实例**(它永远处在设置状态:唯一的
账号 `droppen-app` 是应用内部账号)两样都不给:服务端不生成设置码,控制 socket 只回一句拒绝、不发
令牌。App 的「在浏览器中打开」改用它自己的登录经 HTTP 要一次性令牌
(`POST /api/auth/local-open/grant`,只认桌面 App 服务端上的应用内部账号),和以前一样要钥匙串里
那份密码才进得去。

只在**没有用户账号**
时可用:主人可以不要设置码直接建第一个账号,也可以把这台设备连到 Droppen、看到其他设备的副本
(主人就是链接的管理者);**第一个用户账号一建好,所有 `local:owner` 会话立刻作废**,从此处处
登录——有账号的安装和以前完全一样。

**应用内部账号**(`user add --app`;`user list --app` 列出;`user mark-app` 把已有账号转过去):
桌面 App 自己窗口的隐藏登录,名字是 `droppen-app`,密码随机、没人见过。它能登录,但**不算用户
账号**——不结束设置状态,`user list` 不列它,网页上不能改它的密码,也不能凭它看到其他设备。
桌面 App 的服务端没有凭据就进不去;同一台 Mac 上的浏览器要么用 App 的「在浏览器中打开」(App 用
自己的登录要一次性令牌,浏览器以主人身份打开页面),要么建一个用户账号。

**第一个用户账号**有三条路:

- 在设备上 `remote-hand-server user add <name>`——不需要设置码,能在这台机器上开 shell 的人
  本来就被信任;
- 用 `remote-hand-server open` 打开的页面(主人身份)里直接建——也不需要设置码;
- 在别的设备的浏览器里,用**一次性设置码**:服务端在没有用户账号时启动会生成一个(80 位随机,
  写成 4×4 组 Crockford base32,如 `7KQ2-M9XD-4HTB-W0RC`),存进 `instances/<实例>/setup-code`
  (0600),`remote-hand-server setup-code` 可以再看一次。**只有 stderr 是终端时才打印码本身**;
  launchd / systemd / nohup 的日志里只写「码在哪个文件」。

设置码:常数时间比较;只能用一次;实例一有用户账号(不管哪条路建的)就连内存带文件一起作废;
服务端退出时文件删掉;每次在没有账号的状态下启动都换新码;删掉最后一个账号后,运行中的服务端
几秒内生成新码。错码按来源地址(IPv6 按 /64)和全局两层计数:同一地址前 3 次免费,之后每错一次
等待翻倍(从 2 秒起);全局前 10 次免费,之后所有人都要等(从 1 秒起翻倍);上限 15 分钟,返回
`429` 和 `retryAfterSeconds`。来源地址取 socket 的,从不信转发头。全局限流被人故意打满时,出路是
`remote-hand-server open` / `user add`,或重启服务端(计数在内存里,重启还会换新码)。

删最后一个用户账号(`user rm … --yes`)前,命令会说清后果:实例回到设置状态,所有用账号登录的
浏览器都被登出。`remote-hand-server agent enroll`(含 `agent enroll -`)在实例没有用户账号时拒绝
执行,并提示先 `user add` 或用页面建账号;`APP_AUTH__ENABLED=false` 时也拒绝,服务端也不会启动
这台设备的 Droppen 连接。`agent enroll` 与 `agent unenroll` 都会获取实例锁:服务端正在运行时会拒绝
执行(请改用网页「设置」里的登录入口,或先停掉服务端再执行 CLI);用新注册码重新注册前,请先执行
`remote-hand-server agent unenroll`。

其他加固:`/api/*` 上浏览器标明 `Sec-Fetch-Site: cross-site` 或 `same-site` 的请求(别的网站、
别的端口的页面发来的,包括 `<img src>` 和 websocket)一律 403;`/api/*` 的回应带
`Cross-Origin-Resource-Policy: same-origin`;除 `/embed/{id}` 以外的回应都带
`X-Frame-Options: SAMEORIGIN` 和 `Content-Security-Policy: frame-ancestors 'self'`(防点击劫持);
不再无条件信任 `localhost:5180` / `:8700` 这几个开发用 Origin(`pnpm dev` 本来就走代理)。
websocket / 下载用的 ticket 绑定签发它的会话:会话被登出、撤销或账号被删,ticket 立刻失效;下载
ticket 只活 60 秒。

`APP_AUTH__ENABLED=false` 是给开发和测试留的口子:任何能连上端口的人拥有全部权限,服务端
每次以这种方式启动都会在 stderr 和日志里大声警告。

开门之后:

- `POST /api/auth/login` `{username, password}` → `{token, expiresAt, username}`。token 是
  32 字节随机数的 base64url(43 字符),**服务端只存 `sha256(token)`**(在
  `instances/<name>/state.db`,mode 0600),所以它自己也拿不出你的 token,
  「列出我的会话」这个接口在原理上就漏不了。
- 之后每个请求带 `Authorization: Bearer <token>`。有效期 **7 天绝对过期**,用它不会续期——
  滑动过期正是「泄漏一次 = 永久有效」的成因(攻击者自己的轮询就能把它续活)。
- 会话和账号都是**按实例**的:停掉 staging 实例不会把手机从 default 实例踢下线,给 staging
  加的账号也开不了 default 的门。
- 连续 5 次密码错误锁该账号 5 分钟。用户不存在 / 密码错 / 锁定中**返回完全相同的
  `401 {"error":"invalid credentials"}`**,并且都会跑一次 argon2 校验,时间上也分不出来——
  否则登录接口就成了「这台机器上有哪些账号」的查询接口。
- `GET /api/auth/status` 不需要 token,回 `{authRequired, setupRequired, authOff, user,
  desktopApp, platform, droppenPath, droppenEnv}`,前端靠它决定画登录页、设置页,还是直接进应用;`user`
  可能是账号名、`local:owner` 或 `cloud:<设备>`;`platform` 是服务端所在的系统(`darwin`、`linux`,
  同 `/api/settings`),桌面 App 的文案按它说菜单栏还是系统托盘;`droppenPath` / `droppenEnv` 是页面上命令的写法
  (二进制的路径,以及第二个实例 / 第二套安装要带的环境变量)。它是只读的:设置码由服务端启动时和之后每 3 秒的自检来生成
  或作废,不靠任何 `GET`。
  其余接口一律要:**`/openapi.json`、`/redoc`、`/scalar`、`/api/settings`、
  `/api/push/vapid`、self-upgrade 都不豁免**。
- `POST /api/auth/setup` `{code?, username, password}` 也不需要 token,只在设置状态下可用;
  带着 `local:owner` 会话时不要 `code`。成功时回和登录一样的 `{token, expiresAt, username}`,
  并作废所有 `local:owner` 会话;错误码 `invalid_account` / `code_required`(400)、
  `wrong_setup_code`(403)、`setup_done` / `name_taken` / `auth_off` / `no_setup_code`(409)、
  `too_many_attempts`(429,带 `retryAfterSeconds`)。
- `POST /api/auth/local-open` `{token}` 不需要 token:把 `remote-hand-server open` 给的一次性
  令牌换成 `local:owner` 会话;错误码 `invalid_local_open`(403)、`accounts_exist` /
  `auth_off`(409)。
- 豁免的只有四类:上面四条登录 / 设置相关的路由;CORS 预检(`OPTIONS`,浏览器本来就不带凭据);
  `/api/` 之外的 `GET` 静态资源(SPA 外壳与 assets——没有它就没地方输密码,但那三个文档
  路径被挖回去了);以及 `/embed/{id}/*`。
- 会话自己发通知那条路(`POST /api/notify`)**也不豁免**:它由本服务 spawn 出来的
  `rh-notify` 调用,凭据是 `crate::notify` 给每个会话签的无状态 keyed MAC(HMAC-SHA256),
  在 spawn 时注进环境。守卫在这一条路径上多认这一种凭据,认出来的是 `NotifyCaller` 而不是
  身份——它在别的任何路由上都换不到东西(实测:带着它打 `/api/settings` 依然 401)。
  这条路由会往外发 HTTP,所以开着它等于开一个垃圾通知中继;出站地址只来自服务端配置,
  请求体里没有 URL 可填,每个会话再压一层 10 分钟 6 条的限流。
- **websocket 与 `<img>` 带不了 header**,所以走 ticket:`POST /api/auth/ticket`
  `{scope: "ws"|"download"}` → `{ticket, expiresAt}`,附在 URL 上作 `?ticket=…`。
  `ws` 是**一次性**的、活 60 秒;`download` 可重复用、活 60 秒;各自只在自己那几条路径上
  认,换条路径就是废纸;签发它的会话一失效它就跟着失效。只有登录会话能签发。长期 token 永远不进
  URL。

> ⚠️ **`/embed/{id}/*` 是 capability URL,不在鉴权之内**:VS Code 服务端在这里说自己的协议,
> 路径不是本服务建模的。id 是 v4 uuid(122 位熵)且只能从鉴权后的 `GET /api/apps` 拿到,但
> **任何拿到这个 id 的人都能访问那个 app**。这是已知的残留风险。

> ⚠️ 鉴权不等于可以裸奔上公网:登录是明文 POST,token 也是明文 header。远程访问仍然应该放在
> TLS 反向代理 / SSH 隧道 / Tailscale 之后。默认绑定 `127.0.0.1`。

环境变量(服务端自己的是 `DROPPEN_*`;改名前的 `RH_*` / `REMOTE_HAND_*` 从 v0.2.135 起不再读,
请改用同值的 `DROPPEN_*` 名字,见 `crates/droppen-base/src/env.rs`):

- `APP_SERVER__HOST` / `APP_SERVER__PORT`:监听地址(默认 `127.0.0.1:8700`)。`APP_` 前缀与
  `__` 分隔是 gotcha 的配置约定。
- `APP_INSTANCE`:实例名(默认 `default`)。同一台机器跑多个 Droppen 服务端时各起一个名字,
  终端 shim / 运行记录 / 嵌入式 app **以及会话**的归属按实例隔离,互不认领:每个实例有自己的
  Claude config root(`instances/<name>/claude`),列表里只出现自己创建的会话,`~/.claude`
  作为 external 对所有实例可见。账号本身(machine 级 `state.db` 里的 `accounts` 表、每账号的额度目录)仍然共用。
- `APP_HOME_DIR`:会话与数据的发现根目录,默认 `$HOME`。
- `APP_AUTH__ENABLED`:**不设**和 `true` 一样,是默认(见上面「谁需要登录」的表)。`false`:
  关闭鉴权,任何能连上端口的人都有全部权限——**不安全,只供开发和测试**,启动时会大声警告。
- `APP_AUTH__SESSION_TTL_DAYS`:token 有效期,默认 `7`。绝对过期,不滑动。
- `APP_AUTH__LOCKOUT_ATTEMPTS` / `APP_AUTH__LOCKOUT_MINUTES`:连续失败多少次锁多久,
  默认 `5` / `5`;attempts 设 `0` 表示不锁。
- `APP_AGENTS__STATUS_WAITING_THRESHOLD_MINUTES`（配置 `[agents] status_waiting_threshold_minutes`）：会话在权限确认或提问上等待多久后发出 `waiting` 状态回执的服务端默认值，单位分钟，范围 `1..=1440`，默认 `5`；设 `0` 表示默认不发（未单独指定时间的订阅不发，自己在 `subscribe_status` 中传了 `waitingAfterSeconds` 的订阅照常发出）；超过 `1440` 时按 `1440` 截断并记录一条 `warn` 日志。
- `APP_AGENTS__STATUS_TURN_END_HOLD_MINUTES`（配置 `[agents] status_turn_end_hold_minutes`）：`reportTo` 的 `turn_end` 回执在等待子会话稳定时最多扣留多久，单位分钟，范围 `1..=1440`，默认 `5`（设 `0` 回落到默认 `5`；超过 `1440` 时按 `1440` 截断并记录一条 `warn` 日志）。旧键 `[agents] status_waiting_minutes`（`APP_AGENTS__STATUS_WAITING_MINUTES`）继续兼容：只写旧键时，以上两项均取旧键的值（旧键为 `0` 时默认不发 `waiting` 回执（单独传了 `waitingAfterSeconds` 的订阅照发）、扣留上限保持默认 `5`；超过 `1440` 同样按 `1440` 截断并记录 `warn` 日志）。
- `APP_AGENTS__STATUS_RECEIPT_MAX_DEPTH`（配置 `[agents] status_receipt_max_depth`）：无人参与的自动状态回执与跨会话消息链深度上限，默认 `100`，设 `0` 仅保留每对会话每分钟 6 条的速率限制。`subscribe_status` 的 `target` 传 `"*"` 可一次订阅本实例上所有可 `read_session` 且由 Droppen 驱动的会话（含之后新建的会话，不含自身），支持 `waiting`、`error`、`exit`（不支持 `turn_end`），并与单会话订阅、`reportTo` 默认回执叠加去重，按会话持久化在 `state.db` 中；`"*"` 与单会话订阅相互独立，对单个会话传 `[]` 不会停止通配订阅（需对 `"*"` 传 `[]` 退订）。通配订阅者归档期间不会收到投递尝试，取消归档后自动恢复。单会话与 `"*"` 订阅均支持可选参数 `waitingAfterSeconds`（整数秒 `10..=86400`，仅在 `events` 含 `waiting` 时可传，每 10 秒检查一次），生效优先级为：单会话订阅指定值 → 同订阅者的 `"*"` 指定值 → 服务端默认；不传则回落到下一级。修改时间对正在等的提问同样生效（已收过的不重发）；提问还开着时新订阅的会话超过其时间也会收到。若想更早收到向自己汇报的会话的 `waiting` 回执，同时保留默认的 `turn_end`、`error`、`exit`，请用 `"*"` 加 `waitingAfterSeconds`（对单个会话单独订阅会替换掉默认回执）。
- `APP_AGENTS__SCHEDULES`（配置 `[agents] schedules`）：会话能对本实例的定时任务做什么。`manage`（默认）可以查看、新建、修改、删除和立即运行；`read` 只能查看任务和运行记录；`off` 完全不能，也不提供这些工具。写成别的词按 `off` 处理并记一条警告。服务端每次请求都会检查，所以对已经打开的会话同样有效；已有的任务照常触发。会话建的循环任务，相邻两次至少隔 5 分钟，插件建的也一样；会话立即运行任务，计入 `max_scheduled_starts_per_hour`（默认每小时 60 次）；发消息的任务不算在内，另有上限，见 `APP_AGENTS__MAX_SCHEDULED_MESSAGES_PER_HOUR`。
  会话新建的任务，权限模式是危险的（`bypassPermissions`、`full-access`、`turbo`、`yolo` 等），或者 Droppen 不认识，任务会变成「待批准」；会话修改这类任务的提示词、目录、账号、权限、CLI、名称、结束条件，或让已完成、已到期的重新开始，也会退回「待批准」。待批准的任务到点不运行，立即运行也会被拒，直到有人在网页「设置 → 定时任务」顶部的「等你批准」分组里查看并批准，或登录后调用接口批准（`POST /api/schedules/{id}/approve`），或权限改成安全的。ACP agent 的权限模式由它自己定，Droppen 都不认识，所以会话只要写了就要批准，不写则不用。人自己新建或修改的任务不受影响。这一步防的是误建和被诱导，不是沙箱：以同一系统用户运行的进程本来就能改数据库或写 crontab；权限安全的任务，它的提示词仍可以让会话用 `start_session` 开一个危险权限的会话（`APP_AGENTS__APPROVALS` 为 `off` 时不行）。
  给已有会话发消息的任务不需要批准，不论目标是什么权限：任何会话本来就能用 `send_message` 发。待批准的任务改成发消息，就不再等批准；发消息的任务被会话改成危险权限的开会话任务，要重新批准，以前批准过也一样。
- `APP_AGENTS__APPROVALS`（配置 `[agents] approvals`）：会话能不能替人批准。`on`（默认）时，会话可以回答同一台电脑上别的会话的权限确认和提问（只能允许一次或拒绝，不能回答自己的），也可以用 `start_session` 指明一个跳过检查的权限模式来开会话。`off` 时这两件事都只能由人做。布尔值 `true`、`false` 也行；写成别的词按 `off` 处理并记一条警告。
  - **怎么关**：需要比 v0.2.162 更新的版本；v0.2.162 和更早的版本会忽略这个设置，也不报错。重启后看服务端日志，没有 `[agents] approvals is off` 这一行，就是没有生效。在那台电脑的 `~/configurations/application.toml` 里写下面两行（没有这个文件就新建），再重启 Droppen。终端、Claude Code 和 Codex 会话不受重启影响；别的 agent 正在跑的一轮会中断，下一条消息接着原会话继续。

    ```toml
    [agents]
    approvals = "off"
    ```

    重启方法：桌面 App（macOS、Linux）在菜单栏或系统托盘的菜单里选「退出 Droppen」再打开，有这个图标时只关窗口不算退出；安装脚本装的，macOS 用 `launchctl kickstart -k gui/$(id -u)/app.droppen.server`，Linux 用 `systemctl --user restart droppen`，带 `--system` 装的用 `sudo systemctl restart droppen`。生效后，服务端日志里有一行 `[agents] approvals is off`。引号不能省：`approvals = off` 不是合法的 TOML，服务端会起不来。
    服务端从它启动时所在的目录读这个文件，上面几种装法都是你的主目录，所以对你在这台电脑上从主目录启动的每个 Droppen 服务端都有效。环境变量 `APP_AGENTS__APPROVALS=off` 效果相同，并且优先于文件；但桌面 App 不会把任何 `APP_*` 变量交给它的服务端，只能用文件。
  - **关掉以后**：会话回答别人的权限确认或提问，允许和拒绝都会被拒（`403`），并被告知要由人处理；那条确认仍然开着，`list_pending` 照样能看到，人在网页和手机上照常回答。会话用 `start_session` 指明跳过检查的模式（`bypassPermissions`、`full-access`、`turbo` 等）或 Droppen 不认识的模式，也会被拒，什么都不会启动；不指明模式时照常用安全的默认模式。会话开 ACP agent 时，指明任何模式都会被拒：这些模式是 agent 自己定的，Droppen 不知道哪个会问人，有的 agent 的 `auto` 就是什么都不问；不指明就留在 agent 自己起始的模式。服务端每次请求都会检查，所以对重启前就开着的会话同样有效。每次拒绝都记进审计表（实例 `state.db` 的 `agent_audit_log`），一个会话每分钟最多记 20 条，超出时再记一条说明后面的没有记。
  - **定时任务**：会话建的危险任务，不管这里是开是关，都要等人批准（见上一条）。不指明模式的任务不用批准，用 ACP agent 时仍会切到它自己的 `auto` 模式（如果有）。
  - **它不是沙箱**，下面四件事拦不住：已经跳过检查的会话（你开的，或关掉之前别的会话开的）仍会照别的会话发来的消息做事；ACP agent 自己的设置让它一开始就不问的，在这里开的会话照样不问；会话仍能中断或归档别的会话，对方开着的确认会随之作废，但不会因此放行；以同一系统用户运行的程序，包括会话自己执行的命令，本来就能改这个文件或数据库。
- `APP_AGENTS__MAX_SCHEDULED_MESSAGES_PER_HOUR`（配置 `[agents] max_scheduled_messages_per_hour`）：所有定时任务合计，每小时最多给同一个会话发多少条消息，默认 `120`，设 `0` 不限。按收消息的会话计算，一个会话反复叫醒自己，不会占用别人的额度。超过上限的那次记为失败，写明原因，并照常触发手机的失败提醒。失败通知也是这样的一条消息，同样计数。同一个任务给同一个会话另有每分钟 6 条的固定上限。
- `DROPPEN_ALLOWED_ORIGINS`:逗号分隔的额外可信 Origin;与请求同 host 的 Origin 自动信任。
- `DROPPEN_ALLOWED_HOSTS`:逗号分隔的额外主机名(端口忽略)。服务端只回答发给这些名字的请求
  (看 `Host`,所有路径):IP 地址、`localhost` 和 `*.localhost`、只有本地网络才给的名字
  (不带点的单个名字如 `mymac`,以及 `*.local`、`*.lan`、`*.home.arpa`、`*.internal`、tailnet 的
  `*.ts.net`)、`APP_SERVER__HOST` 配的名字、`DROPPEN_ALLOWED_ORIGINS` 里的主机,再加这里列的。
  别的名字一律 `403`,所以经反向代理 / 隧道用自己的域名访问(Caddy、Traefik、Cloudflare Tunnel
  会把公开域名原样转过来)时要把那个域名写进来;`*` 表示任何名字都回答(以前的行为)。本地网络的
  名字由这个网络自己的名字解析决定,所以同一网络里能控制名字解析的设备仍能访问不需要会话的那几个
  接口(登录、首次设置、状态);其余一切都要会话。
- `DROPPEN_IDLE_TIMEOUT_MS`:一次 agent 运行「多久没有任何进展」才判定为卡死并终止(默认
  20 分钟)。进展 = CLI 有输出,或会话 transcript 文件仍在增长;**运行时间本身不设上限**,
  长时间的 agentic 任务不会被打断。

固定上限(不可配置,写死在代码里):

- 同时存在的终端数上限 64(含已退出但尚未回收的);超出时 `POST /api/terminals` 返回
  `429 {"error":"too many terminals"}`。
- 单个终端 websocket 客户端的待发送积压上限 4 MiB;超过说明该客户端已经不再读取,
  服务端会发一帧 `[client too slow]` 并关掉它——pty 读取线程绝不为任何一个浏览器标签页阻塞。
- 上传大小:`POST /api/fs/upload` 200 MiB,`POST /api/uploads`(消息附件)100 MiB。
- websocket 心跳:服务端每 30s 发一次 Ping,90s 内没有收到任何帧(浏览器会自动回 Pong)
  即断开——用来回收睡眠的笔记本、失效的 NAT 映射留下的死连接。

## macOS 裸机部署

日常使用推荐 Droppen 桌面 App（`Droppen-<version>.dmg`，与下面的发布包在同一个发布页；源码、构建与签名见
[`desktop/`](../desktop/README.md)）。
下面是服务端安装，用于后台或无界面运行。

一条命令装好（下载、校验 SHA-256、建本地账号、注册 launchd、打开页面），重跑即原地升级：

```bash
curl -fsSL https://droppen.app/install.sh | sh
```

`droppen.app/install.sh` 直接给出 Droppen Hub 构建时所用那次发版的 `install.sh`，与那次发版里的文件逐字节相同
（`https://github.com/getdroppen/droppen/releases/download/<tag>/install.sh`；它的 sha256 见
`https://droppen.app/.well-known/droppen-build` 的 `install_sh`），不再跳转；源码是
[`scripts/install.sh`](../scripts/install.sh)。二进制只从本仓库的
[Releases](https://github.com/getdroppen/droppen/releases) 下载，hub 不分发任何二进制（v0.2.126 及以前的发版在
[getdroppen/releases](https://github.com/getdroppen/releases)）。公开发布包由 GitHub Actions（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）
从本仓库的源码构建（公开发行版；macOS aarch64 + x86_64 + universal、Linux、桌面 App），每个文件都附
构建来源证明，可以用 `gh attestation verify <文件> --repo getdroppen/droppen --signer-workflow getdroppen/droppen/.github/workflows/release.yml --source-ref refs/tags/<版本>` 验证
（[`docs/releasing.md`](releasing.md)）。它用的仍是 [`scripts/release-public.sh`](../scripts/release-public.sh)
和 [`scripts/publish-release.sh`](../scripts/publish-release.sh)：先建草稿、把桌面 App 的 `latest.json`
（没有新桌面 App 时沿用当前最新版本里的那份，连同它的 DMG）最后上传，然后才发布并标为最新版本
（[`desktop/SIGNING.md`](../desktop/SIGNING.md)「Making a release」）。安装脚本用
`default` 实例和 launchd 标签 `app.droppen.server`（见下文[开机自启](#开机自启launchd)），发现本机
已有别的 Droppen（remote-hand）服务（名字或 plist 里带 `remote-hand` / `droppen` 的 launchd 任务、
systemd 单元）只列出、不碰。

**Linux 与无界面设备**用同一条命令（x86_64 / aarch64，glibc ≥ 2.28）：装成 systemd 用户服务
`droppen.service`（`KillMode=process`，终端和 agent 跨重启存活；登出后仍要运行需
`sudo loginctl enable-linger $USER`），没有 systemd 用户会话时只打印手动启动命令；`--system`
用 sudo 写一个开机启动、以当前用户运行的系统服务。带上 droppen.app 上「我的设备 → 添加可运行 AI
的设备 → 显示一次性注册码」给的注册码，就直接把这台设备加入账号，全程不需要浏览器：

```bash
curl -fsSL https://droppen.app/install.sh | DROPPEN_CODE=<code> sh
```

注册码只从环境变量 `DROPPEN_CODE` 或 `--code -`（在终端里输入、不回显）读取，从不放在命令行上；
脚本再经 stdin 交给 `remote-hand-server agent enroll -`，所以不出现在任何进程的参数里。登录账号和
入网都先用下载好、尚未替换的新二进制完成，失败时设备保持原样；替换后标记 `restart=1`，直到服务
真正重启进新版本。没有显示器时不打开浏览器，本地页面只给出经 SSH 隧道访问的端口。Linux 二进制由
[`scripts/build-linux-in-container.sh`](../scripts/build-linux-in-container.sh) 在固定版本的镜像里用
cargo-zigbuild 构建（对 glibc 2.28 链接）：发版时由 `release.yml` 运行，在本机兜底时由
[`scripts/build-linux.sh`](../scripts/build-linux.sh) 放进一次性 pod（集群由 `DROPPEN_K8S_CONTEXT`、
`DROPPEN_K8S_NAMESPACE` 指定）；打包后在 Debian 10 容器里冒烟测试
（[`.github/scripts/smoke-linux.sh`](../.github/scripts/smoke-linux.sh)）。

**可选：网页里的 VS Code。** 侧栏「+」→ `vscode` 用 [code-server](https://github.com/coder/code-server)
在浏览器里打开 VS Code，Droppen 不会替你安装它。要用的话，把 code-server 装在服务端所在的设备上
（装法见 [code-server 的安装说明](https://coder.com/docs/code-server/install)），并且装在服务端的
`PATH` 能找到的目录里：安装脚本设置的服务（launchd agent 或 systemd 用户服务）和桌面 App 启动的
服务端，`PATH` 里都有 `~/.local/bin`，code-server 的独立安装（`--method=standalone`）正好装在这里；
运行安装脚本时用 `DROPPEN_SERVICE_PATH=…` 可以指定别的 `PATH`。服务端每次打开编辑器时才去找
`code-server`，装好后不用重启；找不到时，网页会提示缺少 code-server，并给出安装说明的链接。
目前 my.droppen.app 上还不能使用嵌入式 VS Code，请在桌面应用或设备本地地址里打开。

手动安装：前端已经嵌进可执行文件里，**整个服务端就是这一个文件**，不装
运行时、不装依赖。从 [Releases](https://github.com/getdroppen/droppen/releases) 下载
`droppen-<tag>-macos-aarch64.tar.gz`（Apple Silicon；Intel 用 `-x86_64`，两者通用的是 `-universal`）。
包里的 `droppen` 和 `remote-hand-server` 是同一个文件（硬链接）、同一个程序；旧名字的
`remote-hand-<tag>-…tar.gz`（只有 `remote-hand-server`）给旧版安装脚本用，至少发到 2027-01-31：

```bash
curl -fsSL -O https://github.com/getdroppen/droppen/releases/latest/download/droppen-<tag>-macos-aarch64.tar.gz
shasum -a 256 -c <(curl -fsSL https://github.com/getdroppen/droppen/releases/latest/download/SHA256SUMS \
  | grep droppen-.*-macos-aarch64)

mkdir -p ~/.local/share/remote-hand/bin
tar -xzf droppen-<tag>-macos-aarch64.tar.gz -C ~/.local/share/remote-hand/bin droppen
mv ~/.local/share/remote-hand/bin/droppen ~/.local/share/remote-hand/bin/remote-hand-server
ln -sf remote-hand-server ~/.local/share/remote-hand/bin/droppen
~/.local/share/remote-hand/bin/remote-hand-server up -- serve
```

**文件名不能改**：supervisor 认的是 `<data>/bin/remote-hand-server` 这个固定路径（自我更新和
`.prev`/`.bad` 回滚阶梯也只换它）；`droppen` 是旁边指向它的符号链接，平时敲的命令用它
（`~/.local/share/remote-hand/bin/droppen user add <名字>`），升级后跟着指向新的二进制。别把
`droppen` 做成硬链接或复制件，否则自我更新之后它还是旧版本。跑起来后打开 <http://127.0.0.1:8700>。

用 `up -- serve` 而不是裸 `serve`：自我更新要靠它换二进制后
把新的拉起来，回滚阶梯和孤儿回收也都在它手里。裸 `serve` 也能跑，只是自我更新只会告诉你
`manual`，得自己重启。

> **Gatekeeper**：用浏览器下载的压缩包会被打上 `com.apple.quarantine` 扩展属性，解出来的
> 二进制一跑就被拦（"cannot be opened because the developer cannot be verified"）。清掉即可；
> 上面用 `curl` 下载则**不会**带这个属性，也就无需处理：
>
> ```bash
> xattr -d com.apple.quarantine ~/.local/share/remote-hand/bin/remote-hand-server
> ```

### 开机自启（launchd）

上面的安装脚本在 macOS 上把服务端装成 launchd user agent `app.droppen.server`
（`~/Library/LaunchAgents/app.droppen.server.plist`）：登录时启动，退出了由 launchd 重新拉起；
跑的是 `~/.local/share/remote-hand/bin/remote-hand-server up -- serve`，实例 `default`，只监听
`127.0.0.1`，端口从 8700 起找第一个空闲的（`DROPPEN_PORT` 可改起点，升级时沿用上次的端口）。
日志在 `~/Library/Logs/Droppen/server/default.log` 和 `default.err.log`（目录 0700、文件 0600，
只有你自己能读：里面会写设置码在哪个文件）。旧位置 `~/Library/Logs/remote-hand/` 的日志会
复制过来，旧目录保留到这次卸载。只做自更新（不重跑安装脚本）时，服务单元和日志路径不会变，
仍写旧目录；重跑安装脚本后才切到新目录。

```bash
launchctl print gui/$(id -u)/app.droppen.server          # 状态
launchctl kickstart -k gui/$(id -u)/app.droppen.server   # 重启
tail -f ~/Library/Logs/Droppen/server/default.log        # 日志
launchctl bootout gui/$(id -u)/app.droppen.server        # 停掉（下次登录还会启动）
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/app.droppen.server.plist  # 再启动
curl -fsSL https://droppen.app/install.sh | sh -s -- --uninstall   # 停掉并卸载，数据保留
```

plist 由安装脚本生成，别手改：重跑安装脚本时它会按当前设置重写这个文件，有变化就带着新设置
重启服务。手动安装的服务端不带开机自启，安装脚本也不接管它（发现不是自己装的二进制或数据就
停下，什么都不改）；要自己写 plist 的，照着 [`scripts/install.sh`](../scripts/install.sh) 里
`launchd_write` 生成的那份写。其中有两个键值得单独讲：

- **`AbandonProcessGroup=true`**——macOS 上最关键的一行。不加的话，job 一停 launchd 就把整个
  进程组杀干净，而那正是终端 shim、嵌入式 app 本该**活下来**的时刻，一次自我更新会顺手带走你
  开着的所有终端。（这些子进程本来就 `setpgid(0, 0)` 脱离了 job 的进程组，所以它更像是保险，
  但很便宜。背景见 `crates/droppen-instance/src/instance.rs` 的模块注释。）
- **`PATH`**——launchd agent 不读你的 shell profile，默认只有
  `/usr/bin:/bin:/usr/sbin:/sbin`，于是 `claude` / `codex` / `node` 全都找不到，会话一起就报
  command not found。安装脚本写进去的是你运行它时 shell 里的 `PATH`，后面再补上常见目录
  （`~/.local/bin`、`/opt/homebrew/bin`、`/usr/local/bin` 等）；之后装了新工具或换了 node 的
  版本管理器，重跑一次安装脚本就会刷新，也可以用 `DROPPEN_SERVICE_PATH=…` 直接指定。

### 与自我更新的关系

升级就是从新版 release 里解出二进制，`POST /api/server/self-upgrade`
传上去（见[上一节](#自我更新)）。注意 `sha256` 字段要的是**二进制自己**的摘要，
`SHA256SUMS` 里记的是 tar 包的，别搞混：

```bash
tar -xzf droppen-<new-tag>-macos-aarch64.tar.gz droppen
curl -sS -X POST http://127.0.0.1:8700/api/server/self-upgrade \
  -F binary=@./droppen \
  -F sha256=$(shasum -a 256 ./droppen | cut -d' ' -f1)
```

服务端会先让新二进制自证 `--version` 和 `preflight` 都能过，再原子换上、优雅退出，由 `up`
拉起新的——终端和正在跑的 agent 全程不断。旧的留成 `.prev`，坏了自动回滚。所以装完这一次
之后，后续升级不必再碰 `~/.local/share/remote-hand/bin/`，也不必重启 launchd job。

发版：服务端的 tar 包（macOS、Linux）、桌面 App 的 DMG、安装脚本和 `SHA256SUMS` 都发布在
本仓库的 [Releases](https://github.com/getdroppen/droppen/releases)，由 GitHub Actions 从本仓库构建并发布，
每个文件都附构建来源证明（[`docs/releasing.md`](releasing.md)）。新装和升级都可以直接（重）跑
`curl -fsSL https://droppen.app/install.sh | sh`。二进制的版本号形如 `0.1.0+g<commit>`：构建时
取环境变量 `DROPPEN_BUILD_REV`，没有就用 `git rev-parse --short HEAD`
（树里有未提交的改动时加 `-dirty`）。自我更新正是靠这个后缀区分同一个 crate 版本的两次构建，
所以在没有 `.git` 的源码目录里构建时请自己传 `DROPPEN_BUILD_REV`，否则版本号只有光秃秃的 `0.1.0`。

## 自己运行中继

`droppen-relay` 是一个静态进程：不要数据库，也不写文件（除非用 `DROPPEN_RELAY_STATE_DIR` 指一个卷来存它的钥）。
在仓库根目录构建镜像、生成钥，放在终结 TLS 的反向代理后面运行：

```sh
docker build -f crates/droppen-relay-core/Dockerfile -t droppen-relay .
docker run --rm droppen-relay droppen-relay keygen   # 打印 DROPPEN_RELAY_KEY=…（保密）
docker run -p 8080:8080 \
  -e DROPPEN_RELAY_HUB=https://<Hub 的源> \
  -e DROPPEN_RELAY_ORIGIN=wss://<这个中继对外的源> \
  -e DROPPEN_RELAY_KEY=<上面的钥> \
  -e DROPPEN_RELAY_REGISTRATION_TOKEN=<Hub 为这个中继发的一次性令牌> \
  -e DROPPEN_RELAY_TRUST_PROXY=railway \
  droppen-relay
```

改名前的 `RH_RELAY_*` 名字从 v0.2.135 起不再生效：请改用同值的 `DROPPEN_RELAY_*` 名字。

注册令牌只在第一次启动时被 Hub 接受一次；之后也请留着它，因为中继的 id 就取自它，或者改设 `DROPPEN_RELAY_ID`。
中继按地址限流，要拿到每个客户端自己的地址：放在反向代理后面时设 `DROPPEN_RELAY_TRUST_PROXY=railway`，并让代理用客户端的地址
**覆盖** `X-Real-IP`（不能把客户端自己带来的值传进来）；在 Fly.io 上设 `fly`（`Fly-Client-IP`）。不设时中继用连接的地址，
放在代理后面就是代理的地址，所有客户端共用一个。

所有变量见 [`crates/droppen-relay-core/src/config.rs`](../crates/droppen-relay-core/src/config.rs)，中继与 Hub 之间的协议见
[`docs/relay-and-plans.md`](relay-and-plans.md)。中继只按自己的 Hub 签发的票配对通道，所以它只服务注册它的那个 Hub
的账户。droppen.app 只列出它自己运行的中继，暂不接入别人运行的中继。

### 给中继换对外的源

中继对外的源（`DROPPEN_RELAY_ORIGIN`）可以改，顺序如下：

1. 先让**新**的源能到这个中继（DNS 和 TLS），旧的源仍然可用。Hub 要先在新的源上做证明才会采用它，客户端此时还在用旧的。
2. 再把 `DROPPEN_RELAY_ORIGIN` 改成新的源并重启中继。中继签入后把自己的源告诉 Hub（`meta`）；Hub 在新的源上取 `/v1/relay-id`，
   用它钉住的钥验证，通过后更新目录，设备和 agent 从目录里拿到新的源。
3. 没有任何人再连旧的源之后，再撤掉它。

第 2 步之后有一小段空窗：重启后的中继拒绝指名旧源的签入，仍拿着旧源的客户端要等重新取到目录才能连上。若 Hub 证明不了新的源，
它保留旧的，中继在日志里打一条警告「the Hub kept this relay's old origin」：空窗会一直持续到你让新的源能到中继并重启它，
或者把旧的源改回去。中继与 Hub 之间的链路这期间不会断。同一次签入也告诉 Hub 这个中继是哪个发布版本。

## 安全边界

- droppen.app 上的网页由闭源的 Hub 下发。它是 `web/` 的可复现构建，每次发版附带逐文件哈希清单；`node scripts/verify-web.mjs` 检查站点此刻下发的字节是否与之相同。它证明不了有针对性的一次性投递，高保障请用本机界面。见 [`docs/web-integrity.zh-CN.md`](web-integrity.zh-CN.md)。
- 裸机运行只绑定 `127.0.0.1`；公网部署请置于反向代理/隧道之后并自行加鉴权层。
- 跨源请求默认拒绝（同 host 与白名单 Origin 除外），防 CSRF 读写。
- 文件 API 限制在 home 目录内；上传不覆盖已有文件。
- ACP 的文件守卫是纵深防御，不是隔离边界：它只拦 agent 经 ACP 文件通道（`fs/read_text_file`、`fs/write_text_file`）的读写，拒绝 Droppen 的 config 与 data 目录（uploads 除外）。agent 经 ACP 终端（`terminal/*`）让 Droppen 执行的命令同样不受它约束；agent 若自带文件或终端工具（不走这个通道），也以运行它的用户身份拥有同样的文件权限。两者都能读到这些目录；额外 MCP 服务器的凭据与 Droppen 现有的账号凭据处在同一个信任边界内。agent 可能按它自己的规则先询问，Droppen 不强制；Turbo 模式下 agent 以不询问的方式启动。
- `stdio` 额外 MCP 服务器的托管进程，环境里有三样：Droppen 服务启动时继承的环境变量，去掉 Droppen 内部的变量和 `CLAUDE`、`ANTHROPIC` 开头的变量；为这个服务器配置的环境变量；一个标记本次运行的变量，它不是机密。检查连通性时临时启动的进程，除了没有这个标记，环境与此相同。以同一系统用户运行的任何程序都能读到这个环境（`/proc/<pid>/environ`、`ps eww`），包括 agent 经 ACP 终端执行的命令和它自带的工具。ACP 文件守卫只拒绝经文件通道读 `/proc`。
- 常驻 claude 用 `--permission-prompt-tool stdio` 启动后，**所有**本来会弹给终端用户的权限确认（写 workspace / `--add-dir` 之外的文件、`.git/config`、`.claude/settings.json`、ask 规则、沙箱联网、连续被拦后的兜底确认……）都会以 `can_use_tool` 请求发到服务端。Droppen **一律当场拒绝**（`behavior: deny`，消息说明是 Droppen 不做交互式授权），行为与以前 `--permission-mode auto` 下静默拒绝一致；网页只会被问到 agent 自己提的 `AskUserQuestion`，从不替你批准任何权限。`EnterPlanMode` / `ExitPlanMode` 用 `--disallowedTools` 关掉：进入计划模式无需确认，而退出计划模式本身是一个权限确认、会被上面的规则拒绝，模型会把自己锁在只读的计划模式里。
- `POST /api/server/self-upgrade` 会**替换这台机器接下来运行的程序**。在一个本来就无鉴权、
  能读写 `$HOME`、能开交互式 shell 的端口上，它并不算新增能力——打得到这个端口的人早就能以
  同一个用户执行任意命令了——但它确实新增了**持久化**：换上去的二进制留在卷里，重启还在。
  所以结论和第一条一样，只是更硬：这个端口必须待在带认证的反向代理 / SSH 隧道 / 私有网络
  之后，切勿直接绑公网。同源检查对这个路由同样生效，用户随手打开的网页 POST 不进来。

## 参与贡献与安全

贡献须知见 [`CONTRIBUTING.md`](../CONTRIBUTING.md)：每个提交都要 `Signed-off-by:`（DCO，`git commit -s`），
每个 PR 都有一项必须通过的检查（DCO GitHub App 或同等的必需状态检查）核对它，缺了就不能合并；PR 以
squash 方式合并，合并后的提交信息保留各个提交的 `Signed-off-by:` 行。安全漏洞请按
[`SECURITY.md`](../SECURITY.md) 私下报告，不要开公开的 issue。

## 许可证

Copyright (C) 2026 Kilerd。

- **应用**以 [GNU Affero General Public License v3.0 only](../LICENSE)（AGPL-3.0-only）授权：
  本机程序（`crates/droppen-server/` 的根 crate `remote-hand-server`，即 `droppen`，含 agent 和本机网关）、
  桌面 App（`desktop/`）、网页（`web/`）和中继程序 `droppen-relay`。
- **协议与库 crate**——`droppen-proto`、`droppen-relay-core`（库）、`droppen-client`、`droppen-devkit`——以及插件 SDK
  （`packages/plugin-sdk`、`crates/droppen-plugin-sdk`）以 `MIT OR Apache-2.0` 授权，
  二选一；许可证全文在各自目录的 `LICENSE-MIT` 和 `LICENSE-APACHE` 里。闭源的 Droppen Hub
  只链接这一类 crate。

公开发布包里附带 `LICENSE` 和 `THIRD_PARTY_NOTICES`（由
[`scripts/release-public.sh`](../scripts/release-public.sh) 用 cargo-about 和
[`scripts/notices/`](../scripts/notices) 生成，许可证白名单见 [`about.toml`](../about.toml)）。网页的每次构建都在
`/THIRD_PARTY_NOTICES.txt` 提供其中 npm 包的许可证（droppen.app 上也是），公开页面的页脚有链接
（[`web/build/third-party-notices.mjs`](../web/build/third-party-notices.mjs)）。
