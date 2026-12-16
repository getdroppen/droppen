// `features/cloud/qr.tsx`'s `QrScanner`: once the camera reads a code it
// takes, the camera goes off — whatever the page then makes of the text (a
// code of a newer Droppen is one it takes, and only said to be one) — and
// "scan again" turns it back on and reads again; a scanner that goes away
// turns it off too. A real DOM (jsdom), a fake camera whose tracks are
// counted, and a fake `BarcodeDetector` that reads what the test holds up.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

/** What the camera sees next, one frame each; an empty frame once they are read. */
const frames: string[] = [];
/** Every track the camera handed out, and whether it was stopped. */
const tracks: { stopped: boolean }[] = [];

Object.defineProperty(window.navigator, "mediaDevices", {
  configurable: true,
  value: {
    getUserMedia: async () => {
      const track = {
        stopped: false,
        stop() {
          this.stopped = true;
        },
      };
      tracks.push(track);
      return { getTracks: () => [track] };
    },
  },
});
(window.HTMLMediaElement.prototype as unknown as { play: () => Promise<void> }).play = async () => undefined;
(globalThis as Record<string, unknown>).BarcodeDetector = class {
  static async getSupportedFormats() {
    return ["qr_code"];
  }
  async detect() {
    const text = frames.shift();
    return text === undefined ? [] : [{ rawValue: text }];
  }
};

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
await import("./i18n-all.js");
const { QrScanner } = await import("../src/features/cloud/qr.js");

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Let the scanner run until `check` holds (3 s at most). */
async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 3_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await act(async () => sleep(20));
  }
}

test("a code read turns the camera off; scan again turns it back on and reads again", async () => {
  const read: string[] = [];
  const root = createRoot(container);
  await act(async () => root.render(<QrScanner accept={(text) => text.startsWith("RHP1-")} onText={(text) => read.push(text)} />));
  await until(() => tracks.length === 1, "the camera");
  assert.ok(container.querySelector("video"), "the camera is on");
  // A code it does not take is scanned past; the one it takes stops it.
  frames.push("https://example.com", "RHP1-NEWER");
  await until(() => read.length === 1, "a code read");
  assert.deepEqual(read, ["RHP1-NEWER"]);
  assert.equal(tracks[0]!.stopped, true, "the camera went off at once");
  assert.equal(container.querySelector("video"), null, "and is not shown");
  // Off, it reads nothing more.
  frames.push("RHP1-HELD-UP-MEANWHILE");
  await act(async () => sleep(450));
  assert.deepEqual(read, ["RHP1-NEWER"]);
  assert.deepEqual(frames, ["RHP1-HELD-UP-MEANWHILE"], "no frame was looked at");
  frames.length = 0;

  const again = container.querySelector<HTMLButtonElement>('[data-testid="qr-scan-again"]');
  assert.equal(again?.textContent, "scan again", "scan again is offered");
  await act(async () => {
    again!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
  await until(() => tracks.length === 2, "the camera again");
  assert.ok(container.querySelector("video"), "the camera is on again");
  assert.equal(container.querySelector('[data-testid="qr-scan-again"]'), null);
  frames.push("RHP1-READABLE");
  await until(() => read.length === 2, "a second code read");
  assert.deepEqual(read, ["RHP1-NEWER", "RHP1-READABLE"]);
  assert.equal(tracks[1]!.stopped, true, "off again once it read one");
  await act(async () => root.unmount());
});

test("a scanner that goes away turns the camera off", async () => {
  const root = createRoot(container);
  const before = tracks.length;
  await act(async () => root.render(<QrScanner accept={() => true} onText={() => undefined} />));
  await until(() => tracks.length === before + 1, "the camera");
  assert.equal(tracks.at(-1)!.stopped, false);
  await act(async () => root.unmount());
  assert.equal(tracks.at(-1)!.stopped, true);
});
