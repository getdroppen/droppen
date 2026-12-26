# Droppen

English | [简体中文](README.zh-CN.md)

**Drive Claude Code, Codex, and other coding agents from your phone.** The
agents run on your own Mac and Linux machines, and you can use them from any
browser too. Droppen also works with an API key, a custom gateway or a server
with no screen.

It is free on one computer, with no account. A free account connects up to
three computers and your phone. Start with the
**[Quickstart](docs/quickstart.md)** or
**[download the app](https://www.droppen.app/download)**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/app-en-dark.webp">
  <img src="docs/readme/app-en-light.webp" alt="Droppen on a Mac: a list of Claude Code and Codex sessions, and a session waiting for an answer">
</picture>

## What you can do

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/phone-en-dark.webp">
  <img src="docs/readme/phone-en-light.webp" width="380" align="right" alt="Droppen on a phone: what needs you across every device, and a session's question">
</picture>

- **See what needs you, across computers.** Sessions that are asking you
  something, have unread replies or are still running come together in one list.
  Open a computer to see all of its sessions.
- **Step in from your phone.** Add a message while an agent works, or stop it.
  Claude Code can ask you questions and ask before it runs commands.
  [What each agent asks](docs/quickstart.md#what-each-agent-asks-you) differs:
  Codex mostly works in its own sandbox without asking. Notifications tell you
  when a session needs you, finishes or fails.
- **Use your own API key or gateway.** Give Claude Code or Codex a set of
  environment variables, and choose which sessions run with them.
- **Run on a server with no screen.** On Linux, Droppen installs as a systemd
  service.
- **Let sessions work together.** One session can start another on the same
  computer, give it work and read the result.
  [More below](#sessions-that-work-together).
- **Run prompts on a schedule**, once or repeatedly.
- **Open terminals and files** on the computer, next to the conversation.
- **Read recent sessions while a computer is offline.** Sending a message waits
  until it is back.

Besides Claude Code and Codex, Droppen runs Antigravity and any agent that
speaks the [Agent Client Protocol](https://agentclientprotocol.com) (ACP), such
as OpenCode.

<br clear="right">

## Droppen and the official remote apps

If one vendor's subscription covers all your work, its own remote app may be
all you need. Droppen is for setups that go beyond that: API keys and gateways,
Linux servers, or several agents in one place.

| | Droppen | Claude Code [Remote Control](https://code.claude.com/docs/en/remote-control) | Codex [remote connections](https://learn.chatgpt.com/docs/remote-connections) |
|---|---|---|---|
| **Agents** | Claude Code, Codex, Antigravity and ACP agents | Claude Code | Codex |
| **The agent signs in with** | Its own login, an API key or a gateway | A Claude Pro, Max, Ultra, Team or Enterprise plan | A ChatGPT account with Codex access |
| **Runs on** | A Mac, a Linux desktop, or a Linux server with no screen | A machine running Claude Code | A Mac or Windows PC running the ChatGPT desktop app, which can also open projects over SSH |
| **You use it from** | Any browser, or the Droppen app for Mac and Linux | claude.ai/code or the Claude app for iOS and Android | The ChatGPT app for iOS and Android, or the ChatGPT desktop app on another Mac or Windows PC |

The two vendor columns come from the documentation linked in the header, as
read on 25 December 2026.

## Install

Install Droppen on the computer where your agents run. Your phone needs
nothing installed: it opens [my.droppen.app](https://my.droppen.app).

- **Mac** (macOS 13 or later, Apple silicon and Intel):
  [download the app](https://www.droppen.app/download).
- **Linux desktop** (x86_64 or aarch64, glibc 2.35 or later): take the
  `.AppImage` or `.deb` from the
  [latest release](https://github.com/getdroppen/droppen/releases/latest).
- **Linux server, or a Mac without a screen:**

  ```sh
  curl -fsSL https://droppen.app/install.sh | sh
  ```

- **Windows:** there is no Windows version yet. The server runs in WSL with
  systemd turned on, and a browser on Windows can use your other computers.

The [Quickstart](docs/quickstart.md) goes from here to a first session, an API
key and your phone. [Installing Droppen](docs/install.md) covers upgrading,
uninstalling and [checking a download](docs/install.md#verify-a-download).

## Sessions that work together

Every session Droppen starts gets a set of tools for working with the other
sessions on the same computer. For example, you can ask a Claude Code session
to have a Codex session run the tests and report back. Sessions can also read
each other, send messages and set schedules.

There are limits, and there is a record:

- One session can send another at most six messages a minute, and by default
  can start ten sessions an hour.
- Droppen labels a message from another session as such, and keeps a log of
  what sessions start, send and answer.
- If a session sets up a schedule that would start an agent without its usual
  permission checks, the schedule waits for your approval.

**Sessions on one computer can act for each other.** A session can answer
another session's permission request, though never its own; it can only allow
the action once or deny it, and the answer is logged. A session can also start
another one without permission checks if it asks for that explicitly. The
[Quickstart](docs/quickstart.md#5-let-sessions-work-together) has the details.

## Security

- **Your agents run on your computer, on the files there.** On one computer,
  Droppen needs no account and talks to no Droppen service.
- **Connected devices use end-to-end encryption.** When you sign in, **Droppen
  Hub**, our hosted service, handles your account. **Relays** are servers that
  pass encrypted traffic between your devices. Neither holds a key that can
  decrypt it.
- **Signing in uploads encrypted copies of your sessions,** so that your phone
  can read them while the computer is off. A copy holds your prompts, the
  agent's replies, command output, and any file contents that appear in the
  session. Your repository itself is not uploaded. Only sessions started through
  Droppen are copied, and the free account keeps the last 7 days. There is no
  setting in the app to turn this off yet.
- **Only devices you approve can join.** A new phone or browser needs approval
  from a device you already have, or your recovery words.
- **The Hub and relays do see metadata.** The Hub sees your email and IP
  address, what kind of device and browser you use, when your devices are
  online, which device reads which computer's data, and the size and timing of
  the encrypted data it stores. A relay sees the size and timing of each live
  connection it carries. Neither sees your conversations, terminals, or file
  names and contents. [The full list](docs/security-model.md#what-holds)
- **Droppen Hub is closed source.** The local program, the desktop and web apps
  and the relay are open source in this repository. droppen.app currently uses
  only the relays it runs itself.
- **Droppen is in beta.** Its encryption design has had internal security
  reviews, not an external audit.
- **In a browser, you trust the page you are served.** For higher assurance,
  use the desktop app or the local web page.

Read the [security model](docs/security-model.md), or
[how the encryption works](https://www.droppen.app/security).

## Known limits

- On a phone, Droppen runs in the browser; there is no App Store or Google Play
  app. On an iPhone, notifications need Droppen on the Home Screen.
- Droppen shows the changes an agent makes, but does not create Git worktrees
  or review pull requests.
- The desktop app can list sessions from your other computers, but you can only
  read them there. To use them, open that computer on my.droppen.app.
- Sessions can work together only on the same computer.
- Droppen can open VS Code next to your sessions, but you
  [install code-server for it yourself](docs/install.md#optional-vs-code), and it
  does not open on my.droppen.app yet.
- The free account has [limits](https://www.droppen.app/pricing) on devices,
  offline history and relay traffic. A paid plan with higher limits is not on
  sale yet.

## Documentation

- [Quickstart](docs/quickstart.md)
- [Installing, upgrading and uninstalling](docs/install.md)
- [Security model](docs/security-model.md)
- [Development](docs/development.md): what is in this repository, building from
  source, running the tests
- [Plugins](docs/plugins/runtime.md)
- [Hub API](docs/hub-api/README.md): the contract between this code and Droppen
  Hub
- [Running a relay](docs/relay.md)
- [The full manual](docs/manual.zh-CN.md), in Chinese
- [Contributing](CONTRIBUTING.md) · [Reporting a vulnerability](SECURITY.md)

## Licence

Copyright (C) 2026 Kilerd.

- **The applications** are licensed under the GNU Affero General Public License
  v3.0 only ([LICENSE](LICENSE), `AGPL-3.0-only`): the local program
  (`crates/droppen-server/`), the desktop app (`desktop/`), the web app
  (`web/`) and the relay program (`droppen-relay`).
- **The protocol and library crates** (`droppen-proto`, `droppen-relay-core`,
  `droppen-client` and `droppen-devkit`) and **the plugin SDKs**
  (`packages/plugin-sdk` and `crates/droppen-plugin-sdk`) are licensed under
  `MIT OR Apache-2.0`, at your option. Each has `LICENSE-MIT` and
  `LICENSE-APACHE` in its directory. These are the only parts of this
  repository the closed Hub links.

Releases carry `LICENSE` and `THIRD_PARTY_NOTICES`, which lists the licences of
every dependency compiled in. Every build of the web app serves the licences of
its npm packages at `/THIRD_PARTY_NOTICES.txt`.
