# Installing Droppen

Install Droppen on the computer where Claude Code or Codex runs. Your phone and
other devices need nothing installed: they open
[my.droppen.app](https://my.droppen.app) in a browser.
[droppen.app/download](https://www.droppen.app/download) walks through the
same steps, and the [Quickstart](quickstart.md) goes on to a first session.

## Releases

Releases are published as this repository's
[releases](https://github.com/getdroppen/droppen/releases): the desktop app,
the server for macOS and Linux, the installer, `SHA256SUMS`, `LICENSE` and
`THIRD_PARTY_NOTICES`. They are built here by GitHub Actions, and each file
has a build provenance attestation ([Verify a download](#verify-a-download)).
Releases up to v0.2.126 are at
[getdroppen/releases](https://github.com/getdroppen/releases).

## Desktop app (macOS 13 or later)

Download `Droppen-<version>.dmg` from the
[latest release](https://github.com/getdroppen/droppen/releases/latest) and
install it. The app starts its own copy of the local program, logs in to it for
you and keeps itself up to date.

## Desktop app (Linux)

The same app, for x86_64 and 64-bit Arm. It needs glibc 2.35 or later (Ubuntu
22.04, Debian 12 or newer). Take one of these from the
[latest release](https://github.com/getdroppen/droppen/releases/latest):

| | x86_64 | 64-bit Arm |
|---|---|---|
| AppImage | `Droppen-<version>-x86_64.AppImage` | `Droppen-<version>-aarch64.AppImage` |
| Debian and Ubuntu package | `droppen_<version>_amd64.deb` | `droppen_<version>_arm64.deb` |

**The AppImage** is one file that carries its own libraries. Keep it in a folder
you can write to, make it executable and open it:

```sh
chmod +x Droppen-<version>-x86_64.AppImage
./Droppen-<version>-x86_64.AppImage
```

It updates itself: it downloads a new release in the background, checks its
signature, and replaces the file the next time you quit, or at once with
*Restart to update*. It cannot do that in a folder you cannot write to, or when
it runs unpacked with `--appimage-extract-and-run`. If it stops with *Cannot
mount AppImage, please check your FUSE setup*, the computer has no working
FUSE, which an AppImage needs to open itself: set FUSE up, or use the `.deb`.

**The `.deb`** installs with its dependencies, and then Droppen is in your app
launcher:

```sh
sudo apt install ./droppen_<version>_amd64.deb
```

It does not update itself. To upgrade, install the newer `.deb` the same way.

Each release also has `Droppen-<version>-linux-sources.tar`, the source of the
libraries the AppImages carry and of the AppImage runtime, and
`LIBRARIES-x86_64.txt` and `LIBRARIES-aarch64.txt`, which list those libraries.

## Server (macOS and Linux)

For a computer you use in the background, or one with no screen:

```sh
curl -fsSL https://droppen.app/install.sh | sh
```

It downloads the latest release, checks it against the release's signed
checksums (`SHA256SUMS-server`), creates the first local account, installs the
program to `~/.local/share/remote-hand/bin/` (the command is `droppen`) and
runs it on `127.0.0.1:8700` (or the next free port) as a launchd user agent
(`app.droppen.server`) on macOS, or a systemd user service (`droppen.service`)
on Linux (x86_64 and aarch64, glibc 2.28 or later). Run it again to upgrade.

### Uninstall

If the device joined a Droppen account, disconnect it as well as removing the
program. To delete this device's encrypted copies from Droppen Hub right away,
do step 2 with *also delete its encrypted copy on droppen.app* ticked before
you remove the device in step 1: once it is removed, it can no longer delete
them. There are three places involved, and each removes different state:

1. **Remove it from your account on [my.droppen.app](https://my.droppen.app)**
   (*my devices* → remove the device). Works from any full device (browser or
   phone) without touching the server. This removes the device from your
   account's signed device chain and rotates the keys it held, so it cannot
   decrypt anything written afterwards. *What stays:* the local Droppen keys
   and enrollment files under
   `~/.local/share/remote-hand/instances/default/agent/` remain on the server
   until you disconnect it locally or delete the data folder. This step does
   not immediately delete the encrypted offline copies already on Droppen Hub —
   they are deleted automatically after the device goes without writing for
   longer than your plan's retention period (or immediately if you delete your
   account).
2. **Disconnect it on the device's local page** (desktop app, or the server's
   own local page at `http://127.0.0.1:8700`, or the port the installer
   printed, for example over an SSH tunnel — not through `my.droppen.app`):
   open **Settings → Access → Droppen → Disconnect this device**. Works while
   the server is running, optionally deletes its encrypted offline copies on
   Droppen Hub (*also delete its encrypted copy on droppen.app*, available
   while the device is still in your account), and deletes the local Droppen
   keys and enrollment state (`agent/`, `aggregator/`, and `cloud.json` under
   the instance folder). *What stays:* the device stays listed in *my devices*
   on `my.droppen.app` until you remove it there; your local accounts, settings
   and sessions stay on the device.
3. **Disconnect it from the command line (headless server with no browser):**
   `droppen agent unenroll` takes the instance lock and refuses while the
   server is running, so stop the service first:

   | Installed with | Stop the service |
   |---|---|
   | `install.sh` on Linux (user service) | `systemctl --user stop droppen` |
   | `install.sh --system` on Linux | `sudo systemctl stop "droppen-$(id -un)"` |
   | `install.sh` on macOS | `launchctl bootout gui/$(id -u)/app.droppen.server` |
   | Started manually (Linux without systemd) | `pkill -u "$(id -un)" -f "$HOME/.local/share/remote-hand/bin/remote-hand-server up"` |

   If you set `DROPPEN_LABEL` when installing, use that name instead. For a
   server started manually, run
   `pgrep -u "$(id -un)" -af "$HOME/.local/share/remote-hand/bin/remote-hand-server up"`
   first and check that it lists only the server you want to stop; run it again
   afterwards until it prints nothing. If the server runs in a terminal in
   front of you, press Ctrl-C there instead.

   Then run:

   ```sh
   ~/.local/share/remote-hand/bin/droppen agent unenroll
   ```

   Pass `--instance <name>` if you run another instance name. This deletes the
   same local Droppen files (`agent/`, `aggregator/`, and `cloud.json`, keeping
   only any undelivered dispute statements if the host key was rotated
   elsewhere). *What stays:* the device stays listed in *my devices* on
   `my.droppen.app` until you remove it there, encrypted offline copies already
   on Droppen Hub are not deleted, and your local accounts, settings, binary
   and service remain until you remove them.

Then stop and remove the service and server program:

```sh
curl -fsSL https://droppen.app/install.sh | sh -s -- --uninstall
```

This stops the service, removes the server and keeps your data. The script from
v0.2.162 or later also ends the terminals and agent sessions this server was
running; an older script leaves them running. A script newer than v0.2.162 also
stops VS Code (`code-server`) opened from Droppen. If you uninstall from inside
it, the script tells you first that this VS Code stays open with no password,
and prints the command to stop it. If it leaves another one running, or is not
sure, it says so and prints how to stop it or check it. The script from
v0.2.162 or older leaves VS Code running on 127.0.0.1 until you stop it
yourself.

**What stays after `--uninstall`:**

- **Droppen's data, config and log folders.** `--uninstall` keeps them so
  installing again picks them up. A script newer than v0.2.163 prints only a
  command to delete this server's own data (this instance's folder, plus
  `~/.config/remote-hand/initial-password` and this instance's `default.log` /
  `default.err.log` if present) and never prints a full-folder `rm -rf`; it
  prints no delete command at all if there is a service conflict, another
  service uses this instance, or a running process still holds the instance
  lock. If you delete this instance's folder right away, you do not need to
  run `droppen agent unenroll` separately, though you should still remove the
  device in *my devices* on `my.droppen.app`. Scripts from v0.2.163 or older
  always print the full-folder `rm -rf` command: if you also use the desktop
  app or another Droppen instance here, do not copy that command.

  **These folders are shared.** The desktop app and any other Droppen instance
  on this computer keep their sessions, accounts, settings and keys in the same
  `~/.local/share/remote-hand` and `~/.config/remote-hand`. If you use the
  desktop app here, do not run the full `rm -rf` commands below: they delete
  its data too. Delete only this instance instead:

  ```sh
  rm -rf ~/.local/share/remote-hand/instances/default
  ```

  (Add `~/.config/remote-hand/initial-password` and this instance's
  `default.log` / `default.err.log` if present; the script prints the exact
  paths for your machine.) That removes this instance's Droppen keys, local
  login accounts, managed sessions and instance database while leaving other
  instances (including the desktop app's `instances/droppen-app`), the folders
  all instances share in `~/.local/share/remote-hand` (`accounts/`, `uploads/`
  with files you attached, and `api-chats/` with chats that used an API
  account), shared machine-wide state in `~/.config/remote-hand/state.db`
  (saved AI API accounts and their keys, session titles, read state),
  `~/.config/remote-hand/droppen-install.env` (kept so reinstalling works),
  `~/.config/remote-hand/initial-password` (unless you also delete it) and
  other instances' server logs intact. To remove an AI account, delete it in
  your other Droppen. If you install the server again later, it reuses the
  port from `droppen-install.env`, asks for a new local login password and
  starts unenrolled.

  To remove all Droppen data on a machine that runs only this server:

  - Linux: `rm -rf ~/.local/share/remote-hand ~/.config/remote-hand ~/.local/state/droppen ~/.local/state/remote-hand`
    (under `$XDG_STATE_HOME` instead of `~/.local/state` if set)
  - macOS: `rm -rf ~/.local/share/remote-hand ~/.config/remote-hand ~/Library/Logs/Droppen/server ~/Library/Logs/remote-hand`
- **Linux `loginctl enable-linger`.** If you ran
  `sudo loginctl enable-linger "$USER"` so the user service stays up after you
  log out, `--uninstall` leaves lingering enabled in case other user services
  rely on it. If nothing else on the server needs it, turn it off:

  ```sh
  sudo loginctl disable-linger "$USER"
  ```

- **Your coding agents' own session records.** Files belonging to Claude Code
  (`~/.claude`), Codex (`~/.codex`) and other agents are theirs, not Droppen's;
  uninstalling Droppen and deleting Droppen's folders does not touch them.

`droppen.app/install.sh` serves the `install.sh` of the release Droppen Hub was
built from, which can be older than the latest release. It is byte for byte that
release's file
(`https://github.com/getdroppen/droppen/releases/download/<tag>/install.sh`;
its sha256 is `install_sh` in `https://droppen.app/.well-known/droppen-build`),
never a redirect; the source is [`scripts/install.sh`](../scripts/install.sh),
which lists every option in its header.

The data folder, `~/.local/share/remote-hand` (its name from before Droppen was
called Droppen; every install, service and older version finds its data there),
and the config folder, `~/.config/remote-hand`, keep those names, so an upgrade
and a rollback both see the same files.

To join the computer to your Droppen account in the same step, pass a one-time
code. On my.droppen.app, go to *my devices*, select *add a device* (choose *a
device that runs AI* if it asks), then *show a one-time code*:

```sh
curl -fsSL https://droppen.app/install.sh | DROPPEN_CODE=<code> sh
```

Putting `DROPPEN_CODE=<code>` in the command leaves the code in your shell
history (the code works once, for 10 minutes). On a terminal, you can type or
paste it with echo turned off and out of shell history instead:

```sh
curl -fsSL https://droppen.app/install.sh | sh -s -- --code -
```

With a release newer than v0.2.162, you can verify that the device on
my.droppen.app is this server: run `droppen agent status` on the server (at
`~/.local/share/remote-hand/bin/droppen`) and check that its `fingerprint`
matches the `fingerprint` shown when you expand that device in *my devices*.
(On v0.2.162 or older, that `fingerprint` line prints a different 8-group hex
format used by the local page and does not match *my devices*.)

### Install without trusting Droppen Hub

`droppen.app/install.sh` comes from Droppen Hub, and the key it checks downloads
with is written inside that script. To take the Hub out of it, get the script
from the GitHub release, check who built it, and run that copy. You need the
[GitHub CLI](https://cli.github.com); with `--bundle` it needs no login. Set
`tag` to the release you want (find the latest tag on the
[releases](https://github.com/getdroppen/droppen/releases) page):

```sh
tag=<version>
base=https://github.com/getdroppen/droppen/releases/download/$tag
curl -fsSLO "$base/install.sh"
curl -fsSLO "$base/droppen-$tag.sigstore.json"
gh attestation verify install.sh --repo getdroppen/droppen \
  --bundle "droppen-$tag.sigstore.json" \
  --signer-workflow getdroppen/droppen/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag" &&
  DROPPEN_VERSION="$tag" sh install.sh
```

This trusts GitHub, Sigstore (`gh` gets its trust root from
`tuf-repo-cdn.sigstore.dev`) and this repository's release workflow instead.
Upgrade the same way, with the new tag: the one-line command the installer
prints for upgrades goes to droppen.app again.

### Where it listens

The local page listens on 127.0.0.1 only (TCP 8700, or the next free port).
Once the device has joined an account, a direct connection opens short-lived UDP
ports on its network address, admitted by the same end-to-end handshake; set
`DROPPEN_AGENT_DIRECT=0` in the server's environment to open none.

Reach the local page from other devices through Droppen, or through an SSH
tunnel or Tailscale. Do not expose its port to the Internet: whoever reaches it
can run commands as you. It answers to IP addresses, `localhost` and
local-network names (`mymac`, `*.local`, `*.lan`, `*.home.arpa`, `*.internal`,
a tailnet's `*.ts.net`); a reverse proxy or tunnel that passes another name on (Caddy, a Cloudflare Tunnel) needs that
name in `DROPPEN_ALLOWED_HOSTS` (comma-separated). Local-network names are
whatever the network's own name resolution says, so a device on the same
network that controls it can still reach the routes that answer without a
session (sign-in, first-run setup, status); everything else needs a session.

## Join a device set up by hand

If you installed Droppen yourself (not with the install script or the desktop
app), make sure the instance has a local account first (if not, run
`~/.local/share/remote-hand/bin/remote-hand-server user add "$(id -un)" --instance default`),
then add the device to your account from its command line while the
*show a one-time code* page on droppen.app stays open:

1. Stop the running Droppen server for that instance (`agent enroll` takes the
   instance lock so a running server cannot overwrite the new state).
2. Run:

   ```sh
   ~/.local/share/remote-hand/bin/remote-hand-server agent enroll - --hub wss://api.droppen.app --instance default
   ```

   Replace `default` if you run another instance name (or omit `--instance` for
   `default`).
3. At the prompt, paste the one-time code (the value after `DROPPEN_CODE=` in
   the install command on droppen.app). Passing `-` reads the code from
   standard input with terminal echo turned off so it never appears on the
   command line or in `ps` for other users on that device to read.
4. Start Droppen again.

The command uses the full path
`~/.local/share/remote-hand/bin/remote-hand-server` because manual installs are
not usually on `PATH`, and older installs that only self-updated may not have
the `droppen` symlink beside `remote-hand-server`, whereas `remote-hand-server`
exists in every install.

`agent enroll` exits `0` once the device is added. Exit status `76` means the
hub accepted the code while the page has not added the device yet; the server
finishes joining once it does.

## Windows

Droppen does not run on Windows yet. A browser on Windows can already use
[my.droppen.app](https://my.droppen.app) to control your other computers, and
the server runs in WSL with systemd turned on.

## Optional: VS Code

In the desktop app or the local page, the rail's `+` → `vscode` opens VS Code
through [code-server](https://github.com/coder/code-server), which Droppen does
not install. It does not open on my.droppen.app yet.

To use it, install code-server on the computer the server runs on
(see [code-server's install guide](https://coder.com/docs/code-server/install)),
somewhere on the server's `PATH`. The service the installer sets up (the
launchd agent or the systemd user service) and the desktop app's server have
`~/.local/bin` on their `PATH`, which is where code-server's standalone install
(`--method=standalone`) puts it; `DROPPEN_SERVICE_PATH` sets another `PATH`
when you run the installer. The server looks for `code-server` each time an
editor is opened, so it needs no restart. Without it, opening VS Code says that
code-server is missing and links to the guide. Embedded VS Code is not available
on [my.droppen.app](https://my.droppen.app) yet — open it in the desktop app or
at the device's local web address.

## Verify a download

Every file of a release from v0.2.127 on has a build provenance attestation.
With the [GitHub CLI](https://cli.github.com) (logged in), check that this repository's
release workflow built a file for that very tag:

```sh
gh attestation verify <file> --repo getdroppen/droppen \
  --signer-workflow getdroppen/droppen/.github/workflows/release.yml \
  --source-ref refs/tags/<version>
```

Without the GitHub CLI, compare a file with its line in the release's
`SHA256SUMS` (`shasum -a 256 <file>`); the install script makes the same
comparison, against checksums signed with the release key, before it installs
anything. [Releasing Droppen](releasing.md#verifying-a-download) covers the
rest: the Sigstore bundle, the desktop app's Developer ID signature and
notarisation, and the signed updates.

The web app at droppen.app is checked against the source with
`node scripts/verify-web.mjs` ([web-integrity.md](web-integrity.md)). By default the script compares with the latest release, while
`my.droppen.app` and `www.droppen.app` are built from `main`. Once `main` has
moved on from that release, the script reports `FAIL` for them; to check them
then, build the web app from `main` yourself and compare with that.
