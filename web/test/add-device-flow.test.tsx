// `features/cloud/add-device.tsx`'s `AddDevice`, driven as a person drives
// it, over a fake account whose pairing reads the test answers by hand:
// - a code run is held across the code and confirm steps: its look for the
//   claim goes on once the confirm step shows, and confirming adds the
//   candidate once, with the claim that came, and ends the run;
// - leaving the code tab while the run waits for its answer ends the run:
//   an answer that comes after is never confirmed, and nothing is added;
// - "scan again" puts away what the page said about the last code read.
// A real DOM (jsdom), a fake camera and a fake `BarcodeDetector`.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

/** What the camera sees next, one frame each. */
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
const e2e = await import("../src/lib/e2e/index.js");
const { AddDevice } = await import("../src/features/cloud/add-device.js");
type AddDeviceProps = Parameters<typeof AddDevice>[0];
type Candidate = Parameters<AddDeviceProps["account"]["pairDevice"]>[0];

const ACCOUNT = "a-abcdefghijklmnop";
const NEW = "d-qrstuvwxyz234567";
const OLD = "d-7654zyxwvutsrqpo";
const CODE = "48151623";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Let the page run until `check` holds (3 s at most). */
async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 3_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await act(async () => sleep(20));
  }
}

const click = (el: Element) => act(async () => void el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const tab = (name: string) => [...container.querySelectorAll('[role="tab"]')].find((t) => t.textContent === name)!;
const button = (name: string) => [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === name);

/** A read of the pairing's messages the test has not answered yet. */
interface Read {
  signal?: AbortSignal;
  answer: (messages: { n: number; from: "initiator" | "responder"; body: Uint8Array }[]) => void;
}

/**
 * An account with one device showing a code (`NEW`), whose reads of the
 * pairing's messages wait for the test, and whose additions are counted.
 */
function fakeAccount() {
  const posted: Uint8Array[] = [];
  const reads: Read[] = [];
  const added: Candidate[] = [];
  const account = {
    account: ACCOUNT,
    deviceId: "d-0000000000000000",
    chain: null,
    session: { token: "t" },
    api: {
      pairings: async () => [{ id: "p-1", device: NEW, createdMs: Date.now() }],
      postPairingMessage: async (_token: string, _id: string, _from: string, body: Uint8Array) => {
        posted.push(body);
        return posted.length;
      },
      pairingMessages: (_token: string, _id: string, _after: number, signal?: AbortSignal) =>
        new Promise((answer) => reads.push({ signal, answer })),
      closePairing: async () => undefined,
    },
    pairDevice: async (c: Candidate) => {
      added.push(c);
      return "delivered" as const;
    },
  } as unknown as AddDeviceProps["account"];
  return { account, posted, reads, added };
}

/** The new device's answer to the hello the page posted, and its pairing secret. */
async function answerTo(hello: Uint8Array) {
  const h = e2e.decodePakeHello(hello);
  const run = await e2e.Cpace.start("responder", e2e.utf8(CODE), e2e.channelId(ACCOUNT, NEW), h.sid);
  const keys = await run.finish(h.share);
  const keyOf = (n: number) => new Uint8Array(32).fill(n);
  const answer = await e2e.pakeAnswer(h, run.share, NEW, keyOf(1), keyOf(2), keys);
  return { answer: e2e.encodePakeAnswer(answer), pairSecret: keys.pairSecret };
}

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  frames.length = 0;
});

async function mount(account: AddDeviceProps["account"], initialMode: AddDeviceProps["initialMode"]) {
  root = createRoot(container);
  await act(async () => root!.render(<AddDevice account={account} link={null as unknown as AddDeviceProps["link"]} onDone={() => undefined} initialMode={initialMode} />));
}

/** Type the code and check it, as a person does. */
async function enterCode() {
  await until(() => container.querySelector('input[type="radio"]') !== null, "the device showing a code");
  const input = container.querySelector<HTMLInputElement>('input[placeholder="0000 0000"]')!;
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setValue.call(input, CODE);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void input.form!.dispatchEvent(new window.Event("submit", { bubbles: true, cancelable: true })));
}

test("a code run goes on across the confirm step, and confirming adds the candidate once, with the claim that came", async () => {
  const { account, posted, reads, added } = fakeAccount();
  await mount(account, "code");
  await enterCode();
  await until(() => posted.length === 1 && reads.length === 1, "the hello, and a read for the answer");
  const { answer, pairSecret } = await answerTo(posted[0]!);
  await act(async () => reads[0]!.answer([{ n: 1, from: "initiator", body: posted[0]! }, { n: 2, from: "responder", body: answer }]));
  await until(() => button("the fingerprints match: add it") !== undefined, "the confirm step");
  // The code step is gone; the look for the claim is not.
  await until(() => reads.length === 2, "a read for the claim, from the confirm step");
  const claim = e2e.encodeClaim(await e2e.createClaim(OLD, pairSecret));
  await act(async () => reads[1]!.answer([{ n: 3, from: "responder", body: claim }]));
  await act(async () => sleep(50));
  await click(button("the fingerprints match: add it")!);
  await until(() => (container.textContent ?? "").includes(`added ${NEW}`), "the device added");
  assert.equal(added.length, 1, "added once");
  assert.equal(added[0]!.device, NEW);
  assert.equal(added[0]!.replaces, OLD, "with the claim that came while the fingerprints were compared");
  await act(async () => sleep(1_200));
  assert.equal(reads.length, 2, "the run ended: nothing read after");
});

test("leaving the code tab while the run waits for its answer ends it: an answer that comes after is never confirmed", async () => {
  const { account, posted, reads, added } = fakeAccount();
  await mount(account, "code");
  await enterCode();
  await until(() => posted.length === 1 && reads.length === 1, "the hello, and a read for the answer");
  await click(tab("paste its text"));
  assert.equal(reads[0]!.signal?.aborted, true, "the read for the answer is aborted");
  // The answer the hub had comes back all the same.
  const { answer } = await answerTo(posted[0]!);
  await act(async () => reads[0]!.answer([{ n: 1, from: "initiator", body: posted[0]! }, { n: 2, from: "responder", body: answer }]));
  await act(async () => sleep(1_200));
  assert.equal(button("the fingerprints match: add it"), undefined, "no confirm step");
  assert.ok(container.querySelector("textarea"), "still on the paste tab");
  assert.equal(reads.length, 1, "nothing read after");
  assert.equal(added.length, 0, "nothing added");
});

test("scan again puts away what the page said about the last code", async () => {
  const { account } = fakeAccount();
  const before = tracks.length;
  await mount(account, "scan");
  await until(() => tracks.length === before + 1, "the camera");
  const offer = { account: ACCOUNT, device: NEW, signKey: new Uint8Array(32).fill(1), dhKey: new Uint8Array(32).fill(2), secret: new Uint8Array(32).fill(3), replaces: OLD };
  const newer = e2e.OFFER_PREFIX + e2e.base32(Uint8Array.of(3, ...e2e.encodeOffer(offer).subarray(1)));
  frames.push(newer);
  const said = () => container.querySelector('[role="alert"][data-signal="failed"]')?.textContent ?? null;
  await until(() => said() !== null, "what the page says about the code");
  assert.equal(said(), "this pairing code comes from a newer Droppen: reload this page, then read it again");
  await click(container.querySelector('[data-testid="qr-scan-again"]')!);
  assert.equal(said(), null, "put away once the camera is on again");
  await until(() => tracks.length === before + 2, "the camera again");
});
