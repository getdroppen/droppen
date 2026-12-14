#!/usr/bin/env bash
# End-to-end check of the Linux app's microphone, headless, with WebKitGTK's
# mock capture devices in place of a sound card:
#
#   desktop/e2e-microphone-linux.sh <app> [<log dir>]
#
# <app>      an end-to-end build of the app (feature e2e): its program, with
#            its server beside it as droppen-server (as `cargo build -p
#            droppen-desktop --features e2e` leaves target/<profile>/
#            droppen-desktop, and any Linux server build copied beside it), or
#            an end-to-end AppImage, run without FUSE
#            (APPIMAGE_EXTRACT_AND_RUN), with the GStreamer plugins it carries
# <log dir>  receives the app's logs and what it printed (default
#            /tmp/desktop-microphone-linux)
#
# DROPPEN_E2E_GST_PLUGINS=<dir>, with a program that is not an AppImage: have
# GStreamer load the plugins in <dir> and no others (a fresh registry), to
# show that the AppImage's set (desktop/linux/build-in-container.sh's
# GST_PLUGINS) is enough.
#
# It runs on Linux as a user, with an X display and a D-Bus session of its own
# (Xvfb, dbus-daemon), a throwaway HOME, DROPPEN_DESKTOP_KEYCHAIN=0 and
# DROPPEN_DESKTOP_MOCK_MEDIA=1, and drives the app through its test control
# (src-tauri/src/testctl.rs). Needs Xvfb, dbus-daemon, setsid, pkill, python3
# and xdotool (for the one call that needs a real click).
#
# What it proves, on the app's own page (http://127.0.0.1:<port>):
#
#   1. voice input's check passes there (web/src/features/voice-input/
#      microphone.ts, browserVoiceSupport): a secure page, with getUserMedia
#      and AudioWorkletNode;
#   2. getUserMedia({ audio }) is granted with voice input's constraints, and
#      an AudioWorklet records it: taken to 16 kHz 16-bit PCM, the samples are
#      neither too few nor silent;
#   3. getUserMedia({ audio, video }) and ({ video }) are refused with
#      NotAllowedError, and so is getDisplayMedia, called from a real click
#      (WebKit wants one), each by the app's permission handler (its log says
#      which kind it denied);
#   4. in a frame of the same server under /embed/ (where embedded apps are)
#      and in a srcdoc frame, getUserMedia, getDisplayMedia and
#      enumerateDevices are refused with NotAllowedError, and a frame cannot
#      put them back;
#   5. in a frame made as our UI makes an embedded app's (its <iframe allow>),
#      a bare frame made and called at once is refused with NotAllowedError,
#      and so it is with the frame guard gone around (the page's own
#      getUserMedia called on that frame's MediaDevices): by WebKit, for the
#      allow. Without the allow that one is granted (printed, not checked):
#      the allow is what holds there.
set -euo pipefail

APP=${1:?usage: e2e-microphone-linux.sh <app> [<log dir>]}
LOGS=${2:-/tmp/desktop-microphone-linux}
DESKTOP=$(cd "$(dirname "$0")" && pwd -P)
die() { printf 'e2e-microphone-linux: %s\n' "$*" >&2; exit 2; }
[ "$(uname -s)" = Linux ] || die "this runs on Linux"
[ "$(id -u)" != 0 ] || die "run it as a user, not root"
for tool in Xvfb dbus-daemon setsid pkill python3 xdotool; do
  command -v "$tool" >/dev/null || die "missing $tool"
done
[ -x "$APP" ] || die "no program $APP"
APP=$(cd "$(dirname "$APP")" && pwd -P)/$(basename "$APP")
EXTRA_ENV=()
case "$APP" in
  *.AppImage)
    [ -z "${DROPPEN_E2E_GST_PLUGINS:-}" ] || die "DROPPEN_E2E_GST_PLUGINS is for a program, not an AppImage (it carries its own)"
    EXTRA_ENV+=(APPIMAGE_EXTRACT_AND_RUN=1)
    ;;
  *)
    [ -x "$(dirname "$APP")/droppen-server" ] || die "no droppen-server beside $APP"
    ;;
esac

