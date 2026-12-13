// Whether the page can record (`browserVoiceSupport`), read from the page as
// a browser describes it, not injected: an insecure page (plain http on the
// local network) says so whatever microphone API it has or lacks, so the
// reason shown is the right one; a secure page without `getUserMedia` or
// without audio worklets cannot record; a secure page with both can.
import assert from "node:assert/strict";
import test from "node:test";
import { browserVoiceSupport } from "../src/features/voice-input/microphone.js";

const scope = globalThis as Record<string, unknown>;
const saved = {
  window: Object.getOwnPropertyDescriptor(globalThis, "window"),
  navigator: Object.getOwnPropertyDescriptor(globalThis, "navigator"),
  AudioWorkletNode: Object.getOwnPropertyDescriptor(globalThis, "AudioWorkletNode"),
};

function page({ secure, getUserMedia, worklet }: { secure: boolean; getUserMedia: boolean; worklet: boolean }) {
  Object.defineProperty(globalThis, "window", { configurable: true, value: { isSecureContext: secure } });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: getUserMedia ? { mediaDevices: { getUserMedia: async () => null } } : {},
  });
  if (worklet) Object.defineProperty(globalThis, "AudioWorkletNode", { configurable: true, value: class {} });
  else delete scope.AudioWorkletNode;
}

test.afterEach(() => {
  for (const [name, descriptor] of Object.entries(saved)) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete scope[name];
  }
});

test("an insecure page with no microphone API: insecure, not unsupported", () => {
  page({ secure: false, getUserMedia: false, worklet: false });
  assert.equal(browserVoiceSupport(), "insecure");
});

test("an insecure page that has the API: still insecure", () => {
  page({ secure: false, getUserMedia: true, worklet: true });
  assert.equal(browserVoiceSupport(), "insecure");
});

test("a secure page without getUserMedia: unsupported", () => {
  page({ secure: true, getUserMedia: false, worklet: true });
  assert.equal(browserVoiceSupport(), "unsupported");
});

test("a secure page without audio worklets: unsupported", () => {
  page({ secure: true, getUserMedia: true, worklet: false });
  assert.equal(browserVoiceSupport(), "unsupported");
});

test("a secure page with both: ok", () => {
  page({ secure: true, getUserMedia: true, worklet: true });
  assert.equal(browserVoiceSupport(), "ok");
});

test("no page at all: unsupported", () => {
  delete scope.window;
  assert.equal(browserVoiceSupport(), "unsupported");
});
