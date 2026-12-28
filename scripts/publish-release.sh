#!/usr/bin/env bash
# Publish a release on getdroppen/droppen (the source repository's own
# releases; DROPPEN_RELEASE_REPO names another, as scripts/bridge-release.sh
# does): the server scripts/release-public.sh staged and, with --desktop, the desktop
# app desktop/SIGNING.md made (notarised DMG, updater archive, signature,
# latest.json), and with --desktop-linux the Linux app beside it (AppImages
# and their signatures, .debs, LIBRARIES files, the libraries' sources).
# Installed desktop apps read `latest.json` from the repository's
# *latest* release, so every release carries one, uploaded last, and a release
# becomes the latest only once it has it:
#
#   1. checks everything first: the staged files against their SHA256SUMS; the
#      desktop files, and their latest.json against the archive (and the
#      AppImages) and tauri.conf.json's updater key; that no release (draft or
#      not) is called <version> yet, and that <version> is newer than the
#      latest release;
#   2. picks the release's latest.json:
#        --desktop: the one desktop/updater-artifacts.sh wrote for <version>;
#        otherwise the one installed apps read today, carried forward
#        unchanged: the latest release's (or --manifest-from's, only when the
#        latest release has none). It must come from a published release that
#        is not a prerelease, announce a version older than <version>, and
#        verify against the archive it names, downloaded from that version's
#        release (also published, not a prerelease);
#      and without --desktop, the app's DMG for the download page: the one on
#      the release the manifest comes from (or the latest release), carried
#      forward too, with the Linux app's files when its latest.json offers
#      the AppImages (never an AppImage without its sources tar). The DMG must
#      be the file that release's SHA256SUMS lists, and release.yml must have
#      attested that SHA256SUMS on that release's tag (without the
#      attestation, only a Mac can carry the DMG: stapler checks it there);
#      and, when the release's install.sh pins a release key (SUMS_KEY,
#      scripts/install-key.sh), that SHA256SUMS-server.sig in the server's
#      directory is a good signature over its SHA256SUMS with that key;
#   3. creates <version> as a DRAFT with the server's files (a draft is
#      invisible, and GitHub's "latest" never points at one), uploads the
#      desktop files (or the carried DMG), the Linux app's (or the carried
#      ones), then latest.json LAST;
#   4. checks that the draft holds exactly those files, sizes and all;
#   5. publishes it and marks it latest, in one step;
#   6. checks that .../releases/latest/download/latest.json is now this file.
#
#   scripts/publish-release.sh <version> --server <dir> [--desktop <dir> [--desktop-linux <dir>]]
#                              [--notarised-dmg <sha256>]
#                              [--manifest-from <tag> | --no-manifest]
#                              [--verify-pubkey <file>] [--dry-run [--local-only]]
#                              [--sums-out <file>] [--sums-expected <file>]
#                              [--skip-manifest-check] [--sums-only <file>]
#                              [--verify-tag]
#
#   <version>        the tag, e.g. v0.2.125: the one release-public.sh was given
#   --server         release-public.sh's --out directory
#   --desktop        desktop/build.sh's --out directory once desktop/SIGNING.md
#                    is done with it: the notarised Droppen-<x.y.z>.dmg, and
#                    updater/ (desktop/updater-artifacts.sh --out <dir>/updater)
#   --desktop-linux  with --desktop (the two apps ship together, under one
#                    latest.json, which must offer the AppImages): the Linux
#                    app's files, side by side: Droppen-<x.y.z>-<arch>.AppImage
#                    and its .sig for x86_64 and aarch64, droppen_<x.y.z>_amd64.deb
#                    and _arm64.deb, LIBRARIES-x86_64.txt and -aarch64.txt, and
#                    Droppen-<x.y.z>-linux-sources.tar. Once a published
#                    latest.json offers the AppImages, --desktop without it is
#                    refused: AppImage installs would find no update again
#   --notarised-dmg  with --desktop off a Mac, where nothing can ask Gatekeeper:
#                    the sha256 of the DMG that `stapler validate` and `spctl`
#                    accepted on a Mac (release.yml's release job puts it out).
#                    The DMG must be that very file, and its ticket is read by
#                    scripts/dmg-ticket.mjs. On a Mac, stapler checks it here,
#                    and it must be that file too when this is given
#   --manifest-from  without --desktop, when the latest release has no
#                    latest.json: carry this release's
#   --no-manifest    without --desktop: publish no latest.json; refused once
#                    any published release has one (before the first app with
#                    the updater is released, desktop/SIGNING.md, "Rules for a
#                    release")
#   --verify-pubkey  during a key rotation only (desktop/SIGNING.md, "Rotating
#                    the key"): the .pub file of the key the latest.json being
#                    published is signed with — the old key, which installed
#                    apps trust — instead of tauri.conf.json's new one
#   --dry-run        read and check everything (the carried manifest and its
#                    archive are downloaded and verified) and print the writes
#                    instead of making them
#   --local-only     with --dry-run only: check the files of step 1 and stop,
#                    asking the repository nothing (a dry run of a version
#                    that is published already: release.yml's dry runs of
#                    itself). --sums-out then lists no carried files.
#   --sums-out       also write the release's SHA256SUMS (the server's
#                    tarballs, then the desktop app's or the carried files,
#                    and latest.json) to <file>, with --dry-run too
#   --sums-expected  stop before the first write unless the release's
#                    SHA256SUMS is <file>, byte for byte: release.yml attests
#                    every file it publishes before publishing, SHA256SUMS
#                    made by a --dry-run --sums-out among them
#   --skip-manifest-check  do not run droppen-update-manifest (latest.json
#                    against its archive and the key): for a caller that ran
#                    these checks in a job of its own and holds this run to
#                    their result with --sums-expected (release.yml: the job
#                    that publishes runs nothing built from dependencies)
#   --verify-tag     the tag must exist in the repository already, and the
#                    release is made for it (in the source repository, whose
#                    tag release.yml runs on; without it, publishing a release
#                    creates its tag at the default branch's head)
#   --sums-only      write the release's SHA256SUMS to <file> and stop: the
#                    checks of a --dry-run but those of --skip-manifest-check,
#                    and nothing written (release.yml's attest job)
#
# A prerelease version (v1.2.3-rc.1) is published as a GitHub prerelease,
# never marked latest, with no latest.json and no desktop app: installed apps
# never read it.
#
# If a step after the draft was created fails, the draft stays (invisible):
# look at it, delete it (gh release delete <version> --repo <repo>) and run
# this again.
#
# Needs: gh (logged in, with write access to the repository), node, shasum,
# curl, and cargo for the desktop workspace (droppen-update-manifest).
#
# Environment:
#   DROPPEN_RELEASE_REPO     the repository to publish in (getdroppen/droppen)
#   DROPPEN_UPDATE_MANIFEST  a built droppen-update-manifest to use instead of
#                            `cargo run` in desktop/
#   DROPPEN_PUBLISH_RETRY_SECONDS  the pause between the last step's six tries (5)
#
# Tested by scripts/publish-release.test.mjs, against a stand-in gh.
set -euo pipefail