ROOT=$(cd "$(mktemp -d /tmp/droppen-mic-linux.XXXXXX)" && pwd -P)
HOME_DIR=$ROOT/home
CTL=$ROOT/ctl
SUPPORT=$HOME_DIR/.local/share/app.droppen.desktop.e2e
LOG=$HOME_DIR/.local/state/app.droppen.desktop.e2e/logs/desktop.log
mkdir -p "$HOME_DIR"
mkdir -m 700 "$CTL"
if [ -n "${DROPPEN_E2E_GST_PLUGINS:-}" ]; then
  [ -d "$DROPPEN_E2E_GST_PLUGINS" ] || die "DROPPEN_E2E_GST_PLUGINS: no directory $DROPPEN_E2E_GST_PLUGINS"
  EXTRA_ENV+=(GST_PLUGIN_SYSTEM_PATH_1_0="$(cd "$DROPPEN_E2E_GST_PLUGINS" && pwd -P)" GST_PLUGIN_PATH_1_0=
    GST_REGISTRY_1_0="$ROOT/gst-registry.bin" GST_REGISTRY_REUSE_PLUGIN_SCANNER=no)
fi
FAILED=0
SESSION=""
XVFB_PID=""
BUS_PID=""
# e2e-lib.sh's command ids, where util-linux's uuidgen is not installed.
command -v uuidgen >/dev/null || uuidgen() { cat /proc/sys/kernel/random/uuid; }
# shellcheck source=e2e-lib.sh
. "$DESKTOP/e2e-lib.sh"

