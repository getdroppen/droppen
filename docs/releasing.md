# Releasing Droppen

From v0.2.127 on, every release is built by
[`.github/workflows/release.yml`](../.github/workflows/release.yml) on
GitHub's runners, from this public repository, and published as this
repository's own [GitHub release](https://github.com/getdroppen/droppen/releases)
of the tag, with a build provenance attestation for every file. Nothing is
built or signed on anyone's own computer. Releases up to v0.2.126 were built
on the release Mac, published at
[getdroppen/releases](https://github.com/getdroppen/releases), and have no
attestations ([The move from getdroppen/releases](#the-move-from-getdroppenreleases)).

A stable release (`vX.Y.Z`) is cut from a commit on main. A prerelease
(`vX.Y.Z-rc.N`) can be cut from an open pull request's branch instead, so a
branch is tried without merging it; a commit on main, or on a pull request
already merged into main, is accepted for an rc too, which is how a merged rc
is re-run ([An RC from a pull request](#an-rc-from-a-pull-request)).

## Who can publish, what is attested

- **Who can publish.** Only a run of `release.yml` for a `v*` tag of a commit
  on main (a stable release), or for a `vX.Y.Z-rc.N` tag of a commit on main,
  on a pull request merged into main, or on an open pull request's branch from
  this repository to main (an RC prerelease; the workflow checks all three,
  [An RC from a pull request](#an-rc-from-a-pull-request)). Who may create
  such a tag is the tag ruleset's to say (the owner), and **pushing it is the
  decision to release**: nothing asks again before the release is signed and
  published. The one job that holds the secrets and signs, `release`, runs
  in the `release` environment, which GitHub opens only to `v*` tags and
  main (dry runs). The owner can have GitHub ask before each run signs
  ([Once: the release environment](#once-the-release-environment)); that is
  not set up now. The job that publishes, `publish`, runs only
  after `release` succeeded, only for a `v*` tag, and uses the run's own
  token with `contents: write`, in that job only; there is no other token
  that can write a release.
- **What is published.** One release per tag, made once: a draft with every
  file, checked, then published and marked latest (a prerelease is marked
  prerelease instead, never latest). Releases are immutable:
  nothing is added, replaced or deleted afterwards, so a bad release is
  fixed forward with a new version (`desktop/SIGNING.md`, "Rollback").
- **What is attested.** Every file the release publishes: the server
  tarballs, `SHA256SUMS`, `install.sh`, `INSTALL-macos.txt`,
  `INSTALL-linux.txt`, `LICENSE`, `THIRD_PARTY_NOTICES`, `web-manifest.json`;
  once `install.sh` pins the release key, `SHA256SUMS-server` and
  `SHA256SUMS-server.sig` ([The release key](#the-release-key)); and with the
  desktop app `Droppen-X.Y.Z.dmg`, `Droppen.app.tar.gz`, its `.sig` and
  `latest.json`; and with the Linux app `Droppen-X.Y.Z-x86_64.AppImage`,
  `Droppen-X.Y.Z-aarch64.AppImage` and their `.sig` files,
  `droppen_X.Y.Z_amd64.deb`, `droppen_X.Y.Z_arm64.deb`, `LIBRARIES-x86_64.txt`,
  `LIBRARIES-aarch64.txt` and `Droppen-X.Y.Z-linux-sources.tar`. An
  attestation is a statement signed through
  Sigstore and recorded by GitHub: this repository's release workflow, run
  for `refs/tags/vX.Y.Z` at commit C, made a file with exactly this sha256.
  The bundles are on the release too (`droppen-vX.Y.Z.sigstore.json` for
  every file, `web-manifest.sigstore.json` for the web manifest alone).
  Dry runs attest nothing.
- **How to check** ([Verifying a download](#verifying-a-download)):
  `gh attestation verify <file> --repo getdroppen/droppen --signer-workflow getdroppen/droppen/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z`.
  On top of that the desktop app is signed with the Developer ID and
  notarised by Apple, and installed apps (the Mac app and the AppImage) take
  only an update whose minisign signature the updater key made for that
  version and file; and once `install.sh`
  pins the release key, it installs only from checksums that key signed
  ([The release key](#the-release-key)).

## Cutting a release

1. **The version bump**, in one pull request: `version` in
   `crates/droppen-server/Cargo.toml` (and `Cargo.lock`), and the release notes,
   `docs/releases/vX.Y.Z.md`: what changed for people, in English and Chinese.
   Name `Droppen-X.Y.Z.dmg` in them (the paragraph on the desktop app, as in
   earlier notes) when the release has the desktop app: the workflow builds,
   signs and publishes the app exactly when the notes announce it. Without it,
   the release is server-only and carries the latest `latest.json` and DMG
   forward, with the Linux app's files and their sources once a release has
   had them (`scripts/publish-release.sh`).

   **The Linux app** ships when the notes name its four files:
   `Droppen-X.Y.Z-x86_64.AppImage`, `Droppen-X.Y.Z-aarch64.AppImage`,
   `droppen_X.Y.Z_amd64.deb` and `droppen_X.Y.Z_arm64.deb`. Then the
   workflow builds, signs and publishes it beside the Mac app, with
   `LIBRARIES-<arch>.txt` and `Droppen-X.Y.Z-linux-sources.tar`. It always
   ships with the Mac app, since the two share one `latest.json`, and all
   four files or none. The workflow stops a run whose notes name only some
   of them, or that names them without `Droppen-X.Y.Z.dmg`. It also stops a
   release whose `.deb`s would name a maintainer that is not a contact
   (such as the old placeholder `droppen`): the `release` job reads the `Maintainer` of the built `.deb`s,
   which must be `Name <local@domain>`, as Debian's policy has it (`meta`
   stops it earlier when the source already says so). Set `bundle.publisher`
   in `desktop/src-tauri/tauri.linux.conf.json` (or the app crate's
   `authors`, which Tauri takes first); it must pass the release text check.
   **Once a release has had the Linux app, every release with the Mac app
   needs it too**, or AppImage installs would find no update. `meta` stops
   such a run when it can read the latest release, and
   `publish-release.sh` always does. Merge it.

   **No CI skip marker in its title** (`[skip ci]`, `[ci skip]`, `[no ci]`,
   `[skip actions]`, `[actions skip]`, or a `skip-checks: true` trailer), nor
   in its commits' messages or the squash commit's message when you merge:
   the title becomes the message of the commit the tag points at, and GitHub
   then runs no workflow for the tag's push, so the release never starts.
   (v0.2.126's "chore: release v0.2.126 [skip ci]" had to be started by
   hand.) The `pr-guard` check fails a pull request whose title or commits
   have one. Nothing needs skipping: the release workflow does not run on
   pushes to main.
2. **Optionally, a dry run**: `gh workflow run release.yml --ref main` (or
   *Actions → release → Run workflow*, `dry_run` ticked). It does everything
   a release does but attest and publish: the Developer ID signature, Apple's
   notarisation, the updater's signature, without asking first, and
   the checks against this repository's releases (`publish-release.sh
   --dry-run`); the files it made stay on the run for two days as the
   artifact `dry-run-vX.Y.Z`. A run on any other branch builds and checks
   but never reaches the `release` job (the environment allows `v*` tags and
   main only). `-f desktop_linux=true` (the `desktop_linux` box) adds the
   Linux app to a dry run whose notes do not name it: the build, the smoke
   tests and the sources tar, the AppImages' update signatures, `latest.json`
   with the AppImages, and `publish-release.sh --dry-run --desktop-linux`.
   A maintainer that is not a contact is a warning there, not a stop. The box is
   refused on a run that publishes: a release's notes decide.
3. **Tag** the merged commit and push the tag. The release itself runs the
   checks that need a Mac (`.github/scripts/mac-checks.sh`): that the web app
   builds to the same bytes there, `install.sh`'s launchd service, and the
   tests of what only macOS has. If one does not pass, it stops before
   anything is signed. No schedule and no pull request runs them, so what has
   broken only on macOS since the last release shows here, when the tag is
   already pushed. To know before, which is optional, run them on the commit
   you are about to tag, and tag it once they have passed:

   ```sh
   gh workflow run macos-checks.yml --ref main   # prints the run's URL
   gh run watch <run-id> --exit-status
   ```

   That is one Mac for about a quarter of an hour; `-f check=web-reproducible`,
   `install-launchd` or `fs-guard` runs one of them.

   Hosted macOS runners are scarce: a job left waiting for one for about 15
   minutes is cancelled by GitHub, which says nothing about the checks. Start
   releases, dry runs and `macos-checks` runs during 00:00–07:00 UTC, which
   has had the lowest cancellation rate (virtually zero before late December
   2026, and still lower than 08:00–23:59 UTC during capacity tight spots). If
   a release or pre-release job is cancelled for runner capacity, wait at
   least 20 minutes before starting a re-run.

   ```sh
   git tag -a vX.Y.Z <commit> -m "Droppen vX.Y.Z"
   git push origin vX.Y.Z
   ```

   The tag must be the version in `crates/droppen-server/Cargo.toml` at that commit,
   and the commit must be on main: the workflow refuses to publish anything
   else. An RC instead tags a commit on an open pull request's branch, without
   merging it ([An RC from a pull request](#an-rc-from-a-pull-request)). A run
   of *release* for the tag shows up under *Actions* within a
   minute. If none does (a skip marker in the commit's message, or GitHub
   dropping the event), start it on the tag yourself; on a tag, with
   `dry_run` unticked, it is the release:

   ```sh
   gh workflow run release.yml --ref vX.Y.Z -f dry_run=false
   ```
4. **Nothing more to do.** The build jobs run (about half an hour, if Macs
   are to be had). Once they, the smoke tests and the checks on macOS have
   passed, the `release` job starts by itself. To stop a release that should
   not go out, cancel the run before then.
5. It signs and notarises the app (Apple usually takes a few minutes), makes
   the updater's files, checks the release, attests every file and
   publishes: a draft with every file, `latest.json` last, checked, then
   published as the latest release. Installed apps and
   `curl -fsSL https://droppen.app/install.sh | sh` take it at once. The
   `publish` job's summary lists every file with its sha256.

**When it fails.** Before publishing nothing is written: fix the cause and
*Re-run failed jobs* (or, for a fix in the source, a new version). A red
`mac-checks` means that a check failed on macOS, and names it. What the check
was doing is in its own error, among the run's annotations and at the end of
its step in `mac-build (aarch64)`; that step and that job show green, so that
the artifacts are kept. Re-run the failed jobs only for a fault of the network
or the runner: that takes one Mac and runs again only the checks that did not
pass, on the same source and artifacts; nothing is built again. A `mac-build`
or `mac-checks` that was cancelled without a single step got no Mac, and has
checked nothing.

If publishing failed after the draft was created, the draft stays (invisible):
look at it, delete it (`gh release delete vX.Y.Z --repo getdroppen/droppen`;
the tag stays), and re-run the `release` job (it signs again). A published
release is never changed.

**Not in the workflow**: a key rotation's transition release, and the
server-only releases after it until the next app
(`desktop/SIGNING.md`, "Rotating the key"), are made by hand with the scripts
the workflow runs (`desktop/SIGNING.md`, "Making a release"), which remain
the fallback whenever GitHub Actions cannot be used.

## An RC from a pull request

A prerelease, `vX.Y.Z-rc.N`, may be released from an open pull request's
branch, so the branch is built, signed and published through the real release
path without merging it. A stable release still has to be on main; **a stable
release from a branch is not supported yet**.

An RC is **server-only**: its notes must not name `Droppen-X.Y.Z-rc.N.dmg`,
the Linux app's files of that version, nor its `-linux-sources.tar`, or the
workflow would look for an app it does not ship. Naming the final version's
`Droppen-X.Y.Z.dmg` is fine: it is a later build, not this one's. Its notes
carry the bilingual banner, the phrases `test release` and `测试版本`, so it
reads as a test in both languages.

The packaging's version checks take a prerelease too, for CI (which builds the
Linux app on every pull request that touches the release workflow) and for a
manual `desktop_linux` dry run; a release still ships no app for an rc. Were
that to change, note that the .deb's version would be `X.Y.Z-rc.N`, which dpkg
orders *after* `X.Y.Z`: it would need `~rc.N` to sort below the final.

1. On the branch, write `docs/releases/vX.Y.Z-rc.N.md` with that banner, and
   change nothing else about the app.
2. Bump `version` in `crates/droppen-server/Cargo.toml` (and the
   `droppen-server` entry in `Cargo.lock`) to `X.Y.Z-rc.N`.
3. Commit and push the branch. Its pull request to main must be open, and its
   checks green and its diff reviewed before you tag: nothing stops for a
   review after that (the trust note, below). (An rc on a commit already
   merged, or on main, needs no open pull request to re-run.)
4. Tag the reviewed commit, `vX.Y.Z-rc.N`, and push the tag. Tag the commit,
   not the branch: a re-run after the branch moved on still releases the
   commit that was reviewed.
5. The run publishes a prerelease: built, signed, attested and published like
   a release, but marked prerelease, so it never becomes the latest release
   and does not move `latest.json`. Installed servers take it with
   `DROPPEN_VERSION=vX.Y.Z-rc.N` on the installer.
6. Fix a bad RC forward with the next `rc.N+1`; never move or re-create a
   published tag. A version must not be older than the newest existing
   `vX.Y.Z-rc.N` tag (an equal one is allowed, for a re-run of the same tag;
   a hand tag like `-rc.1-old` is ignored).

`scripts/cut-rc.sh vX.Y.Z-rc.N` does steps 2–4: it checks the branch, the open
pull request, that the version is not older than the newest RC and the tag
does not exist, and the notes' banner and server-only content, then bumps,
commits signed-off, lists the signing-sensitive files the pull request changes
(it stops for none of them), pushes, tags and pushes the tag. Its test is in
CI.

**The trust note.** An RC is released from a branch, so the `release` job —
the one holding the secrets — runs that branch's scripts
(`desktop/notarise.sh`, `desktop/updater-artifacts.sh`, the text checks,
`install.sh`), before anything is merged or reviewed as main's. Review the
pull request's diff — or, for an rc on main, the commits it adds — **before
you push the tag**, especially the signing-sensitive
paths: `.github/scripts/`, `.github/workflows/`, `scripts/` and `install.sh`.
The run's admission summary lists any of them the branch changes — an rc on
main has no branch and so no such list — but the run does not wait for
anyone to read it: it is a record, and a last chance to cancel.

A fork's pull request is refused: its branch is not this repository's, so the
scripts are not reviewed as this repository's; push the branch here. A pull
request to a branch other than main is refused too.

## What the workflow does

| job | runner | holds | what |
|---|---|---|---|
| `meta` | Linux | nothing | the version (the tag, or the source's for a dry run), whether it publishes (a `v*` tag of a commit on main, or an RC tag of a commit on an open pull request to main from this repository), whether it has the app and the Linux app (the notes' four Linux files, beside the DMG; the `.deb`'s maintainer no placeholder for a release; the Linux image's Rust this workflow's) |
| `web` | Linux | nothing | the public web build, once, for every binary to embed; and the site host's build of the same source (`www.droppen.app`'s pages), which no binary embeds and `web-manifest.json` lists |
| `tools` | Linux | nothing | cargo-about and tauri-cli, and llvm-lipo in an artifact of its own, for the build jobs: upstream's release files, each checked against `.github/release-tools.lock` (nothing built) |
| `signer` | Linux | nothing | `droppen-update-signer` (`desktop/update-signer`, with its format tests), built from this repository's locked sources as WebAssembly, for the `release` job; `sign.test.sh` holds it to the native program: the updater accepts both signatures of one file, with one key |
| `manifest-tool` | Linux | nothing | `droppen-update-manifest` (`desktop/core`), built from this repository's locked sources, for `verify`; apart from `signer`, so that none of its dependencies' build scripts runs beside the program that meets the updater key |
| `mac-build` | macOS ×2 | nothing | everything compiled for macOS, one job for aarch64 and one for x86_64, in this order: the server, as `scripts/release-public.sh` builds it; the smoke tests, which start that server once under each of its names (`.github/scripts/smoke-macos.sh`; the x86_64 one under Rosetta); the server packed and uploaded; then, with the app, the updater's signer tried as `release` will run it, with a public test key (`desktop/update-signer/sign.test.sh`, on the aarch64 one), and `desktop/build.sh --arch` around that server, with the app's notices from `notices` (sealed ad hoc, no DMG); last, after its last upload, on the aarch64 one, the checks only a Mac can make (`.github/scripts/mac-checks.sh`), whose failure leaves this job and its artifacts as they are |
| `mac-checks` | Linux; macOS only when a failure is run again | nothing | whether those checks passed (`.github/scripts/mac-checks-verdict.sh`): only three successes do, and without them `release` does not start. On a re-run after a failure, the checks that did not pass, again, on one Mac, on this run's source and artifacts |
| `server-linux` | Linux ×2 | nothing | the server for x86_64 and aarch64 (glibc 2.28): `scripts/build-linux-in-container.sh` in the image `scripts/build-linux.sh` pins |
| `notices` | Linux | nothing | `THIRD_PARTY_NOTICES` of the server's files (`scripts/third-party-notices.sh`) and of the app (`desktop/third-party-notices.sh`, and `--platform linux` for the Linux app): cargo-about reads the locked dependency graph for the targets it is given, not the binaries, so any machine writes the same file |
| `stage` | Linux | nothing | `scripts/release-public.sh --prebuilt --web-dist --site-dist --notices --no-macos-smoke --no-linux-smoke` with `web`'s builds (not built again here) and `notices`' file: the universal binary (`llvm-lipo`), whose slices must be the two servers `mac-build` started, byte for byte; the tarballs and their checks (the binary checks on the programs in them, the tarballs in parallel), `SHA256SUMS`, `install.sh`, the INSTALL texts, `NOTES.md`, `web-manifest.json` (checked against the web build the binaries embed) |
| `smoke-linux` | Linux x86_64, Linux arm64 | nothing | both Linux tarballs, unpacked, on Debian 10 |
| `desktop` | Linux | nothing | `desktop/build.sh --from-apps`: the two apps' main programs fused with `llvm-lipo`, the staged universal server put in, and checked as a build (nothing compiled; not sealed, which only a Mac can do and `release` does over any seal) |
| `desktop-linux` | Linux x86_64, Linux arm64, Linux | nothing | only with the Linux app: `.github/workflows/desktop-linux.yml`, which `desktop-linux-nightly.yml` also runs daily at 00:00 UTC on `main` (and on demand via `workflow_dispatch`). `desktop/build-linux.sh` for each architecture, with that architecture's server from `server-linux` and the Linux notices from `notices`: Ubuntu 22.04 by digest, the bundling without the network with the AppImage tools of `.github/release-tools.lock`, every check, `LIBRARIES-<arch>.txt`, then the Ubuntu source of every package the AppImage carries, from the same image's apt lists. The smoke tests: each `.deb` and AppImage on Ubuntu 22.04, Debian 12 and Ubuntu 24.04, and the AppImage through FUSE. `Droppen-X.Y.Z-linux-sources.tar` (`desktop/linux/sources-tar.sh`) |
| `release` | macOS | every secret (no write token, no OIDC token) | the text check with the names; `install.sh`, `LICENSE`, the INSTALL texts and `NOTES.md` compared with the source; with the app, `desktop/notarise.sh` (Developer ID, notarised, stapled, the DMG) and the keychain deleted, then `desktop/updater-artifacts.sh --no-manifest` with `droppen-update-signer` (the archive and its signature); with the Linux app, its text checked with the names (`.github/scripts/release-text-check-linux.sh`: the `LIBRARIES` files, the `.deb`s' control file, licence and notices read out by name, `README.AppImage`; for a release, the `.deb`s' `Maintainer` a contact), then each AppImage's update signature (`droppen-update-signer sign`, which reads its bytes); once `install.sh` pins the release key, the signature over the server's `SHA256SUMS` ([The release key](#the-release-key)) |
| `verify` | Linux | nothing | `latest.json` by `droppen-update-manifest write` (which verifies the signature with `tauri.conf.json`'s key; with the Linux app, `--linux` for both AppImages); `scripts/publish-release.sh --dry-run` (with the Linux app `--desktop-linux`), every check (`latest.json` against its archive, its AppImages and the key included) against this repository's releases, read-only, the DMG held to the sha256 `release` put out for the one its Mac accepted (`--notarised-dmg`); its `SHA256SUMS` |
| `publish` | Linux | `contents: write`, the OIDC token; only when publishing a `v*` tag | the attestations of every file (the Linux app's nine with it) and `scripts/publish-release.sh --verify-tag --skip-manifest-check --notarised-dmg --sums-expected` (with the Linux app `--desktop-linux`): the release of the tag, made once |

### What needs a Mac, and what does not

GitHub often has no macOS runner to give. A job that never gets one is
cancelled after about 15 minutes, and one such job stops the release, so a job
runs on a Mac only when it has to:

- **Compiling for macOS** links against Apple's SDK, which is licensed for use
  on Macs. `mac-build` does it, one job per architecture; each also starts
  its server, which only a Mac can. The aarch64 one then runs the checks that
  need macOS itself, on the machine it has already: a job of their own would be
  one more Mac to wait for.
- **Signing, notarising, stapling, and asking Gatekeeper** use Apple's tools.
  `release` does all of it, and holds the secrets, so none of them is ever on
  another machine.

The rest reads, repacks or checks files, which gives the same result anywhere:

- The updater's signer runs in `release`, on a Mac, but is built on Linux as
  WebAssembly, which Rust links without anything of Apple's.
  `desktop/update-signer/sign.mjs` runs it with the Node the runner image
  has (24.24.0 or newer, or it refuses: nothing is downloaded), gives it the
  key's two variables and the one directory it signs in, and runs it only if
  its bytes have the sha256 `signer` put out. `mac-build` runs the same on
  the same kind of Mac with a public test key, so a runner image that cannot
  do it stops the run before anything is signed.
- Universal binaries: `llvm-lipo` writes the bytes Apple's `lipo` writes.
  Either way `stage` takes the result apart again and compares each slice
  with the binary that ran on the Mac. The universal server itself is not
  started on a Mac.
- The app from `desktop` has no ad hoc seal, because only `codesign` makes
  one. `desktop/notarise.sh` signs with `--force` over whatever is there, and
  gives the same signature with or without it. To try the app of a dry run on
  a Mac, take `desktop-app-<arch>` from `mac-build`, which is sealed.
- The DMG's notarisation: `release` puts out the DMG's sha256 once
  `stapler validate` and `spctl` accepted that file. `verify` and `publish`
  take that file only, byte for byte: that is what vouches for it.
  `scripts/dmg-ticket.mjs` checks its structure besides: every byte outside
  its signature is what was signed, and the stapled ticket lists that
  signature. It cannot tell who signed either. Only a Mac asks Apple.
- A release without the app carries the DMG of the release before it, and no
  job of it on a Mac looks at that DMG. It must be the file that release's
  `SHA256SUMS` lists, and `gh attestation verify` must accept that
  `SHA256SUMS` as attested by `release.yml`, on that release's tag, with the
  bundle on the release. The release that first had the DMG had stapler and
  Gatekeeper accept it. `scripts/publish-release.sh` does this, and refuses a
  release without the attestation (one made by hand): on a Mac, by hand, it
  can still be carried from, where stapler checks the DMG.

The checks at the end of `mac-build`, for a release, an RC and a dry run
alike:

- `web-reproducible`: the web app and the site's build of it, made again on
  the Mac, are the ones `web` made on Linux, every file of them. Those are the
  builds `web-manifest.json` lists; the binaries embed the first.
- `install-launchd`: `install.sh` installs the server `mac-build` made as a
  real launchd service, a terminal opens in it, and the uninstall leaves
  nothing running (`scripts/install-service.test.mjs`).
- `fs-guard`: the tests of the ACP file guard and of the hosted MCP servers'
  processes, which rely on what only macOS has.

The trust boundaries:

- **The build jobs run dependency code and hold nothing.** `web`, `tools`,
  `notices`, `manifest-tool`, `mac-build`, `server-linux`, `stage`,
  `smoke-linux`, `desktop` and `desktop-linux` run npm install scripts, Rust build scripts
  and the programs they build, so they have no secret, no write token and no
  OIDC token.
  Whatever they make is untrusted data from then on. `mac-build` builds the
  server and then the app on one machine, so the two are less apart than when
  each had its own: what the app's build runs starts only after the server is
  checked, uploaded and its sha256 put out, but a build script that took over
  the machine could still reach that output. The checks that come last run npm
  packages and test dependencies on that machine too. They start after the
  last upload and its sha256, in a directory of their own, on copies, and
  nothing they write is read: later jobs take only the tars with those sha256,
  and `mac-checks` reads the outcome GitHub recorded for each step. Code that
  took over the machine is not kept out by this, any more than a build
  script's.
- **Artifacts are pinned and fenced.** Each artifact is a tar whose sha256
  its job puts out as a job output, which no other job can change. A job
  that takes one checks the download against that output, so an artifact
  replaced in the meantime is refused, however long the job waited, and
  unpacks it into an empty directory of its own, only if every member is a
  plain file or directory on the expected paths
  (`.github/scripts/unpack-artifact.sh`).
  Two artifacts never share a directory. An artifact is a plain tar, read by
  the system's `tar` with the system's `PATH`: tar picks a decompressor by an
  archive's first bytes, whatever its options say, and runs it from `PATH`,
  so a compressed one is refused before tar sees it
  (`.github/scripts/tar-guard.sh`).
- **One job holds the secrets.** `release` is the only job in the `release`
  environment, whose secrets GitHub gives to runs on main and on `v*` tags
  only, whatever a workflow on another branch says. Nobody approves the run:
  what keeps the secrets is who can push a `v*` tag or merge into main, and
  what `release` waits for is that every job before it passed, `mac-checks`
  among them. A job gets all the secrets it names when it starts, for its
  whole run, so what runs in it is kept to what can be read in a few minutes:
  - this repository's scripts (`desktop/notarise.sh`,
    `desktop/updater-artifacts.sh`, the text checks), read from the
    checked-out commit;
  - Apple's tools (`codesign`, `notarytool`, `stapler`, `hdiutil`, `spctl`);
  - one program of ours, `droppen-update-signer` (`desktop/update-signer`:
    minisign, its scrypt and Ed25519 code, base64; about 25 crates), built
    by `signer` (a job without secrets) from this repository's locked
    sources and checked by sha256. It is WebAssembly, run by the Node of the
    runner image through this repository's `desktop/update-signer/sign.mjs`,
    which refuses to sign where a signature is already, and leaves none when
    signing fails. `ci.yml`'s `update-signer` runs the same tests on every
    pull request that touches it.

  No third-party build tool (tauri-cli, cargo, npm) runs there, nor the
  manifest tool (its 80 crates run in `verify`, which holds nothing), and
  nothing from an artifact is run: the app, the DMG, the AppImages, the
  `.deb`s and the tarballs are only read, signed and handed on; the staged
  tarballs and the `.deb`s are read member by member, never unpacked by their
  own paths, each a gzip of a plain tar that the system's `gzip` and `tar`
  read with the system's `PATH` (`.github/scripts/tar-guard.sh`). The job has no write token and no OIDC
  token (`contents: read`), so a dry run never holds one. Each step gets only
  the secrets it uses in its own `env:`: the Developer ID and the notary's
  password the keychain and notarisation steps (the keychain is deleted right
  after, whatever happened), the updater key the updater step, the names the
  text checks.
- **The updater's signer is ours, and checked against the Tauri updater.**
  `droppen-update-signer` writes what `tauri signer sign --app-version`
  (tauri-cli 2.12.3) writes: a minisign signature (minisign 0.9, as
  tauri-cli), the same untrusted comment, and the trusted comment
  `timestamp:…`, `file:Droppen.app.tar.gz`, `version:<version>` (tab
  separated), from the key in Tauri's format (base64 of the encrypted
  minisign secret key, and its password). Its tests make keys the way
  `tauri signer generate` does, read a key tauri-cli made, and verify every
  signature the way tauri-plugin-updater 2.14.1 does (minisign-verify, then
  the signed version against the announced one, `requireSignedVersion`);
  `desktop/core`'s `update.rs` tests check one of its signatures with the
  app's own checks, version and file name included. `signer` runs those
  tests on every run, and `sign.test.sh` signs with the WebAssembly build and
  checks the signature the same way. Before the first release of the app it signs, run the
  updater's end-to-end test once (`desktop/e2e-updater-macos.sh`, on the
  Mac): the real app then takes an update signed by it
  (`updater-artifacts.sh --test-build` signs with it).
- **Write and OIDC tokens only in `publish`.** `publish` has no
  environment: it holds no secret, only the tokens
  GitHub makes for this run (`contents: write` on this repository, and the
  OIDC token that signs the attestations), and runs only when `meta` says
  the run publishes (a `v*` tag of a commit on main), after `release` and
  `verify` succeeded. What protects those tokens is that
  only the owner can push a `v*` tag (the tag ruleset), and that every
  attestation names the workflow and the ref it ran for: a release attested
  for anything but `refs/tags/vX.Y.Z` by `release.yml` fails the check
  users run ([Verifying a download](#verifying-a-download)). It runs this
  repository's scripts, `gh` and GitHub's attest action, on files handed over
  by sha256 (`publish-release.sh --skip-manifest-check`: `verify` checked
  `latest.json`; `--notarised-dmg`: `release` checked the DMG).
- **What is attested is what was checked, and what is published.** `verify`
  writes the release's `SHA256SUMS`; `publish` attests it with every file,
  and refuses to write anything unless its own is the same
  (`--sums-expected`).
- **No caches.** Every dependency is fetched and built afresh, so no earlier
  run can leave anything for a release to pick up.
- **Prebuilt tools, pinned.** cargo-about (the notices) and tauri-cli (the
  app's build, for macOS and Linux) are not built here, nor the AppImage
  tools tauri-cli's bundler runs for the Linux app (linuxdeploy, AppRun and
  the type2 AppImage runtime, a tagged release of each, never `continuous`).
  Nor is llvm-lipo (universal binaries on Linux), one program out of LLVM's
  release archive. They are upstream's release files
  (EmbarkStudios/cargo-about, tauri-apps/tauri, llvm/llvm-project,
  tauri-apps/binary-releases, AppImage/type2-runtime), for
  the versions the source or the lock pins, each downloaded from the one URL
  `.github/scripts/fetch-release-tool.sh` makes from the tool, the version
  and the platform (the lock's url must be exactly it) and checked against
  the sha256 in `.github/release-tools.lock`; any difference fails the run,
  and nothing falls back to building. The trust is upstream's release plus
  our pinned hash. Of them, only LLVM publishes an attestation for its file.
  When a person makes new pins for a version bump,
  `scripts/update-release-tool-pins.sh` checks them against the sha256
  GitHub records, LLVM's attestation (it stops without one that verifies),
  cargo-about's `.sha256` and the runtime's upstream GPG signature. The
  workflow never fetches a hash, and the tools run in build jobs only; the
  Linux app's build runs the AppImage tools without the network.
- **Pinned inputs.** Every action by commit; Rust 1.98.1 (rustup checks its
  downloads; the Linux app's image takes rustup-init by sha256); Node as in
  `.nvmrc`; pnpm as in `package.json`; the Linux images by digest (the
  server's and the Linux app's Ubuntu 22.04), zig by sha256; crates and npm
  packages by their lockfiles; Apple's Developer ID G2 intermediate
  certificate by sha256. The Linux app takes its Ubuntu libraries from the
  live jammy archive, in the versions `LIBRARIES-<arch>.txt` records, and
  their sources from the same image's apt lists: those very versions, or —
  when the index has already moved past one — the same version from the
  archive's own pool, checked against its `.dsc` hashes (the log says which),
  and nothing at all when neither can be fetched.
- **Names stay out of the log.** The release text check's list of personal
  names (`RELEASE_FORBIDDEN_ENV`) reaches only the `release` job's text checks; the
  build jobs check for "Kilerd" only (`DROPPEN_RELEASE_NAMES_DEFERRED`). A hit
  is reported by its line number only (`DROPPEN_RELEASE_TEXT_QUIET`), and the
  names are masked in the log.

## Verifying a download

Every file of a release from v0.2.127 on has an attestation. With the
[GitHub CLI](https://cli.github.com) (logged in), check that this
repository's release workflow built the file for that very tag:

```sh
gh attestation verify droppen-vX.Y.Z-macos-aarch64.tar.gz --repo getdroppen/droppen \
  --signer-workflow getdroppen/droppen/.github/workflows/release.yml \
  --source-ref refs/tags/vX.Y.Z
```

Add `--bundle droppen-vX.Y.Z.sigstore.json` (a file of the same release) to
check against the bundle rather than GitHub's record of it. `SHA256SUMS` is
attested too, so checking it once and then the files against it
(`shasum -a 256 -c --ignore-missing SHA256SUMS`) is the same. The desktop app
is also signed with the Developer ID and notarised by Apple
(`spctl --assess -vv /Applications/Droppen.app`), and installed apps check each
update's minisign signature (`desktop/SIGNING.md`, "The updater"); the
AppImages' are on the release beside them (`Droppen-X.Y.Z-<arch>.AppImage.sig`),
and `Droppen-X.Y.Z-linux-sources.tar` holds the source of what they carry
besides Droppen. The web
app's build can be rebuilt byte for byte from the source
([web-integrity.md](web-integrity.md)); the binaries are not reproducible yet,
so for them the attestation is what ties a file to its source.

`https://droppen.app/install.sh` serves the installer of the release Droppen
Hub was built from: that release's `install.sh`, byte for byte (an attested
file that never changes once published, not whatever main holds at the
moment), compiled into the hub and named by its sha256 in
`/.well-known/droppen-build` (`install_sh`). Not a redirect to the latest
release's file: whoever could replace a release's files could otherwise
replace the installer, and the release key it pins with it. So the hub
follows releases: one that changes `install.sh` reaches `curl … | sh` once
the hub is built from it (below, "Rotating it").

## The release key

What `install.sh` checks before it trusts a checksum, so that the files it
downloads are the ones the `release` job saw, wherever they were
downloaded from:

- **What is signed.** The server's `SHA256SUMS` as `stage` made it (the
  server's tarballs, nothing else), published as `SHA256SUMS-server`, and
  `SHA256SUMS-server.sig`: an ECDSA P-256 signature over it with SHA-256, in
  the DER form `openssl dgst -sha256 -sign` writes. The release's own
  `SHA256SUMS` also lists the desktop app's files (the Linux app's too) and
  `latest.json`, which `verify` writes after that job; its attestation
  covers it.
- **Who signs.** The `release` job alone, with the
  environment secret `INSTALL_SIGNING_KEY`; it checks the signature against
  the key `install.sh` pins before handing it on. `verify` and `publish`
  check it again (`scripts/publish-release.sh`), which refuses a release
  whose `install.sh` pins a key and that has no good signature. Every file is
  attested as before, these two included.
- **What checks it.** `install.sh` pins the public key (`SUMS_KEY`;
  `scripts/install-key.sh scripts/install.sh` prints it) and checks with
  `openssl dgst -sha256 -verify`, which macOS's own `/usr/bin/openssl`
  (LibreSSL) and every Linux openssl can do; nothing else to install. Not the
  attestation: checking a Sigstore bundle takes `gh` or `cosign`, which a
  `curl … | sh` does not have. Not the updater's minisign key either:
  minisign is Ed25519, which macOS's openssl cannot verify, and a key has
  one job. Without `openssl` (a minimal Linux), or for a release from before
  the key, `DROPPEN_ALLOW_UNSIGNED=1` installs by `SHA256SUMS` alone; a
  signature that does not check out is never overridden. `install.sh` also
  downloads over https only (or plain http from this device, for a test
  server).
- **Until the key is set**, `SUMS_KEY=''`: nothing is signed and `install.sh`
  goes by `SHA256SUMS`, as before.

**Setting it up, once** (the owner, on the release Mac):

```sh
umask 077
openssl ecparam -name prime256v1 -genkey -noout -out ~/.config/droppen/install-signing.pem
gh secret set INSTALL_SIGNING_KEY --env release --repo getdroppen/droppen < ~/.config/droppen/install-signing.pem
openssl ec -in ~/.config/droppen/install-signing.pem -pubout
```

and put the public key the last command prints into `scripts/install.sh`,
in place of `SUMS_KEY=''`, exactly so:

```sh
SUMS_KEY='-----BEGIN PUBLIC KEY-----
<the two lines of base64>
-----END PUBLIC KEY-----'
```

`scripts/install-key.sh scripts/install.sh` must print it back. From the
first run on a commit with the key pinned, `release` refuses to run without
the secret, and a key that is not the pinned one. Keep a copy of the private
key offline as well. A release made by hand
(`desktop/SIGNING.md`, "Making a release") signs with it too, from
`~/.config/droppen/install-signing.pem` on the release Mac.

**Rotating it**: a new key pair, the secret replaced, the new public key in
`install.sh`, then a release. Each release's `install.sh` checks that
release's signature, so an older release is installed with its own
installer:
`curl -fsSL https://github.com/getdroppen/droppen/releases/download/<tag>/install.sh | DROPPEN_VERSION=<tag> sh`.
`https://droppen.app/install.sh` is the installer of the release Droppen Hub
was built from (above), so **the release that rotates the key is followed at
once by building and deploying the hub from it**: until then droppen.app
hands out the previous installer, which pins the old key and so refuses the
new release's checksums (it installs nothing). That window is accepted; the
hub's deploy refuses to go out with an installer that is not the newest
release's.

## Once: the release environment

What the owner sets up once (*Settings* of getdroppen/droppen), before the
first tag:

1. **The environment `release`** (*Settings → Environments*; the first run of
   the workflow creates it bare, with no rules):
   - *Deployment branches and tags*: selected only, the tag pattern `v*` and
     the branch `main` (dry runs from main: they sign, and never publish).
     *Allow administrators to bypass* off.
   - *Required reviewers*: none now, so a run signs as soon as everything
     before `release` has passed. To have GitHub ask before each run signs,
     add the owner here, with *Prevent self-review* off (the owner approves
     the owner's tags); the workflow needs no change, and the run then waits
     at `release` for *Review deployments → Approve* on its page.
2. **Its secrets** (*Add environment secret*, or
   `gh secret set <NAME> --env release --repo getdroppen/droppen`), from the
   release Mac's files, since secrets cannot be read back:

   | secret | from |
   |---|---|
   | `APPLE_CERTIFICATE` | `base64 -i ~/.config/droppen/developer-id.p12` |
   | `APPLE_CERTIFICATE_PASSWORD` | the `.p12`'s password |
   | `APPLE_SIGNING_IDENTITY` | `Developer ID Application: <name> (<team id>)` |
   | `APPLE_TEAM_ID` | the team id |
   | `KEYCHAIN_PASSWORD` | any random string (the run's throwaway keychain) |
   | `APPLE_ID` | the Apple ID that notarises |
   | `APPLE_PASSWORD` | an app-specific password of it (appleid.apple.com) |
   | `TAURI_SIGNING_PRIVATE_KEY` | `< ~/.config/droppen/tauri-updater.key` (it signs the Mac app's updates and the AppImages') |
   | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | `< ~/.config/droppen/tauri-updater.key.password` |
   | `RELEASE_FORBIDDEN_ENV` | `< ~/.config/droppen/release-forbidden.env` (the whole file; its names must hash to `RELEASE_TEXT_NAMES_SHA256` in `scripts/release-text-check.sh`) |
   | `INSTALL_SIGNING_KEY` | `< ~/.config/droppen/install-signing.pem` ([The release key](#the-release-key); needed once `install.sh` pins it) |

   Then **delete the repository's own copies** of the Apple and Tauri
   secrets (*Settings → Secrets and variables → Actions → Repository
   secrets*): any workflow on any branch can read a repository secret.
3. **A tag ruleset** that lets only the owner create, move or delete `v*`
   tags, and **immutable releases** (*Settings → General → Releases*): a
   published release's files cannot change. `publish-release.sh` uploads
   everything to the draft first, so it works with them.
4. **The `pr-guard` check** (`.github/workflows/pr-guard.yml`,
   `no-skip-markers`) among main's required checks: it fails a pull request
   whose title or commit messages carry a CI skip marker.

Without `RELEASE_FORBIDDEN_ENV` a dry run checks the text for "Kilerd" only
and says so; a release stops.

## The move from getdroppen/releases

Up to v0.2.126 releases were published at getdroppen/releases, and the
desktop app up to 0.2.126 reads `latest.json` there and downloads updates
only from that repository's releases. So v0.2.127, the first release here,
is also published there once, by hand, by the operator (CI has no token for
that repository):

```sh
scripts/bridge-release.sh v0.2.127 --dry-run
scripts/bridge-release.sh v0.2.127
```

It downloads this repository's release, checks every file against
`SHA256SUMS` and its attestation, rewrites only `latest.json`'s addresses
(the archive's and the notes') to getdroppen/releases, and publishes the same
files there as the latest release (with `scripts/publish-release.sh`).
Installed apps update to v0.2.127 from it, and from then on read this
repository. Then getdroppen/releases is archived, not deleted: its releases
stay where older links point. The hub's `/install.sh` redirect moves to this
repository's `install.sh` once v0.2.127 is published.