RELEASE_DIE_NAME='publish-release'
# shellcheck source=release-lib.sh
. "$(cd "$(dirname "$0")" && pwd -P)/release-lib.sh"

usage() { release_usage '/^# Needs:/'; }

VERSION=""
SERVER=""
DESKTOP=""
DESKTOP_LINUX=""
MANIFEST_FROM=""
NO_MANIFEST=0
DRY_RUN=0
LOCAL_ONLY=0
SKIP_MANIFEST_CHECK=0
SUMS_ONLY=0
VERIFY_TAG=0
SUMS_OUT=""
SUMS_EXPECTED=""
VERIFY_PUBKEY=""
NOTARISED_DMG=""
while [ $# -gt 0 ]; do
  case "$1" in
    --server) SERVER=${2:?--server needs a directory}; shift 2 ;;
    --desktop) DESKTOP=${2:?--desktop needs a directory}; shift 2 ;;
    --desktop-linux) DESKTOP_LINUX=${2:?--desktop-linux needs a directory}; shift 2 ;;
    --notarised-dmg) NOTARISED_DMG=${2:?--notarised-dmg needs a sha256}; shift 2 ;;
    --manifest-from) MANIFEST_FROM=${2:?--manifest-from needs a tag}; shift 2 ;;
    --no-manifest) NO_MANIFEST=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --local-only) LOCAL_ONLY=1; shift ;;
    --sums-out) SUMS_OUT=${2:?--sums-out needs a file}; shift 2 ;;
    --sums-expected) SUMS_EXPECTED=${2:?--sums-expected needs a file}; shift 2 ;;
    --skip-manifest-check) SKIP_MANIFEST_CHECK=1; shift ;;
    --verify-tag) VERIFY_TAG=1; shift ;;
    --sums-only) SUMS_ONLY=1; DRY_RUN=1; SKIP_MANIFEST_CHECK=1; SUMS_OUT=${2:?--sums-only needs a file}; shift 2 ;;
    --verify-pubkey) VERIFY_PUBKEY=${2:?--verify-pubkey needs a path}; shift 2 ;;
    -h|--help) usage ;;
    -*) echo "unknown option: $1" >&2; usage ;;
    *) [ -z "$VERSION" ] || usage; VERSION=$1; shift ;;
  esac