cleanup() {
  local pid
  # Only this run's launch (its own setsid), display and bus.
  if [ -n "$SESSION" ]; then
    pkill -TERM -s "$SESSION" 2>/dev/null || true
    sleep 2
    pkill -KILL -s "$SESSION" 2>/dev/null || true
  fi
  for pid in "$BUS_PID" "$XVFB_PID"; do
    if alive "$pid"; then kill -TERM "$pid" 2>/dev/null || true; fi
  done
  mkdir -p "$LOGS"
  cp "$LOG" "$(dirname "$LOG")/server.log" "$ROOT/stdout.log" "$LOGS/" 2>/dev/null || true
  if [ "${KEEP:-0}" != 1 ]; then rm -rf "$ROOT"; else echo "kept $ROOT"; fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# A field of a JSON object by dotted path; booleans as true/false, missing as "".
jget() {
  python3 -c 'import json,sys
v=json.loads(sys.argv[1])
for k in sys.argv[2].split("."):
    v=v.get(k) if isinstance(v,dict) else None
print("" if v is None else ("true" if v is True else "false" if v is False else v if isinstance(v,str) else json.dumps(v)))' "$1" "$2"
}
field() { jget "$(state)" "$1"; }
wait_for() { # description, condition, seconds
  local deadline=$((SECONDS + ${3:-60}))
  while [ $SECONDS -lt $deadline ]; do
    if eval "$2"; then return 0; fi
    sleep 0.5
  done
  echo "timed out waiting for $1" >&2
  echo "  log: $(tail -3 "$LOG" 2>/dev/null | tr '\n' ' ')" >&2
  return 1
}
# The case's result so far, as JSON ("null" before it starts).
result() { jget "$(command 'eval JSON.stringify(window.__droppenMicCase || null)')" value; }
outcome() { local r; r=$(result); [ -n "$r" ] && jget "$r" "$1" 2>/dev/null || true; }

say "setup: a display, a session bus, and the app"
Xvfb -displayfd 3 -nolisten tcp -screen 0 1600x1000x24 3>"$ROOT/display" >"$ROOT/xvfb.log" 2>&1 &
XVFB_PID=$!
wait_for "the display" '[ -s "$ROOT/display" ]' 20 || die "Xvfb did not start"
DISPLAY_NAME=:$(cat "$ROOT/display")
dbus-daemon --session --fork --nopidfile --print-address=3 --print-pid=4 3>"$ROOT/bus" 4>"$ROOT/bus.pid"
BUS=$(head -1 "$ROOT/bus")
BUS_PID=$(head -1 "$ROOT/bus.pid")
setsid env -i HOME="$HOME_DIR" USER="$(id -un)" LOGNAME="$(id -un)" SHELL=/bin/sh LANG=C.UTF-8 \
  PATH=/usr/local/bin:/usr/bin:/bin DISPLAY="$DISPLAY_NAME" DBUS_SESSION_BUS_ADDRESS="$BUS" \
  DROPPEN_DESKTOP_KEYCHAIN=0 DROPPEN_DESKTOP_TEST_CONTROL="$CTL" DROPPEN_DESKTOP_MOCK_MEDIA=1 ${EXTRA_ENV[@]+"${EXTRA_ENV[@]}"} \
  "$APP" >>"$ROOT/stdout.log" 2>&1 &
SESSION=$!
wait_for "the app on its server's page" '[ "$(field windowScheme)" = http ] && [ -n "$(field port)" ] && [ "$(field windowPort)" = "$(field port)" ]' 120 \
  || { tail -n 30 "$ROOT/stdout.log" >&2; die "the app did not load its server's page"; }
PORT=$(field port)
wait_for "the page's scripts" '[ "$(jget "$(command probe)" ok)" = true ]' 60 || die "the page does not answer"
pass "the app shows its server's page, http://127.0.0.1:$PORT"
check "mock capture devices are on (the e2e switch)" '[ "$(count "mock capture devices are on")" -ge 1 ]'

say "the cases, in the page"
command "js $(cat <<'JS'
(function () {
  "use strict";
  var out = (window.__droppenMicCase = { done: false });
  // The refusal of frame-media-guard.js, told apart from one by WebKit.
  var GUARD_MESSAGE = "Media capture is not allowed in a frame";
  function name(error) {
    return (error && error.name) || String(error);
  }
  function attempt(call) {
    try {
      return Promise.resolve(call()).then(
        function (value) {
          if (value && typeof value.getTracks === "function") value.getTracks().forEach(function (track) { track.stop(); });
          return "granted";
        },
        name
      );
    } catch (error) {
      return Promise.resolve(name(error));
    }
  }
  function sleep(ms) {
    return new Promise(function (resolve) { setTimeout(resolve, ms); });
  }
  // What browserVoiceSupport checks.
  out.support = {
    secure: window.isSecureContext === true,
    getUserMedia: typeof (navigator.mediaDevices && navigator.mediaDevices.getUserMedia) === "function",
    audioWorklet: typeof AudioWorkletNode !== "undefined"
  };
  // Voice input's constraints, an AudioWorklet that posts each quantum, then
  // 16 kHz 16-bit PCM as the recorder makes it.
  async function record() {
    var stream = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true }
    });
    var context = new AudioContext();
    var code =
      'registerProcessor("droppen-e2e-capture", class extends AudioWorkletProcessor {' +
      "  process(inputs) { var c = inputs[0] && inputs[0][0]; if (c) this.port.postMessage(c.slice(0)); return true; }" +
      "});";
    await context.audioWorklet.addModule(URL.createObjectURL(new Blob([code], { type: "application/javascript" })));
    var chunks = [];
    var node = new AudioWorkletNode(context, "droppen-e2e-capture");
    node.port.onmessage = function (event) { chunks.push(event.data); };
    context.createMediaStreamSource(stream).connect(node);
    node.connect(context.destination);
    await context.resume();
    await sleep(2000);
    stream.getTracks().forEach(function (track) { track.stop(); });
    var rate = context.sampleRate;
    await context.close();
    var total = chunks.reduce(function (n, chunk) { return n + chunk.length; }, 0);
    var ratio = rate / 16000;
    var count = Math.floor(total / ratio);
    var pcm = new Int16Array(count);
    var nonZero = 0;
    var peak = 0;
    for (var i = 0, at = 0; i < count; i++) {
      var index = Math.floor(i * ratio);
      while (chunks.length && index - at >= chunks[0].length) at += chunks.shift().length;
      var sample = Math.max(-1, Math.min(1, chunks.length ? chunks[0][index - at] : 0));
      pcm[i] = sample < 0 ? sample * 0x8000 : sample * 0x7fff;
      if (pcm[i] !== 0) nonZero++;
      peak = Math.max(peak, Math.abs(pcm[i]));
    }
    return { granted: true, contextRate: rate, samples16k: count, nonZero: nonZero, peak: peak };
  }
  async function frame(kind) {
    var element = document.createElement("iframe");
    if (kind === "embed") element.src = "/embed/e2e-no-such-app/";
    else element.srcdoc = "<!doctype html><title>frame</title>";
    await new Promise(function (resolve) {
      element.onload = resolve;
      document.body.appendChild(element);
    });
    var w = element.contentWindow;
    var media = w.navigator.mediaDevices;
    var result = {
      sameOrigin: w.location.origin === location.origin || w.origin === location.origin,
      getUserMedia: await attempt(function () { return media.getUserMedia({ audio: true }); }),
      getDisplayMedia: await attempt(function () { return media.getDisplayMedia({ video: true }); }),
      enumerateDevices: await attempt(function () { return media.enumerateDevices(); })
    };
    try {
      w.Object.defineProperty(w.MediaDevices.prototype, "getUserMedia", { value: function () { return Promise.resolve("put back"); } });
      result.putBack = "allowed";
    } catch (error) {
      result.putBack = name(error);
    }
    result.afterPutBack = await attempt(function () { return media.getUserMedia({ audio: true }); });
    element.remove();
    return result;
  }
  // Who refused: the guard (its message) or WebKit (any other).
  function refusedBy(call) {
    try {
      return Promise.resolve(call()).then(
        function (value) {
          if (value && typeof value.getTracks === "function") value.getTracks().forEach(function (track) { track.stop(); });
          return "granted";
        },
        function (error) {
          return name(error) + (error && error.message === GUARD_MESSAGE ? " (guard)" : " (WebKit)");
        }
      );
    } catch (error) {
      return Promise.resolve(name(error));
    }
  }
  // A frame of our origin, made with the allow our UI gives an embedded app
  // (web/src/features/apps/app-frames.tsx, word for word) or with none, and
  // in it a bare frame made and called at once. getUserMedia of the page
  // itself, which no guard replaced, called on the MediaDevices of the bare
  // frame, leaves the guard out: what refuses it then is the allow alone.
  async function bareFrameIn(allow) {
    var element = document.createElement("iframe");
    if (allow) element.allow = "clipboard-read; clipboard-write; microphone 'none'; camera 'none'; display-capture 'none'";
    element.src = "/embed/e2e-no-such-app/";
    await new Promise(function (resolve) {
      element.onload = resolve;
      document.body.appendChild(element);
    });
    var inner = element.contentDocument.createElement("iframe");
    element.contentDocument.body.appendChild(inner);
    var w = inner.contentWindow;
    var own = Object.getOwnPropertyDescriptor(w.MediaDevices.prototype, "getUserMedia");
    var result = {
      sameOrigin: w.origin === location.origin,
      guarded: !!own && own.configurable === false,
      getUserMedia: await refusedBy(function () { return w.navigator.mediaDevices.getUserMedia({ audio: true }); }),
      unguarded: await refusedBy(function () { return navigator.mediaDevices.getUserMedia.call(w.navigator.mediaDevices, { audio: true }); })
    };
    element.remove();
    return result;
  }
  (async function () {
    try {
      out.audio = await record();
    } catch (error) {
      out.audio = { granted: false, error: name(error) };
    }
    // Audio with video first: once the camera alone is denied, WebKit refuses
    // any later request that wants it without asking the handler again.
    out.audioVideo = await attempt(function () { return navigator.mediaDevices.getUserMedia({ audio: true, video: true }); });
    out.video = await attempt(function () { return navigator.mediaDevices.getUserMedia({ video: true }); });
    out.devices = await navigator.mediaDevices.enumerateDevices().then(
      function (list) { return list.map(function (device) { return device.kind; }); },
      name
    );
    out.embedFrame = await frame("embed");
    out.srcdocFrame = await frame("srcdoc");
    out.bareInEmbed = await bareFrameIn(true);
    out.bareInPlain = await bareFrameIn(false);
    // getDisplayMedia needs the person's click: a button over the page.
    var button = document.createElement("button");
    button.style.cssText = "position:fixed;inset:0;z-index:2147483647;opacity:0.01";
    button.onclick = function () {
      button.remove();
      var display = navigator.mediaDevices.getDisplayMedia;
      (typeof display === "function" ? attempt(function () { return navigator.mediaDevices.getDisplayMedia({ video: true }); }) : Promise.resolve("absent")).then(
        function (value) {
          out.display = value;
          out.done = true;
        }
      );
    };
    document.body.appendChild(button);
    out.clickReady = true;
  })();
})();
JS
)" >/dev/null
wait_for "the cases before the click" '[ "$(outcome clickReady)" = true ]' 60 || { result; die "the cases did not get to the click"; }
DISPLAY=$DISPLAY_NAME xdotool mousemove 800 500 click 1
wait_for "the cases" '[ "$(outcome done)" = true ]' 30 || { result; die "the click did not reach the page"; }
R=$(result)
printf '%s\n' "$R" >"$ROOT/cases.json"
echo "$R"
get() { jget "$R" "$1"; }

