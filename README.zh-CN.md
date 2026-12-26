# Droppen

[English](README.md) | 简体中文

**用手机操作 Claude Code、Codex 和其他编程 agent。** agent 在你自己的 Mac 和 Linux 上运行，也可以用任意浏览器操作。用 API Key、自定义网关，或装在没有屏幕的服务器上，都可以。

只在一台电脑上用，免费，不用注册。注册免费账户后，最多可以连接三台电脑，再加上你的手机。从[快速上手](docs/quickstart.md)（英文）开始，或直接[下载应用](https://www.droppen.app/download)。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/app-zh-CN-dark.webp">
  <img src="docs/readme/app-zh-CN-light.webp" alt="Mac 上的 Droppen：Claude Code 和 Codex 的会话列表，以及一个正在等你回答的会话">
</picture>

## 能做什么

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/phone-zh-CN-dark.webp">
  <img src="docs/readme/phone-zh-CN-light.webp" width="380" align="right" alt="手机上的 Droppen：所有设备上需要你处理的会话，以及一个会话里的提问">
</picture>

- **哪些会话需要你，跨电脑一起看。** 正在问你、有未读回复和还在运行的会话，会汇总在一个列表里。打开某台电脑，可以看到它的全部会话。
- **在手机上介入。** 在 agent 运行时补充消息，或者让它停下。Claude Code 可以向你提问，运行命令前也可以先问你。[每种 agent 会问你什么](docs/quickstart.md#what-each-agent-asks-you)（英文）各不相同：Codex 大多在自己的沙箱里直接运行，不会问你。会话需要你、完成或失败时，会通知你。
- **用自己的 API Key 或网关。** 给 Claude Code 或 Codex 配一组环境变量，再选择哪些会话使用它。
- **装在没有屏幕的服务器上。** 在 Linux 上，Droppen 会安装成 systemd 服务。
- **让会话互相配合。** 一个会话可以在同一台电脑上新开另一个会话，把活交给它，再读取结果。[详见下文](#会话之间的协作)。
- **定时任务。** 到点自动运行一条指令，可以只运行一次，也可以重复。
- **终端和文件。** 在对话旁边打开这台电脑的终端，浏览文件。
- **电脑离线时也能看。** 最近的会话仍可查看；发消息要等电脑重新上线。

除了 Claude Code 和 Codex，Droppen 还支持 Antigravity，以及任何支持 [Agent Client Protocol](https://agentclientprotocol.com)（ACP）的 agent，例如 OpenCode。

<br clear="right">

## 和官方远程功能有什么不同

如果你只用一家的订阅，官方的远程功能可能就够了。Droppen 适合官方功能之外的用法：API Key 和网关、Linux 服务器，或者同时使用几种 agent。

| | Droppen | Claude Code [Remote Control](https://code.claude.com/docs/en/remote-control) | Codex [remote connections](https://learn.chatgpt.com/docs/remote-connections) |
|---|---|---|---|
| **支持的 agent** | Claude Code、Codex、Antigravity 和 ACP agent | Claude Code | Codex |
| **agent 用什么登录** | agent 自己的登录、API Key 或网关 | Claude Pro、Max、Ultra、Team 或 Enterprise 套餐 | 能使用 Codex 的 ChatGPT 账户 |
| **运行在哪里** | Mac、Linux 桌面，或没有屏幕的 Linux 服务器 | 运行 Claude Code 的电脑 | 运行 ChatGPT 桌面应用的 Mac 或 Windows 电脑，也可以通过 SSH 打开项目 |
| **从哪里操作** | 任意浏览器，或 Mac、Linux 上的 Droppen 应用 | claude.ai/code，或 iOS、Android 上的 Claude 应用 | iOS、Android 上的 ChatGPT 应用，或另一台 Mac、Windows 电脑上的 ChatGPT 桌面应用 |

后两列的内容来自表头链接的官方文档，查看日期为 2026 年 12 月 25 日。

## 安装

把 Droppen 装在运行 agent 的电脑上。手机不用安装任何东西，在浏览器中打开 [my.droppen.app](https://my.droppen.app) 即可。

- **Mac**（macOS 13 及以上，支持 Apple 芯片和 Intel）：[下载应用](https://www.droppen.app/download)。
- **Linux 桌面**（x86_64 或 aarch64，glibc 2.35 及以上）：从[最新发布](https://github.com/getdroppen/droppen/releases/latest)下载 `.AppImage` 或 `.deb`。
- **Linux 服务器，或没有屏幕的 Mac：**

  ```sh
  curl -fsSL https://droppen.app/install.sh | sh
  ```

- **Windows：** 目前没有 Windows 版。可以在开启了 systemd 的 WSL 中运行服务端，也可以在 Windows 的浏览器中使用你的其他电脑。

[快速上手](docs/quickstart.md)（英文）会带你开始第一个会话，再配置 API Key 和手机。升级、卸载和[校验下载的文件](docs/install.md#verify-a-download)，见[安装说明](docs/install.md)（英文）。

## 会话之间的协作

Droppen 启动的每个会话都自带一组工具，可以和同一台电脑上的其他会话配合。例如，你可以让一个 Claude Code 会话叫 Codex 会话去跑测试，再把结果报回来。会话之间还可以互相读取内容、发消息和设置定时任务。

这些操作有限制，也有记录：

- 一个会话每分钟最多给另一个会话发 6 条消息；默认每小时最多新开 10 个会话。
- 来自其他会话的消息会标明来源。会话新开了什么、发了什么、替谁作了回答，都会记入日志。
- 会话创建的定时任务，如果会用跳过权限确认的方式启动 agent，要等你批准后才会运行。

**同一台电脑上的会话可以替对方作决定。** 一个会话可以回答另一个会话的权限请求，但不能回答自己的；只能允许一次或拒绝，并且会留下记录。会话如果明确要求，也可以用跳过权限确认的方式新开会话。详见[快速上手第 5 节](docs/quickstart.md#5-let-sessions-work-together)（英文）。

## 安全

- **agent 在你的电脑上运行，使用电脑上的文件。** 只在一台电脑上使用时，不需要 Droppen 账户，也不连接任何 Droppen 服务。
- **设备之间端到端加密。** 登录之后，由我们运营的服务 **Droppen Hub** 管理你的账户，**中继**服务器在你的设备之间转发加密数据。两者都没有解密所需的密钥。
- **登录后会上传会话的加密副本，** 这样电脑关机时，手机也能查看。副本包含你的提示、agent 的回复、命令输出，以及会话中出现的文件内容。代码仓库本身不会上传。只有通过 Droppen 开始的会话会上传，免费账户保留最近 7 天。目前应用里还没有关闭上传的设置。
- **只有你批准的设备才能加入。** 新手机或新浏览器要经你已有的设备批准，或者使用你的恢复词。
- **Hub 和中继能看到元数据。** Hub 能看到你的邮箱和 IP 地址、设备和浏览器的类型、设备何时在线、哪台设备读取了哪台电脑的数据，以及它保存的加密数据的大小和时间。中继能看到经它转发的每条实时连接的大小和时间。两者都看不到对话、终端内容，也看不到文件名和文件内容。[完整清单](docs/security-model.md#what-holds)（英文）
- **Droppen Hub 不开源。** 本机程序、桌面应用、网页应用和中继都在本仓库开源。droppen.app 目前只使用自己运营的中继。
- **Droppen 目前是测试版。** 加密设计经过内部安全评审，尚未进行外部审计。
- **在浏览器中使用时，你需要信任当次加载的网页。** 如果要求更高，请使用桌面应用或本机页面。

更多内容见[安全模型](docs/security-model.md)（英文）和[加密设计说明](https://www.droppen.app/security)。

## 目前的限制

- 手机上通过浏览器使用，没有 App Store 或 Google Play 应用。在 iPhone 上，要先把 Droppen 添加到主屏幕才能收到通知。
- Droppen 会显示 agent 改了什么，但不会创建 Git worktree，也不能评审 PR。
- 桌面应用可以列出你其他电脑上的会话，但在那里只能查看。要操作它们，请在 my.droppen.app 中打开那台电脑。
- 只有同一台电脑上的会话才能互相配合。
- Droppen 里可以打开 VS Code，但要[自己安装 code-server](docs/install.md#optional-vs-code)（英文），而且在 my.droppen.app 上还打不开。
- 免费账户在设备数、离线历史和中继流量上有[限额](https://www.droppen.app/pricing)。限额更高的付费套餐尚未开售。

## 文档

- [快速上手](docs/quickstart.md)（英文）
- [安装、升级与卸载](docs/install.md)（英文）
- [完整中文手册](docs/manual.zh-CN.md)
- [安全模型](docs/security-model.md)（英文）
- [开发](docs/development.md)（英文）：仓库里有什么、从源码构建、运行测试
- [插件](docs/plugins/runtime.md)（英文）
- [Hub API](docs/hub-api/README.md)（英文）：本仓库代码与 Droppen Hub 之间的契约
- [运行中继](docs/relay.md)（英文）
- [参与贡献](CONTRIBUTING.md) · [报告安全漏洞](SECURITY.md)（英文）

## 许可证

Copyright (C) 2026 Kilerd。

- **应用**以 [GNU Affero General Public License v3.0 only](LICENSE)（`AGPL-3.0-only`）授权：本机程序（`crates/droppen-server/`）、桌面应用（`desktop/`）、网页应用（`web/`）和中继程序（`droppen-relay`）。
- **协议与库 crate**（`droppen-proto`、`droppen-relay-core`、`droppen-client`、`droppen-devkit`）和**插件 SDK**（`packages/plugin-sdk`、`crates/droppen-plugin-sdk`）以 `MIT OR Apache-2.0` 授权，二选一；许可证全文在各自目录的 `LICENSE-MIT` 和 `LICENSE-APACHE` 里。闭源的 Hub 只链接这一部分代码。

发布包附带 `LICENSE` 和 `THIRD_PARTY_NOTICES`，后者列出编译进去的每个依赖的许可证。网页应用的每次构建都在 `/THIRD_PARTY_NOTICES.txt` 提供其中 npm 包的许可证。
