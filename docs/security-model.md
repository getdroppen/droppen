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
  - a record of the last 30 days' changes to how you sign in: which change,
    from which device, and the passkey's name;
  - the IP address of every request and connection (its rate limits are keyed
    on it);
  - the User-Agent of every request, of which it keeps only a short name for
    each browser or phone — what the device is and which browser, such as
    "iPhone · Safari" — so the devices page can tell them apart; never the
    User-Agent itself;
  - each device's and computer's random id and public keys, when it was
    registered and last seen, when a computer went online or offline, which
    relays it is on and its round trip to each (a rough location), and the
    version and protocol features the local program declares;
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
  GitHub and serves them ([web-deploy.md](web-deploy.md), in Chinese).
  `droppen.app` is the Hub's own address: it sends visitors on to
  `www.droppen.app`, and still answers some of the app's older addresses with the
  web app of a release. A page changed at any of these places, or by someone with
  access to our accounts there, could use the keys your browser holds, and
  end-to-end encryption does not prevent that. The web app is a reproducible
  build of `web/`, and `node scripts/verify-web.mjs` compares what a site serves
  at that moment with a release, or with your own build of `main`
  ([web-integrity.md](web-integrity.md), in Chinese). It cannot rule out a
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
  AppImage take updates from GitHub and check them with a key built into the app.
- **Releases are attested.** Every release file has a build provenance
  attestation that ties it to this repository's release workflow and its tag:
  [Verify a download](install.md#verify-a-download).

Droppen is in beta: its encryption design has had internal security reviews,
not an external audit. Report a flaw privately, as
[SECURITY.md](../SECURITY.md) describes.

## Design documents

The current description of the key model, the protocol and the threat model is
[droppen.app/security](https://www.droppen.app/security).
[hub-api/](hub-api/README.md) documents, in English, every Hub route and message
this code uses. The rest of the design notes are in Chinese:

- [local-aggregator.md](local-aggregator.md): the three programs, the
  open-source boundary, signing in from the local settings, the local gateway.
- [passkeys.md](passkeys.md): signing in to the Hub with a passkey, and the
  optional passkey unlock for new devices.
- [web-integrity.md](web-integrity.md): what the web app check proves and what
  it does not.
- [cross-machine-architecture.md](cross-machine-architecture.md): the first
  design draft, from October 2026. Parts of it are out of date; it is kept for
  the implementation notes that the code refers to.
