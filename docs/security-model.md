# Security model

[droppen.app/security](https://www.droppen.app/security) describes the
encryption in full: the device chain, every key, the channels and relays, the
offline copies and the threat model. This page is the short version, with
pointers into the code.

## Droppen Hub

Droppen Hub at droppen.app (accounts, sign-in, plans, storage of encrypted
data, relay tickets) is a separate service and is not open source. It never
holds a key that can decrypt your sessions, terminals or files: the design
assumes a malicious Hub, and the guarantees that matter are checked by the open
code in this repository. [`docs/hub-api/`](hub-api/README.md) documents the
whole API this code uses, and the code relies on nothing else of the Hub.
[What holds](#what-holds) says who delivers the web app and the installer, and
how to check them.

## What holds

- **Alone, the local program talks to no Droppen service.** It listens on
  `127.0.0.1`, asks for a login (local accounts, per instance), and trusts no
  request for coming from this computer. It runs the CLIs as you, with your
  files, so treat access to its port as access to your account on that
  computer.
- **Extra MCP servers' credentials stay with Droppen, within your account's
  trust boundary.** An ACP agent reaches such a server through Droppen's
  loopback proxy, with a token bound to its session's process: the token stops
  working when that process ends, and the agent may keep it in its own session
  records. Droppen refuses its config and data directories, but for the
  uploads, to the files an agent asks it for through ACP (`fs/read_text_file`,
  `fs/write_text_file`), as defense in depth only. Commands an agent runs
  through ACP's terminal (`terminal/*`), which Droppen runs as you, are not
  judged, and an agent with file or shell tools of its own runs as you too:
  either can read those directories, the MCP credentials among them, like the
  account credentials Droppen already keeps there. An agent may ask before
  using its tools, by rules of its own; Droppen does not make it, and in Turbo
  the agent is started not to ask.
- **Every device has its own keys.** A Droppen install, a browser and a phone
  each have their own key pair. A signed device chain, which every device and
  computer checks for itself, decides which devices belong to your account.
- **Signing in opens nothing by itself.** A password, a passkey or a link sent
  by e-mail lets a browser register as a device; what it may read is decided by
  the chain, which a device already in the account, or your recovery words, has
  to add it to. Someone who can read your mail can therefore sign in with a link
  and wait there, and every device of the account is told so; while waiting for
  confirmation, that browser can see your account and its list of devices for
  about a day before the unconfirmed registration expires, but it cannot read a
  session, add a passkey, or change the password without the current one or one
  of your passkeys. A browser that signed out keeps its device keys
  and stays in the account: signed in again, by whichever way, it opens your
  sessions at once. Whoever has both that browser and your mailbox can do the
  same, so remove a browser you gave away in my devices. The token in such a
  link works once, for 15 minutes; it is after the link's `#`, which no
  browser sends to a server, and the page takes it off the address first thing
  and keeps it in memory only.
- **A phone that joins by a QR code is let in by you, not by the Hub.** The code
  a device of your account shows carries a secret and your account key's
  fingerprint after the link's `#`, which no browser sends to a server. The Hub
  gets a value made from the secret, enough to let the phone register and no
  more. The two devices prove to each other that they have the secret, the phone
  stops if the account it is served is not the one in the code, and nothing is
  added before you have compared the check code on both screens and confirmed
  it. That last step is yours alone: anyone else who scans the code while it
  works sees your e-mail address and, if they join with it before you do, your
  account (such as its plan and recent changes to how you sign in) and its list
  of devices until you turn them away, or for about a day if you do nothing.
  They see no session, and nobody is added unless you confirm that the check
  codes match. A code works once, within 5 minutes. The phone's page
  takes it off the address as it opens, but the browser may have noted the
  address as it was opened in its own history ([passkeys.md](passkeys.md),
  §3.11, in Chinese).
- **Content is end-to-end encrypted.** Devices control a computer over a Noise
  channel, through a Droppen relay that only forwards its ciphertext or over a
  direct path; Droppen Hub carries no channel. Session lists and transcripts
  kept for reading while a computer is offline are encrypted streams that the
  computer signs.
- **What the Hub sees** is metadata. Everything that passes through it is
  specified in [docs/hub-api/](hub-api/README.md); summed up:
  - your account: the email address and whether it is verified, a password
    hash or your passkeys' public keys (with which provider made each, from
    its AAGUID, and the name you gave it), the plan (and the invite it came
    with, if any), and the usage it is counted on (bytes stored and
    transferred);
  - a record of changes to how you sign in (which change, from which device,
    and the passkey's name), and when each link sent by e-mail was used. Devices
    show the last 30 days; older entries are deleted when the next one is
    written, or with your account;
  - for a sign-in link you ask for: when it was asked for, sent and used, and
    the id of the device it added (holding no link, e-mail address, IP address
    or browser information), until 2 days after it ran out;
  - the IP address of every request and connection (its rate limits are keyed
    on it);
  - the User-Agent of every request, of which it keeps only a short name for
    each browser or phone — what the device is and which browser, such as
    "iPhone · Safari" — so the devices page can tell them apart; never the
    User-Agent itself;
  - for a code that lets a phone join: a keyed digest of the value made from its
    secret, which device made it, when, and which device registered with it, for
    2 days after it ran out;
  - each device's and computer's random id and public keys, when it was
    registered and last seen, how it first signed in (such as by a link or a QR
    code; kept until you delete your account for devices that joined), when a
    computer went online or offline, which relays it is on and its round trip to
    each (a rough location), and the version and protocol features the local
    program declares;
  - the device chain: which devices belong to the account, which of them run
    AI, which device added which, and which computer is the account's main
    device;
  - for the encrypted data it stores (session streams and their snapshot
    pages, sealed key mail, keyring blobs): how many, how large, when written,
    which device wrote each, which device each piece of mail is for, and which
    device reads which stream, and when;
  - from the relays' metering reports, how many bytes each account's channels
    carried in each minute. The sizes and timing of a single channel's
    traffic are seen by the relay that carries it.

  It never sees keys, transcripts, terminal input or output, or file names and
  contents.
- **Whoever delivers the web app could change it.** Cloudflare builds
  `my.droppen.app` and `www.droppen.app` from this repository's `main` branch on
  GitHub and serves them ([web-deploy.md](web-deploy.md)).
  `droppen.app` is the Hub's own address: it sends visitors on to
  `www.droppen.app`, and still answers some of the app's older addresses with the
  web app of a release. A page changed at any of these places, or by someone with
  access to our accounts there, could use the keys your browser holds, and
  end-to-end encryption does not prevent that. The web app is a reproducible
  build of `web/`, and `node scripts/verify-web.mjs` compares what a site serves
  at that moment with a release, or with your own build of `main`
  ([web-integrity.md](web-integrity.md)). It cannot rule out a
  changed page sent once to one person; for high assurance use the local web app
  or the desktop app.
- **The one-line installer comes from the Hub.** `droppen.app/install.sh` is
  served by the Hub, and the release key it checks downloads with is written
  inside that script, so whoever replaces the script replaces the check.
  `/.well-known/droppen-build` comes from the same Hub and proves nothing against
  it. The Hub's download links, `droppen.app/dl/…`, redirect to GitHub and could
  be pointed elsewhere.
  [Install without trusting Droppen Hub](install.md#install-without-trusting-droppen-hub)
  takes the script from the GitHub release instead. The Hub cannot change a
  desktop app that is already installed, or its updates: the Mac app and the
  AppImage take updates from GitHub and check them with a key built into the
  app. Someone who also controls our GitHub account and its release keys could
  still publish a signed release or update of their own.
- **Releases are attested.** Every release file has a build provenance
  attestation that ties it to this repository's release workflow and its tag:
  [Verify a download](install.md#verify-a-download).

Droppen is in beta: its encryption design has had internal security reviews,
not an external audit. Report a flaw privately, as
[SECURITY.md](../SECURITY.md) describes.

## Sessions that approve for you

Droppen gives every session it runs tools to work with the other sessions on
the same computer (`droppen-agents`). By default they let a session approve in
your place:

- it can answer another session's permission prompt or question. It can allow
  a prompt once or deny it, never for good, and never one of its own;
- it can start a session in a permission mode that skips every check
  (`bypassPermissions`, `full-access`, `turbo` and the like) by naming that
  mode.

Changing this needs a version newer than v0.2.162. Older versions, v0.2.162
included, ignore the setting below and give no error. After the restart, look
for `[agents] approvals is off` in the server log: without that line, nothing
has changed.

To keep both for people, create `~/configurations/application.toml` on that
computer, or add this to it:

```toml
[agents]
approvals = "off"
```

Then restart Droppen there. Terminals and Claude Code and Codex sessions keep
running through that; a turn of any other agent is cut short, and its session
goes on with your next message.

| Installed with | Restart |
|---|---|
| the desktop app (macOS, Linux) | choose *Quit Droppen* in its menu bar or tray menu, then open it again; closing the window is not enough where that icon is there |
| `install.sh` on macOS | `launchctl kickstart -k gui/$(id -u)/app.droppen.server` |
| `install.sh` on Linux | `systemctl --user restart droppen` |
| `install.sh --system` on Linux | `sudo systemctl restart "droppen-$(id -un)"` |

If you set `DROPPEN_LABEL` when installing, use that name instead.

The server log then says `[agents] approvals is off`. The server reads the file
from the directory it starts in, which is your home directory with each of
these, so it holds for every Droppen server you run from there.
`APP_AGENTS__APPROVALS=off` in the server's environment does the same and wins
over the file, but the desktop app hands no `APP_*` variable on to its server.
The booleans `true` and `false` do as well. Any other word counts as `off`, with
a warning in the log. Keep the quotes: `approvals = off` is not valid TOML, and
the server does not start with it.

While it is off:

- a session that answers another's prompt, to allow or to deny, is refused and
  told that a person has to do it. The prompt stays open, sessions can still
  see it, and you answer it in Droppen from any device, as before;
- a session cannot start one in a mode that skips checks, or in one Droppen
  does not know. Naming no mode gives a safe default, as before;
- a session that starts an ACP agent cannot name a mode at all. An agent's
  modes are its own, and Droppen does not know which of them ask: in some,
  `auto` asks before nothing. Naming no mode leaves the agent in the one it
  starts in by itself;
- each refusal is in the audit log (`agent_audit_log` in the instance's
  `state.db`), up to 20 a minute for one session.

A schedule that a session makes with such a mode waits for a person's approval
whether this is on or off. One that names no mode does not, and still starts an
ACP agent in the agent's own `auto` mode where it has one.

This is not a sandbox. It does not stop:

- a message to a session that skips its checks already, because you started it
  that way or a session did before you turned this off: it still acts on what
  other sessions send it;
- an ACP agent whose own settings have it start without asking: it does not
  ask in a session started here either;
- a session that interrupts or archives another. That withdraws the other's
  open prompts, and allows nothing;
- a program that runs as you, a session's own commands included, from changing
  this file or Droppen's database.

## Design documents

The current description of the key model, the protocol and the threat model is
[droppen.app/security](https://www.droppen.app/security).
In English:

- [hub-api/](hub-api/README.md): every Hub route and message this code uses.
- [web-integrity.md](web-integrity.md): what the web app check proves and what
  it does not.
- [web-deploy.md](web-deploy.md): how `my.droppen.app` and `www.droppen.app`
  are built and deployed.

The rest of the design notes are in Chinese:

- [local-aggregator.md](local-aggregator.md): the three programs, the
  open-source boundary, signing in from the local settings, the local gateway.
- [passkeys.md](passkeys.md): signing in to the Hub with a passkey, and the
  optional passkey unlock for new devices.
- [cross-machine-architecture.md](cross-machine-architecture.md): the first
  design draft, from October 2026. Parts of it are out of date; it is kept for
  the implementation notes that the code refers to.