say "1. voice input's check"
check "a secure page" '[ "$(get support.secure)" = true ]'
check "getUserMedia is there" '[ "$(get support.getUserMedia)" = true ]'
check "AudioWorkletNode is there" '[ "$(get support.audioWorklet)" = true ]'

say "2. the page records"
check "getUserMedia({ audio }) is granted ($(get audio.error))" '[ "$(get audio.granted)" = true ]'
check "16 kHz PCM, 2 s of it ($(get audio.samples16k) samples from $(get audio.contextRate) Hz)" '[ "$(get audio.samples16k)" -ge 24000 ]'
check "not silent ($(get audio.nonZero) non-zero samples, peak $(get audio.peak))" '[ "$(get audio.nonZero)" -gt 0 ]'
check "the page lists a microphone ($(get devices))" 'case "$(get devices)" in *audioinput*) true ;; *) false ;; esac'

say "3. no camera and no screen for the page"
check "getUserMedia({ audio, video }): $(get audioVideo)" '[ "$(get audioVideo)" = NotAllowedError ]'
check "getUserMedia({ video }): $(get video)" '[ "$(get video)" = NotAllowedError ]'
check "getDisplayMedia, from a click: $(get display)" '[ "$(get display)" = NotAllowedError ]'
check "the handler denied camera and microphone together" '[ "$(count "denied CameraAndMicrophone media request")" -ge 1 ]'
check "the handler denied the camera" '[ "$(count "denied Camera media request")" -ge 1 ]'
check "the handler denied the screen" '[ "$(count "denied DisplayCapture media request")" -ge 1 ]'

