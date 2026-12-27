# Quickstart

This guide takes you from installing Droppen to your first session. Then, if
you want them, come an API key or gateway, your phone, and sessions that work
together.

You need a Mac or a Linux computer, and at least one coding agent on it:
[Claude Code](https://code.claude.com/docs/en/overview),
[Codex](https://github.com/openai/codex), Antigravity, or an agent that speaks
the [Agent Client Protocol](https://agentclientprotocol.com) (ACP), such as
[OpenCode](https://opencode.ai). If you have none yet, the desktop app's
first-run guide can install Claude Code or Codex for you.

## 1. Install Droppen

Pick the one that matches the computer your agents run on.

### Mac

You need macOS 13 or later, on Apple silicon or Intel.

1. Download `Droppen-<version>.dmg` from the
   [latest release](https://github.com/getdroppen/droppen/releases/latest).
2. Open it, drag Droppen to Applications, and open Droppen.

The app keeps itself up to date.

### Linux desktop

You need glibc 2.35 or later (Ubuntu 22.04, Debian 12 or newer). Download one
file from the
[latest release](https://github.com/getdroppen/droppen/releases/latest). On
64-bit Arm, take the `aarch64` or `arm64` file instead.

- **AppImage**, which updates itself. Keep it in a folder you can write to:

  ```sh
  chmod +x Droppen-<version>-x86_64.AppImage
  ./Droppen-<version>-x86_64.AppImage
  ```

- **`.deb`**, for Debian and Ubuntu. To update, install the newer file the same
  way:

  ```sh
  sudo apt install ./droppen_<version>_amd64.deb
  ```

### Linux server, or a Mac without a screen

Run this as your normal user, not as root:

```sh
curl -fsSL https://droppen.app/install.sh | sh
```

The installer checks the download, asks you to choose a password for Droppen's
local page, and starts Droppen in the background at `127.0.0.1:8700`, or the
next free port. It prints the address, your user name and where the logs are.
The Linux version needs glibc 2.28 or later. On Windows, use the same command in
WSL with systemd turned on.

On Linux, a service like this stops when you log out. To keep it running:

```sh
sudo loginctl enable-linger "$USER"
```

To open the local page from another computer, make an SSH tunnel and then visit
<http://127.0.0.1:8700>:

```sh
ssh -L 8700:127.0.0.1:8700 you@your-server
```

Sign in there with the user name and password from the installer. Don't open
port 8700 to the Internet: anyone who gets in can run commands as you.

## 2. Start your first session

1. Open the desktop app, or the server's local page.
2. Select **+** at the top of the session list to open *new session*.
3. Choose an agent and a folder, type what you want done, and send it.

When an agent asks you something, the session is marked in the list and waits
for your answer.

### What each agent asks you

| Agent | Asks for permission | Asks questions |
|---|---|---|
| Claude Code | Before most commands. By default (`acceptEdits`), it edits files in your project and runs simple file commands such as `mv` without asking. | Yes |
| Codex | Only for some calls to MCP tools. It runs commands and edits files in its own sandbox without asking. | No |
| Antigravity and ACP agents | When the agent itself sends a permission request. What it asks about depends on the agent and its mode. | No |

To approve Claude Code's file edits as well, choose the `default` permission mode
when you start the session. Modes that skip permission checks, such as
`bypassPermissions` for Claude Code or `full-access` for Codex, do not ask you
for permission.

By default, another session on the same computer can answer a session's
permission prompt or question (allow once or deny, never permanently and never
its own) and start a session in a mode that skips permission checks. To keep
both for people, set `approvals = "off"` under `[agents]` in
`~/configurations/application.toml` and restart Droppen. This needs a version
newer than v0.2.162 (v0.2.162 and older ignore it); see
[Sessions that approve for you](security-model.md#sessions-that-approve-for-you)
for how to restart Droppen and what it covers.

At this point Droppen works on this computer with no account. It does not
contact any Droppen service until you sign in. The desktop app does check
GitHub for updates, and your agents still talk to their own providers.

## 3. Optional: use an API key or a gateway

An account in Droppen can be a set of environment variables. Only the sessions
you start with that account receive them, and the login your agent already has
stays as it is.

1. Open **Settings → agents & accounts** and select **add**.
2. Under **Claude Code** or **Codex**, choose **env**.
3. Give it a label and enter one `KEY=VALUE` per line.

   For Claude Code:

   ```sh
   ANTHROPIC_AUTH_TOKEN=<your key>
   ANTHROPIC_BASE_URL=https://gateway.example.com
   ```

   For Codex:

   ```sh
   OPENAI_API_KEY=<your key>
   OPENAI_BASE_URL=https://gateway.example.com/v1
   ```

4. Select **add account**. Droppen first tries it with one short request, billed
   like any other, and does not save a key that the provider refuses.
5. Choose this account when you start a session.

To use Anthropic directly, set `ANTHROPIC_API_KEY` and leave out the base URL.
`ANTHROPIC_BASE_URL` should not usually end in `/v1`, because Claude Code adds
that itself. Codex needs `OPENAI_API_KEY` or `CODEX_API_KEY`.

Droppen keeps these values on that computer, in
`~/.config/remote-hand/state.db`. The file is not encrypted, but only your user
can read it. (`remote-hand` is Droppen's old name; the folder kept it so that
upgrades find your data.)

## 4. Optional: use it from your phone

This step needs a free Droppen account. It lets your devices find each other;
what they send is end-to-end encrypted. Once a computer is signed in, it also
uploads encrypted copies of the sessions you start through Droppen, so your phone
can read them while the computer is off. Your repository is not uploaded. The
[README](../README.md#security) says what a copy holds.

**Connect the computer.** In the desktop app or the local page, open
**Settings → access → Droppen** and select **Sign in to Droppen**. In the window
that opens, sign in or create an account. Check that the fingerprint matches
the one in Settings, then add the device.

**For a server without a browser,** open [my.droppen.app](https://my.droppen.app)
on another device. Go to **my devices** and select **add a device**. If it asks
what to add, choose **a device that runs AI**. Then select **show a one-time
code**, and run this on the server:

```sh
curl -fsSL https://droppen.app/install.sh | DROPPEN_CODE=<code> sh
```

The code works once, for 10 minutes. Keep the page that shows it open until the
server appears.

**Connect the phone.** Open [my.droppen.app](https://my.droppen.app) on the
phone. On an iPhone, use Safari's Share menu to add it to the Home Screen and
open it from there before you sign in. Notifications need this, and Safari and
the Home Screen app do not share a sign-in, so you would otherwise connect the
phone twice.

Sign in on the phone. It shows an 8-digit code, or a QR code if you prefer. In a
browser that is already in your account, go to **my devices → add a device → a
browser or phone** and enter or scan that code.

If you signed up with a passkey and the phone does not have it, set a password
first: in the browser that is already in your account, go to **my devices → my
account → password**, then sign in on the phone with your e-mail and that
password.

**Turn on notifications.** On the phone, open the computer you want to hear from
in **my devices**. Then go to **Settings → general → notifications** and turn on
**push notifications**. You are told when an agent asks you something, finishes a
reply you haven't read, or fails. Each browser gets notifications from one
computer at a time.

## 5. Let sessions work together

Every session Droppen starts can use a built-in set of tools for the other
sessions on the same computer. They come from an MCP server named
`droppen-agents`, and there is nothing to set up. Try asking a session:

> Start a Codex session in this folder to run the tests, and have it report
> back to you.

| Tool | What it does |
|---|---|
| `list_agents`, `read_session` | Find other sessions and read what they said |
| `start_session` | Start a Claude Code, Codex or ACP session with a first prompt |
| `send_message` | Send a message that waits its turn, joins the current run where the agent supports it, or interrupts |
| `list_pending`, `answer_permission`, `answer_question` | See what other sessions are waiting for, and answer |
| `create_schedule` and related tools | Start a session or send a message later, once or repeatedly |

**Limits.** These are the defaults:

- Six messages a minute from one session to another. This one is fixed.
- Ten sessions started an hour, and 15 active at once, for each session that
  starts them.
- 20 answers a minute from each session.
- 60 sessions started an hour by all schedules together.
- 120 scheduled messages an hour to any one session.

**What needs your approval.** If a session creates a schedule that would start
an agent in a mode that skips permission checks, or in a mode Droppen does not
recognise, the schedule waits in **Settings → scheduled tasks** until you
approve it. A schedule that only sends a message to an existing session does
not need approval.

**What does not.** A session can answer another session's permission request,
with a reason. It can allow the action once or deny it; it cannot answer its
own request or allow something permanently. A session can also start another in
a mode that skips permission checks, if it names that mode. Droppen logs both.
In practice, sessions on one computer can act for each other, so give each of
them only work you would trust the others with.

To stop sessions from changing schedules, set `APP_AGENTS__SCHEDULES=read` in
the server's environment, or `off` to hide the schedule tools from them.

## Next steps

- [Upgrade, uninstall or check a download](install.md)
- [What Droppen can and cannot see](security-model.md)
- [Plugins](plugins/runtime.md)
- [Report a problem](https://github.com/getdroppen/droppen/issues)