done
[ -n "$VERSION" ] && [ -n "$SERVER" ] || usage
[[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "version must look like v1.2.3, not $VERSION"
PLAIN=${VERSION#v}
PRERELEASE=0
case "$PLAIN" in *-*) PRERELEASE=1 ;; esac
if [ -n "$DESKTOP" ] && { [ -n "$MANIFEST_FROM" ] || [ "$NO_MANIFEST" = 1 ]; }; then
  die "--desktop brings its own latest.json; --manifest-from and --no-manifest are for a release without the desktop app"
fi
[ -z "$MANIFEST_FROM" ] || [ "$NO_MANIFEST" = 0 ] || die "--manifest-from and --no-manifest are exclusive"
# One latest.json, in --desktop's updater/, serves both apps, for one version.
[ -z "$DESKTOP_LINUX" ] || [ -n "$DESKTOP" ] \
  || die "--desktop-linux needs --desktop: the Linux and macOS apps ship together, under one latest.json"
[ "$LOCAL_ONLY" = 0 ] || [ "$DRY_RUN" = 1 ] || die "--local-only is for a --dry-run: a release is published only after every check"
[ -z "$SUMS_EXPECTED" ] || [ -f "$SUMS_EXPECTED" ] || die "--sums-expected $SUMS_EXPECTED: no such file"
[ "$SKIP_MANIFEST_CHECK" = 0 ] || [ -z "$VERIFY_PUBKEY" ] || die "--verify-pubkey is a manifest check; it does not go with --skip-manifest-check or --sums-only"
if [ "$PRERELEASE" = 1 ] && { [ -n "$DESKTOP" ] || [ -n "$MANIFEST_FROM" ]; }; then
  die "$VERSION is a prerelease: it never becomes the latest release, so it carries neither the desktop app's update nor latest.json"
fi
# Only a Mac can ask whether Gatekeeper accepts the DMG. Anywhere else, the
# caller names the file a Mac accepted.
[ -z "$NOTARISED_DMG" ] || [ -n "$DESKTOP" ] || die "--notarised-dmg is for the DMG of --desktop"
[ -z "$NOTARISED_DMG" ] || [[ "$NOTARISED_DMG" =~ ^[0-9a-f]{64}$ ]] || die "--notarised-dmg $NOTARISED_DMG is not a sha256"
if [ -n "$DESKTOP" ] && [ -z "$NOTARISED_DMG" ] && ! on_mac; then
  die "--desktop needs a Mac, whose stapler checks the DMG's notarisation, or --notarised-dmg with the sha256 of the DMG a Mac accepted"
fi

REPO_PUBLIC=${DROPPEN_RELEASE_REPO:-getdroppen/droppen}
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
# shellcheck source=../.github/scripts/tar-guard.sh
. "$ROOT/.github/scripts/tar-guard.sh"
PUBKEY_CONF=$ROOT/desktop/src-tauri/tauri.conf.json
[ -z "$VERIFY_PUBKEY" ] || [ -f "$VERIFY_PUBKEY" ] || die "--verify-pubkey $VERIFY_PUBKEY: no such file"
for tool in gh node shasum curl; do
  command -v "$tool" >/dev/null || die "missing $tool"
done

TMP_BASE=${TMPDIR:-/tmp}
WORK=$(mktemp -d "${TMP_BASE%/}/droppen-publish.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

# The manifest tool of this checkout's desktop workspace, built once first so
# that a build failure is not taken for a refused manifest.
MANIFEST_TOOL_BUILT=0
update_manifest() {
  if [ -n "${DROPPEN_UPDATE_MANIFEST:-}" ]; then
    "$DROPPEN_UPDATE_MANIFEST" "$@"
    return
  fi
  local cargo_args=(--quiet --release --locked --manifest-path "$ROOT/desktop/Cargo.toml" -p droppen-desktop-core --bin droppen-update-manifest)
  if [ "$MANIFEST_TOOL_BUILT" = 0 ]; then
    command -v cargo >/dev/null || die "missing cargo, to build droppen-update-manifest (or set DROPPEN_UPDATE_MANIFEST)"
    cargo build "${cargo_args[@]}" || die "cannot build droppen-update-manifest (desktop/core)"
    MANIFEST_TOOL_BUILT=1
  fi
  cargo run "${cargo_args[@]}" -- "$@"
}

# A check by the manifest tool, unless --skip-manifest-check.
manifest_check() {
  if [ "$SKIP_MANIFEST_CHECK" = 1 ]; then
    echo "skip: droppen-update-manifest $1 ${2:-} (--skip-manifest-check: checked by the caller)"
    return 0
  fi
  update_manifest "$@"
}

# One field of a JSON file (a dotted path), or nothing.
json_field() { # file path
  node -e '
    let v = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
    for (const k of process.argv[2].split(".")) v = v == null ? undefined : v[k];
    if (v !== undefined && v !== null) process.stdout.write(typeof v === "string" ? v : JSON.stringify(v));
  ' "$1" "$2"
}

# Whether x.y.z $1 is older than x.y.z $2.
older() {
  local IFS=. i
  local -a a b
  read -r -a a <<<"$1"
  read -r -a b <<<"$2"
  for i in 0 1 2; do
    if ((10#${a[i]} < 10#${b[i]})); then return 0; fi
    if ((10#${a[i]} > 10#${b[i]})); then return 1; fi
  done
  return 1
}

# Whether DMG $1 carries its notarisation ticket: as macOS sees it, or off a
# Mac as the file says (scripts/dmg-ticket.mjs, whose reason goes to stderr).
dmg_ticket() {
  if on_mac; then
    xcrun stapler validate "$1" >/dev/null 2>&1
  else
    node "$ROOT/scripts/dmg-ticket.mjs" "$1"
  fi
}

# File $2, a DMG carried forward from release $1 and downloaded to
# $WORK/carried, is the one release.yml published there: the release's
# SHA256SUMS lists its bytes, and release.yml's run on that very tag attested
# that SHA256SUMS (it attests every file it publishes, and puts the bundle on
# the release). Off a Mac this stands in for stapler, so a release without the
# attestation, made by hand, can be carried from only on a Mac.
carried_dmg() {
  local dir=$WORK/carried-from bundle=droppen-$1.sigstore.json listed
  mkdir -p "$dir"
  gh release download "$1" --repo "$REPO_PUBLIC" --pattern SHA256SUMS --dir "$dir" || die "cannot download SHA256SUMS from $1"
  listed=$(awk -v name="./$2" '$2 == name { print $1 }' "$dir/SHA256SUMS")
  [ -n "$listed" ] || die "$1's SHA256SUMS does not list $2"
  [ "$listed" = "$(shasum -a 256 "$WORK/carried/$2" | awk '{ print $1 }')" ] || die "$1's $2 is not the file its SHA256SUMS lists"
  echo "ok: $1's $2 is the file its SHA256SUMS lists ($listed)"
  case ",$(assets_of "$1")," in
    *",$bundle,"*)
      gh release download "$1" --repo "$REPO_PUBLIC" --pattern "$bundle" --dir "$dir" || die "cannot download $bundle from $1"
      gh attestation verify "$dir/SHA256SUMS" --repo "$REPO_PUBLIC" --bundle "$dir/$bundle" \
        --signer-workflow "$REPO_PUBLIC/.github/workflows/release.yml" --source-ref "refs/tags/$1" --deny-self-hosted-runners \
        >"$WORK/attestation" 2>&1 \
        || die "$1's SHA256SUMS is not attested by release.yml's run on $1: $(grep -m 1 . "$WORK/attestation" || echo "gh failed")"
      echo "ok: $1's SHA256SUMS is attested by release.yml's run on $1"
      ;;
    *)
      on_mac || die "$1 has no $bundle, the attestation of its files: its DMG can be carried forward only on a Mac, whose stapler checks the notarisation"
      echo "note: $1 has no $bundle: its SHA256SUMS is not attested"
      ;;
  esac
}

size_of() { wc -c <"$1" | tr -d ' '; }

# The Linux app's files of x.y.z $1, in the order they are uploaded and
# summed: the AppImages, the .debs, the libraries each AppImage bundles, and
# the corresponding source of the LGPL and GPL ones, which goes wherever an
# AppImage goes. (The AppImages' .sig files are this release's only, as
# Droppen.app.tar.gz.sig is: never carried forward.)
LINUX_ARCHES="aarch64 x86_64"
linux_files() {
  printf '%s\n' "Droppen-$1-aarch64.AppImage" "Droppen-$1-x86_64.AppImage" "droppen_${1}_arm64.deb" "droppen_${1}_amd64.deb" \
    LIBRARIES-aarch64.txt LIBRARIES-x86_64.txt "Droppen-$1-linux-sources.tar"
}

# The Linux keys of a latest.json's platforms (linux-<arch>-appimage), one a line.
linux_keys() {
  node -e '
    const manifest = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
    for (const key of Object.keys(manifest.platforms || {})) if (key.startsWith("linux-")) console.log(key);
  ' "$1"
}

# Whether $1 is a plain tar archive that lists something. Read the way
# tar-guard.sh has every archive another job made read: a plain tar only, and
# tar with the system's PATH, so no decompressor found on PATH ever parses its
# bytes here (the publish job holds a write token).
tar_lists() {
  local listing
  tar_guard_plain "$1" || return 1
  listing=$(tar_guard_tar -tf "$1" 2>/dev/null) && [ -n "$listing" ]
}

# Every release, drafts included (gh is logged in with write access), as
# "tag<TAB>draft<TAB>prerelease<TAB>asset,asset,..." lines, newest first.
releases() {
  gh api --paginate --slurp "repos/$REPO_PUBLIC/releases" >"$WORK/releases.json" \
    || die "cannot list the releases of $REPO_PUBLIC (gh auth status?)"
  node -e '
    const pages = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
    for (const r of pages.flat()) {
      console.log([r.tag_name, r.draft, r.prerelease, r.assets.map((a) => a.name).join(",")].join("\t"));
    }
  ' "$WORK/releases.json"
}

# The release called $1 as a "draft<TAB>prerelease<TAB>assets" line, or nothing.
release_of() { awk -F'\t' -v tag="$1" '$1 == tag { print $2 "\t" $3 "\t" $4; exit }' "$WORK/releases.tsv"; }

# The release called $1's asset names, comma-separated, or nothing.
assets_of() { awk -F'\t' -v tag="$1" '$1 == tag { print $4; exit }' "$WORK/releases.tsv"; }

# Run a write, or with --dry-run say what it would be.
write() {
  if [ "$DRY_RUN" = 1 ]; then
    printf 'would run:'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

say "$VERSION on $REPO_PUBLIC$([ "$DRY_RUN" = 1 ] && echo ' (dry run: nothing is written)')"

if [ -n "$VERIFY_PUBKEY" ]; then
  # A rotation's old key, which installed apps trust: never the app's own.
  RELEASE_KEY_ID=$(update_manifest key-id --pubkey "$PUBKEY_CONF") || die "cannot read the updater key in $PUBKEY_CONF"
  ROTATION_KEY_ID=$(update_manifest key-id --pubkey "$VERIFY_PUBKEY") || die "$VERIFY_PUBKEY holds no minisign public key"
  [ "$ROTATION_KEY_ID" != "$RELEASE_KEY_ID" ] \
    || die "--verify-pubkey is tauri.conf.json's own key ($RELEASE_KEY_ID): without a rotation, leave it out"
  echo "KEY ROTATION: latest.json is checked with $ROTATION_KEY_ID ($VERIFY_PUBKEY), the key installed apps trust, not tauri.conf.json's $RELEASE_KEY_ID (desktop/SIGNING.md, \"Rotating the key\")"
  PUBKEY_CONF=$VERIFY_PUBKEY
fi

say "the server's files: $SERVER"
[ -d "$SERVER" ] || die "$SERVER is not a directory"
for file in NOTES.md SHA256SUMS LICENSE THIRD_PARTY_NOTICES web-manifest.json; do
  [ -s "$SERVER/$file" ] || die "$SERVER has no $file: is it release-public.sh's --out for $VERSION?"
done
# Notes that announce this version's app (docs/releases/<version>.md's
# paragraph on Droppen-<x.y.z>.dmg, that it updates itself) need the app on
# the release: without --desktop the latest release's DMG is carried forward
# instead, and the notes would promise a file and an update nobody gets.
if [ -z "$DESKTOP" ] && grep -qF "Droppen-$PLAIN.dmg" "$SERVER/NOTES.md"; then
  die "NOTES.md announces Droppen-$PLAIN.dmg, but there is no --desktop: publish with the desktop app, or take the app's paragraphs out of docs/releases/$VERSION.md and stage again"
fi
# The same for the Linux app: notes that name this version's AppImage, .deb
# or sources need them on the release.
if [ -z "$DESKTOP_LINUX" ]; then
  for name in $(linux_files "$PLAIN" | grep -F "$PLAIN"); do
    if grep -qF "$name" "$SERVER/NOTES.md"; then
      die "NOTES.md announces $name, but there is no --desktop-linux: publish with the Linux app, or take its paragraphs out of docs/releases/$VERSION.md and stage again"
    fi
  done
fi
SERVER_ASSETS=()
for tarball in "$SERVER"/droppen-"$VERSION"-*.tar.gz; do
  [ -f "$tarball" ] && SERVER_ASSETS+=("$tarball")
done
[ "${#SERVER_ASSETS[@]}" -gt 0 ] || die "$SERVER has no droppen-$VERSION-*.tar.gz: it was staged for another version"
# Published as they are when there: the installer and the INSTALL texts
# (release-public.sh stages them), and release.yml's attestation bundles.
EXTRAS=()
for name in install.sh INSTALL-macos.txt INSTALL-linux.txt web-manifest.sigstore.json "droppen-$VERSION.sigstore.json"; do
  [ ! -e "$SERVER/$name" ] || EXTRAS+=("$SERVER/$name")
done
STRAY=$(cd "$SERVER" && ls | grep -v -x -e NOTES.md -e SHA256SUMS -e LICENSE -e THIRD_PARTY_NOTICES -e web-manifest.json \
  -e install.sh -e INSTALL-macos.txt -e INSTALL-linux.txt -e web-manifest.sigstore.json -e "droppen-$VERSION\.sigstore\.json" \
  -e 'SHA256SUMS-server\.sig' -e "droppen-$VERSION-.*\.tar\.gz" || true)
[ -z "$STRAY" ] || die "$SERVER holds files release-public.sh does not make: $(echo "$STRAY" | tr '\n' ' ')"
# SHA256SUMS lists exactly the tarballs, and they match.
LISTED=$(awk '{ n = $2; sub(/^\*/, "", n); sub(/^\.\//, "", n); print n }' "$SERVER/SHA256SUMS" | LC_ALL=C sort)
[ "$LISTED" = "$(for f in "${SERVER_ASSETS[@]}"; do basename "$f"; done | LC_ALL=C sort)" ] \
  || die "$SERVER/SHA256SUMS does not list exactly the tarballs beside it"
(cd "$SERVER" && shasum -a 256 -c SHA256SUMS >/dev/null) || die "$SERVER: a tarball does not match SHA256SUMS"
echo "ok: ${#SERVER_ASSETS[@]} tarballs match SHA256SUMS; NOTES.md, LICENSE, THIRD_PARTY_NOTICES, web-manifest.json"

# The installer's checksums: when the release's install.sh pins a release key
# (SUMS_KEY), it downloads SHA256SUMS-server — the server's SHA256SUMS above —
# and SHA256SUMS-server.sig, the signature release.yml's `release` job made
# over it, and installs nothing unless that checks out with the key. Both go
# up with the release, and the signature must check out here first.
SUMS_SIG=$SERVER/SHA256SUMS-server.sig
PINNED=""
if [ -f "$SERVER/install.sh" ]; then
  PINNED=$("$ROOT/scripts/install-key.sh" "$SERVER/install.sh") || die "cannot read the release key $SERVER/install.sh pins"
fi
if [ -n "$PINNED" ]; then
  [ -s "$SUMS_SIG" ] \
    || die "$SERVER/install.sh checks a signature over SHA256SUMS-server, and $SERVER has no SHA256SUMS-server.sig (release.yml's release job makes it; docs/releasing.md, \"The release key\")"
  command -v openssl >/dev/null || die "missing openssl, to check SHA256SUMS-server.sig"
  printf '%s\n' "$PINNED" >"$WORK/install-key.pem"
  cp "$SERVER/SHA256SUMS" "$WORK/SHA256SUMS-server"
  openssl dgst -sha256 -verify "$WORK/install-key.pem" -signature "$SUMS_SIG" "$WORK/SHA256SUMS-server" >/dev/null 2>&1 \
    || die "$SUMS_SIG is not a signature over $SERVER/SHA256SUMS by the release key install.sh pins"
  EXTRAS+=("$WORK/SHA256SUMS-server" "$SUMS_SIG")
  echo "ok: SHA256SUMS-server.sig checks out with the release key install.sh pins"
elif [ -e "$SUMS_SIG" ]; then
  die "$SERVER has SHA256SUMS-server.sig, but no install.sh beside it that pins a release key to check it with"
fi

DESKTOP_ASSETS=()
if [ -n "$DESKTOP" ]; then
  say "the desktop app: $DESKTOP"
  DMG=$DESKTOP/Droppen-$PLAIN.dmg
  UPDATER=$DESKTOP/updater
  for file in "$DMG" "$UPDATER/Droppen.app.tar.gz" "$UPDATER/Droppen.app.tar.gz.sig" "$UPDATER/latest.json"; do
    [ -s "$file" ] || die "no $file (desktop/SIGNING.md: sign, notarise, then desktop/updater-artifacts.sh --out $UPDATER)"
  done
  [ -z "$(ls "$DESKTOP"/E2E-TEST-BUILD.txt 2>/dev/null)" ] || die "$DESKTOP is an end-to-end test build: never published"
  # What desktop/notarise.sh left: a signed, notarised DMG with its ticket.
  if [ -n "$NOTARISED_DMG" ]; then
    [ "$(shasum -a 256 "$DMG" | awk '{ print $1 }')" = "$NOTARISED_DMG" ] \
      || die "$DMG is not the DMG whose notarisation was checked on a Mac (--notarised-dmg $NOTARISED_DMG)"
    echo "ok: $(basename "$DMG") is the file a Mac's stapler and Gatekeeper accepted ($NOTARISED_DMG)"
  fi
  dmg_ticket "$DMG" \
    || die "$DMG has no stapled notarisation ticket: run desktop/notarise.sh first (desktop/SIGNING.md)"
  [ "$(json_field "$UPDATER/latest.json" version)" = "$PLAIN" ] \
    || die "$UPDATER/latest.json announces $(json_field "$UPDATER/latest.json" version), not $PLAIN"
  SIGNED=$(json_field "$UPDATER/latest.json" platforms.darwin-aarch64.signature)
  [ "$SIGNED" = "$(tr -d '\r\n' <"$UPDATER/Droppen.app.tar.gz.sig")" ] \
    || die "$UPDATER/latest.json names another signature than Droppen.app.tar.gz.sig"
  # It offers the AppImages exactly when this release has them: otherwise
  # AppImage installs would be sent to files it does not have.
  if [ -z "$DESKTOP_LINUX" ] && [ -n "$(linux_keys "$UPDATER/latest.json")" ]; then
    die "$UPDATER/latest.json offers the Linux app's AppImages ($(echo $(linux_keys "$UPDATER/latest.json"))), but there is no --desktop-linux: publish with the Linux app, or write latest.json without --linux"
  fi
  DESKTOP_ASSETS=("$DMG" "$UPDATER/Droppen.app.tar.gz" "$UPDATER/Droppen.app.tar.gz.sig")
  MANIFEST=$UPDATER/latest.json
fi

LINUX_ASSETS=()
LINUX_CHECK=()
if [ -n "$DESKTOP_LINUX" ]; then
  say "the Linux app: $DESKTOP_LINUX"
  [ -d "$DESKTOP_LINUX" ] || die "$DESKTOP_LINUX is not a directory"
  [ ! -e "$DESKTOP_LINUX/E2E-TEST-BUILD.txt" ] || die "$DESKTOP_LINUX is an end-to-end test build: never published"
  for name in $(linux_files "$PLAIN"); do
    [ -s "$DESKTOP_LINUX/$name" ] || die "no $DESKTOP_LINUX/$name: the Linux app is published with all its files, for $PLAIN"
  done
  # What an AppImage bundles from LGPL and GPL libraries is published with
  # their corresponding source, every time the AppImage is.
  SOURCES=$DESKTOP_LINUX/Droppen-$PLAIN-linux-sources.tar
  tar_lists "$SOURCES" || die "$SOURCES is not a tar archive of the AppImages' library sources"
  for name in $(linux_files "$PLAIN"); do
    LINUX_ASSETS+=("$DESKTOP_LINUX/$name")
    case "$name" in
      *.AppImage)
        arch=${name%.AppImage}
        arch=${arch##*-}
        # The updater signature release.yml's release job makes beside it.
        [ -s "$DESKTOP_LINUX/$name.sig" ] \
          || die "no $DESKTOP_LINUX/$name.sig (droppen-update-signer sign $name --version $PLAIN, with the updater key)"
        [ "$(json_field "$MANIFEST" "platforms.linux-$arch-appimage.signature")" = "$(tr -d '\r\n' <"$DESKTOP_LINUX/$name.sig")" ] \
          || die "$MANIFEST does not offer $name with $name.sig (droppen-update-manifest write --linux $arch=<AppImage>,<.sig>)"
        LINUX_ASSETS+=("$DESKTOP_LINUX/$name.sig")
        LINUX_CHECK+=(--linux "$arch=$DESKTOP_LINUX/$name,$DESKTOP_LINUX/$name.sig")
        ;;
    esac
  done
  echo "ok: $(for file in "${LINUX_ASSETS[@]}"; do basename "$file"; done | tr '\n' ' ')"
fi

if [ -n "$DESKTOP" ]; then
  # One check of the one latest.json, the AppImages' signatures with the
  # archive's when it offers them.
  say "latest.json: $MANIFEST"
  manifest_check check "$MANIFEST" --pubkey "$PUBKEY_CONF" --archive "$UPDATER/Droppen.app.tar.gz" ${LINUX_CHECK[@]+"${LINUX_CHECK[@]}"} \
    || die "$MANIFEST was refused"
fi

# SHA256SUMS of the release: the server's tarballs, then the desktop app's
# files (or the carried DMG), the Linux app's (or the carried ones) and
# latest.json, as $WORK/SHA256SUMS; written to --sums-out, and held to
# --sums-expected.
make_sums() { # the files after the server's tarballs
  local file
  cp "$SERVER/SHA256SUMS" "$WORK/SHA256SUMS"
  for file in "$@"; do
    printf '%s  ./%s\n' "$(shasum -a 256 "$file" | awk '{ print $1 }')" "$(basename "$file")" >>"$WORK/SHA256SUMS"
  done
  cat "$WORK/SHA256SUMS"
  if [ -n "$SUMS_OUT" ]; then
    cp "$WORK/SHA256SUMS" "$SUMS_OUT"
    echo "(written to $SUMS_OUT)"
  fi
  if [ -n "$SUMS_EXPECTED" ]; then
    cmp -s "$WORK/SHA256SUMS" "$SUMS_EXPECTED" \
      || die "the release's SHA256SUMS is not $SUMS_EXPECTED byte for byte (the files changed since it was made): nothing was written"
    echo "ok: the same as $SUMS_EXPECTED"
  fi
}

if [ "$LOCAL_ONLY" = 1 ]; then
  say "SHA256SUMS (--local-only: without carried files)"
  make_sums ${DESKTOP_ASSETS[@]+"${DESKTOP_ASSETS[@]}"} ${LINUX_ASSETS[@]+"${LINUX_ASSETS[@]}"} ${MANIFEST:+"$MANIFEST"}
  printf '\nA dry run of the files only (--local-only): %s was not asked anything, and nothing was written.\n' "$REPO_PUBLIC"
  exit 0
fi

say "the releases of $REPO_PUBLIC"
releases >"$WORK/releases.tsv"
echo "ok: $(wc -l <"$WORK/releases.tsv" | tr -d ' ') releases"
[ -z "$(release_of "$VERSION")" ] \
  || die "$REPO_PUBLIC already has a release $VERSION ($(release_of "$VERSION" | awk -F'\t' '{ print ($1 == "true" ? "a draft" : "published") }')): look at it, and delete it if it is a failed attempt"
# What installed apps read today: GitHub's latest release (none before the first).
# Only GitHub's "not found" means there is none yet; any other failure stops
# here, or the checks against the latest release would pass for want of one.
if ! LATEST=$(gh api "repos/$REPO_PUBLIC/releases/latest" --jq .tag_name 2>"$WORK/latest.err"); then
  grep -q 'HTTP 404' "$WORK/latest.err" \
    || die "cannot ask $REPO_PUBLIC for its latest release: $(grep -m 1 . "$WORK/latest.err" || echo "gh failed")"
  LATEST=""
fi
# The newest published, non-prerelease release that has a latest.json.
CARRYING=$(awk -F'\t' '$2 == "false" && $3 == "false" && ("," $4 ",") ~ /,latest\.json,/ { print $1; exit }' "$WORK/releases.tsv")
if [ "$PRERELEASE" = 0 ] && [ -n "$LATEST" ]; then
  [[ "$LATEST" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the latest release is $LATEST, not vX.Y.Z: look at it first"
  older "${LATEST#v}" "$PLAIN" || die "$VERSION is not newer than the latest release, $LATEST: publishing it would move \"latest\" backwards"
fi
echo "the latest release: ${LATEST:-none}"
# Once a latest.json has offered the AppImages, every one after it must: a
# release of the desktop app without the Linux app would leave every AppImage
# install with no update to find, from then on. The newest published
# latest.json says (each one since the first that offered them has, by this
# rule and by being carried forward unchanged).
if [ -n "$DESKTOP" ] && [ -z "$DESKTOP_LINUX" ] && [ -n "$CARRYING" ]; then
  mkdir -p "$WORK/newest"
  gh release download "$CARRYING" --repo "$REPO_PUBLIC" --pattern latest.json --dir "$WORK/newest" \
    || die "cannot download latest.json from $CARRYING"
  [ -z "$(linux_keys "$WORK/newest/latest.json")" ] \
    || die "$CARRYING's latest.json offers the Linux app's AppImages: a release with the desktop app needs --desktop-linux too from now on, or AppImage installs would find no update again"
fi

CARRY_APPS_FROM=""
if [ "$PRERELEASE" = 1 ]; then
  MANIFEST=""
  echo "a prerelease: no latest.json (installed apps never read one)"
elif [ -n "$DESKTOP" ]; then
  echo "latest.json: the desktop app's, checked above"
elif [ "$NO_MANIFEST" = 1 ]; then
  [ -z "$CARRYING" ] \
    || die "--no-manifest, but $CARRYING has a latest.json: a release without one leaves every installed app's checks failing (and a failed check still installs a download). Carry it forward instead (a bad update is fixed forward: desktop/SIGNING.md, \"Rollback\")"
  MANIFEST=""
  CARRY_APPS_FROM=$LATEST
  echo "no latest.json: no published release has had one yet"
else
  say "latest.json, carried forward"
  if [ -n "$MANIFEST_FROM" ]; then
    case ",$(assets_of "$LATEST")," in
      *,latest.json,*) die "the latest release, $LATEST, has a latest.json: that is the one carried forward (another release's could withdraw the update it offers)" ;;
    esac
    FROM=$MANIFEST_FROM
  else
    FROM=$LATEST
    [ -n "$FROM" ] || die "$REPO_PUBLIC has no latest release to carry latest.json from (pass --no-manifest if no release has had one yet)"
  fi
  FROM_LINE=$(release_of "$FROM")
  [ -n "$FROM_LINE" ] || die "$REPO_PUBLIC has no release $FROM"
  IFS=$'\t' read -r draft prerelease assets <<<"$FROM_LINE"
  [ "$draft" = false ] || die "$FROM is a draft: installed apps cannot see it, so its latest.json is no source"
  [ "$prerelease" = false ] || die "$FROM is a prerelease: installed apps never read it, so its latest.json is no source"
  case ",$assets," in
    *,latest.json,*) ;;
    *)
      die "$FROM carries no latest.json, so installed apps find no update today. $(if [ -n "$CARRYING" ]; then
        echo "The newest release that has one is $CARRYING: carry it with --manifest-from $CARRYING."
      else
        echo "No published release has had one yet: pass --no-manifest."
      fi)"
      ;;
  esac
  mkdir -p "$WORK/carried"
  gh release download "$FROM" --repo "$REPO_PUBLIC" --pattern latest.json --dir "$WORK/carried" \
    || die "cannot download latest.json from $FROM"
  MANIFEST=$WORK/carried/latest.json
  ANNOUNCED=$(json_field "$MANIFEST" version)
  [[ "$ANNOUNCED" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "$FROM's latest.json announces '$ANNOUNCED', not a release version"
  older "$ANNOUNCED" "$PLAIN" || die "$FROM's latest.json announces $ANNOUNCED, not older than $PLAIN: this release would need the desktop app (--desktop)"
  # The archive it names stays on the release of the version it announces.
  ARCHIVE_LINE=$(release_of "v$ANNOUNCED")
  [ -n "$ARCHIVE_LINE" ] || die "latest.json names the archive of v$ANNOUNCED, which $REPO_PUBLIC does not have"
  IFS=$'\t' read -r draft prerelease assets <<<"$ARCHIVE_LINE"
  [ "$draft" = false ] && [ "$prerelease" = false ] || die "latest.json names the archive of v$ANNOUNCED, which is a draft or a prerelease"
  gh release download "v$ANNOUNCED" --repo "$REPO_PUBLIC" --pattern Droppen.app.tar.gz --dir "$WORK/carried" \
    || die "cannot download Droppen.app.tar.gz from v$ANNOUNCED"
  manifest_check check "$MANIFEST" --pubkey "$PUBKEY_CONF" --archive "$WORK/carried/Droppen.app.tar.gz" \
    || die "$FROM's latest.json was refused: it does not verify against v$ANNOUNCED's archive with $(basename "$PUBKEY_CONF")'s key (after a key rotation, see desktop/SIGNING.md, \"Rotating the key\")"
  echo "ok: $FROM's latest.json (Droppen $ANNOUNCED) goes on $VERSION unchanged"
  CARRY_APPS_FROM=$FROM
fi

if [ -n "$CARRY_APPS_FROM" ]; then
  # The download page's button goes to the latest release for its DMG: a
  # release without the desktop app carries the one installed apps update to.
  say "the app's DMG, carried forward"
  DMGS=$(assets_of "$CARRY_APPS_FROM" | tr ',' '\n' | grep -E '^Droppen-[0-9]+\.[0-9]+\.[0-9]+\.dmg$' || true)
  case "$(printf '%s' "$DMGS" | grep -c .)" in
    0) echo "WARNING: $CARRY_APPS_FROM has no Droppen-<version>.dmg, so $VERSION will have none for the download page" ;;
    1)
      if [ -n "$MANIFEST" ] && [ "$DMGS" != "Droppen-$ANNOUNCED.dmg" ]; then
        die "$CARRY_APPS_FROM has $DMGS, but its latest.json announces $ANNOUNCED: the DMG and the update would differ"
      fi
      mkdir -p "$WORK/carried"
      gh release download "$CARRY_APPS_FROM" --repo "$REPO_PUBLIC" --pattern "$DMGS" --dir "$WORK/carried" \
        || die "cannot download $DMGS from $CARRY_APPS_FROM"
      if [ -n "$MANIFEST" ]; then
        carried_dmg "$CARRY_APPS_FROM" "$DMGS"
        dmg_ticket "$WORK/carried/$DMGS" || die "$CARRY_APPS_FROM's $DMGS has no stapled notarisation ticket"
      fi
      DESKTOP_ASSETS=("$WORK/carried/$DMGS")
      echo "ok: $CARRY_APPS_FROM's $DMGS goes on $VERSION unchanged"
      ;;
    *) die "$CARRY_APPS_FROM has several DMGs ($(echo $DMGS)): which one to carry is for a person to say" ;;
  esac

  # The Linux app's files go with the latest.json that offers its AppImages,
  # for the download page as the DMG does: all of them, of the version it
  # announces, and an AppImage only ever with its sources tar.
  LINUX_ON=$(assets_of "$CARRY_APPS_FROM" | tr ',' '\n' \
    | grep -E '^(Droppen-.*\.AppImage|droppen_.*\.deb|LIBRARIES-.*\.txt|Droppen-.*-linux-sources\.tar)$' || true)
  OFFERED=""
  [ -z "$MANIFEST" ] || OFFERED=$(linux_keys "$MANIFEST")
  if [ -n "$LINUX_ON" ] || [ -n "$OFFERED" ]; then
    say "the Linux app's files, carried forward"
    for name in $(printf '%s\n' "$LINUX_ON" | grep -E '\.AppImage$' || true); do
      appimage_version=${name#Droppen-}
      appimage_version=${appimage_version%-*}
      printf '%s\n' "$LINUX_ON" | grep -qxF "Droppen-$appimage_version-linux-sources.tar" \
        || die "$CARRY_APPS_FROM has $name but not Droppen-$appimage_version-linux-sources.tar, the corresponding source of the libraries it bundles: an AppImage is never published or carried forward without it"
    done
    [ -n "$MANIFEST" ] \
      || die "$CARRY_APPS_FROM has the Linux app's files, but no latest.json goes on $VERSION: they are carried only with the latest.json that offers the AppImages"
    [ -n "$OFFERED" ] \
      || die "$CARRY_APPS_FROM has the Linux app's files ($(echo $LINUX_ON)), but its latest.json does not offer the AppImages: the download page and the update would differ"
    [ -n "$LINUX_ON" ] \
      || die "$FROM's latest.json offers the AppImages of $ANNOUNCED, but $CARRY_APPS_FROM has none of the Linux app's files: $VERSION would have none for the download page"
    WANT=$(linux_files "$ANNOUNCED" | LC_ALL=C sort)
    [ "$(printf '%s\n' "$LINUX_ON" | LC_ALL=C sort)" = "$WANT" ] \
      || die "$CARRY_APPS_FROM has $(echo $LINUX_ON), not the Linux app's files of $ANNOUNCED, the version its latest.json announces: $(echo $WANT)"
    mkdir -p "$WORK/carried" "$WORK/offered"
    for name in $(linux_files "$ANNOUNCED"); do
      gh release download "$CARRY_APPS_FROM" --repo "$REPO_PUBLIC" --pattern "$name" --dir "$WORK/carried" \
        || die "cannot download $name from $CARRY_APPS_FROM"
      LINUX_ASSETS+=("$WORK/carried/$name")
    done
    tar_lists "$WORK/carried/Droppen-$ANNOUNCED-linux-sources.tar" \
      || die "$CARRY_APPS_FROM's Droppen-$ANNOUNCED-linux-sources.tar is not a tar archive of the AppImages' library sources"
    # The AppImages the download page offers are the ones the update
    # installs: each verified against the signature latest.json offers it with.
    CARRY_CHECK=()
    for arch in $LINUX_ARCHES; do
      name=Droppen-$ANNOUNCED-$arch.AppImage
      json_field "$MANIFEST" "platforms.linux-$arch-appimage.signature" >"$WORK/offered/$name.sig"
      CARRY_CHECK+=(--linux "$arch=$WORK/carried/$name,$WORK/offered/$name.sig")
    done
    manifest_check check "$MANIFEST" --pubkey "$PUBKEY_CONF" --archive "$WORK/carried/Droppen.app.tar.gz" "${CARRY_CHECK[@]}" \
      || die "$CARRY_APPS_FROM's AppImages were refused: they are not the ones $FROM's latest.json offers"
    echo "ok: $CARRY_APPS_FROM's $(echo $(linux_files "$ANNOUNCED")) go on $VERSION unchanged"
  fi
fi

say "SHA256SUMS"
# The server's tarballs, then the desktop apps' files and latest.json.
make_sums ${DESKTOP_ASSETS[@]+"${DESKTOP_ASSETS[@]}"} ${LINUX_ASSETS[@]+"${LINUX_ASSETS[@]}"} ${MANIFEST:+"$MANIFEST"}

FIRST=("${SERVER_ASSETS[@]}" "$WORK/SHA256SUMS" "$SERVER/LICENSE" "$SERVER/THIRD_PARTY_NOTICES" "$SERVER/web-manifest.json" ${EXTRAS[@]+"${EXTRAS[@]}"})
EXPECTED=("${FIRST[@]}" ${DESKTOP_ASSETS[@]+"${DESKTOP_ASSETS[@]}"} ${LINUX_ASSETS[@]+"${LINUX_ASSETS[@]}"} ${MANIFEST:+"$MANIFEST"})
PRE_FLAG=()
[ "$PRERELEASE" = 0 ] || PRE_FLAG=(--prerelease)
[ "$VERIFY_TAG" = 0 ] || PRE_FLAG+=(--verify-tag)

if [ "$SUMS_ONLY" = 1 ]; then
  printf '\nSHA256SUMS only (--sums-only): written to %s; nothing was written to %s.\n' "$SUMS_OUT" "$REPO_PUBLIC"
  exit 0
fi

say "1/4 a draft with the server's files"
write gh release create "$VERSION" --repo "$REPO_PUBLIC" --draft ${PRE_FLAG[@]+"${PRE_FLAG[@]}"} \
  --title "Droppen $VERSION" --notes-file "$SERVER/NOTES.md" "${FIRST[@]}"

say "2/4 the desktop apps' files, then latest.json"
if [ "${#DESKTOP_ASSETS[@]}" -gt 0 ]; then
  write gh release upload "$VERSION" --repo "$REPO_PUBLIC" "${DESKTOP_ASSETS[@]}"
else
  echo "(no desktop app)"
fi
# The sources tar in the same upload as the AppImages: the draft is checked
# to hold both before anyone can see it.
if [ "${#LINUX_ASSETS[@]}" -gt 0 ]; then
  write gh release upload "$VERSION" --repo "$REPO_PUBLIC" "${LINUX_ASSETS[@]}"
fi
if [ -n "$MANIFEST" ]; then
  # Last, alone.
  write gh release upload "$VERSION" --repo "$REPO_PUBLIC" "$MANIFEST"
else
  echo "(no latest.json)"
fi

say "3/4 the draft holds exactly these files"
if [ "$DRY_RUN" = 1 ]; then
  echo "(dry run: would check ${#EXPECTED[@]} files)"
else
  releases >"$WORK/releases.tsv"
  # Byte order on both sides (LC_ALL=C sort; node's sort of ASCII names):
  # a locale's collation (en_US on the macOS runners mixes the cases) would
  # order the same files differently and leave a right draft unpublished.
  for file in "${EXPECTED[@]}"; do printf '%s\t%s\n' "$(basename "$file")" "$(size_of "$file")"; done | LC_ALL=C sort >"$WORK/expected"
  node -e '
    const [file, tag] = process.argv.slice(1);
    const drafts = JSON.parse(require("fs").readFileSync(file, "utf8")).flat().filter((r) => r.tag_name === tag && r.draft);
    if (drafts.length !== 1) { console.error(`${drafts.length} drafts called ${tag}`); process.exit(1); }
    const lines = drafts[0].assets.map((a) => `${a.name}\t${a.state === "uploaded" ? a.size : a.state}`);
    console.log(lines.sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b))).join("\n"));
  ' "$WORK/releases.json" "$VERSION" >"$WORK/uploaded" || die "cannot find the draft $VERSION"
  if ! diff "$WORK/expected" "$WORK/uploaded" >&2; then
    die "the draft $VERSION does not hold exactly the files above (name, size): it stays a draft; fix it or delete it"
  fi
  echo "ok: $(wc -l <"$WORK/expected" | tr -d ' ') files, sizes match"
fi

say "4/4 publish"
if [ "$PRERELEASE" = 1 ]; then
  write gh release edit "$VERSION" --repo "$REPO_PUBLIC" --draft=false --latest=false
else
  write gh release edit "$VERSION" --repo "$REPO_PUBLIC" --draft=false --latest
fi

if [ "$DRY_RUN" = 1 ]; then
  printf '\nA dry run: nothing was written. Run it again without --dry-run to publish.\n'
  exit 0
fi

if [ "$PRERELEASE" = 0 ]; then
  say "what installed apps now read"
  # Retried a little: GitHub's answers may lag the edit by a moment.
  served() {
    [ -n "$MANIFEST" ] || return 0
    curl -fsSL -o "$WORK/served.json" "https://github.com/$REPO_PUBLIC/releases/latest/download/latest.json" \
      && cmp -s "$WORK/served.json" "$MANIFEST"
  }
  ok=0
  for _ in 1 2 3 4 5 6; do
    LATEST=$(gh api "repos/$REPO_PUBLIC/releases/latest" --jq .tag_name 2>/dev/null || true)
    if [ "$LATEST" = "$VERSION" ] && served; then
      ok=1
      break
    fi
    sleep "${DROPPEN_PUBLISH_RETRY_SECONDS:-5}"
  done
  [ "$ok" = 1 ] || die "$VERSION is published, but the latest release is ${LATEST:-unknown}, or it does not serve the latest.json uploaded: look now"
  if [ -n "$MANIFEST" ]; then
    echo "ok: $VERSION is the latest release and serves this latest.json (Droppen $(json_field "$MANIFEST" version))"
  else
    echo "ok: $VERSION is the latest release (no latest.json)"
  fi
fi
say "published $VERSION: https://github.com/$REPO_PUBLIC/releases/tag/$VERSION"