say "4. nothing for a frame"
for frame in embedFrame srcdocFrame; do
  check "$frame is of the page's origin" '[ "$(get $frame.sameOrigin)" = true ]'
  for call in getUserMedia getDisplayMedia enumerateDevices; do
    check "$frame: $call: $(get $frame.$call)" '[ "$(get $frame.$call)" = NotAllowedError ]'
  done
  check "$frame cannot put getUserMedia back: $(get $frame.putBack), then $(get $frame.afterPutBack)" \
    '[ "$(get $frame.putBack)" != allowed ] && [ "$(get $frame.afterPutBack)" = NotAllowedError ]'
done

say "5. nothing for a frame an embedded app's frame makes"
check "a bare frame in the embedded app's frame is of the page's origin" '[ "$(get bareInEmbed.sameOrigin)" = true ]'
check "its getUserMedia is refused: $(get bareInEmbed.getUserMedia)" \
  'case "$(get bareInEmbed.getUserMedia)" in NotAllowedError*) true ;; *) false ;; esac'
check "with the frame guard gone around, the allow refuses it: $(get bareInEmbed.unguarded)" \
  '[ "$(get bareInEmbed.unguarded)" = "NotAllowedError (WebKit)" ]'
echo "info: the bare frame had the guard: $(get bareInEmbed.guarded); in a frame without the allow, the guard gone around: $(get bareInPlain.unguarded)"

say "quit"
command quit >/dev/null
wait_for "the app to quit" '! alive "$SESSION"' 60 || true
if alive "$SESSION"; then fail "the app did not quit"; else pass "the app quit"; fi

[ "$FAILED" = 0 ] || die "failed (logs: $LOGS)"
say "e2e-microphone-linux: all passed"
