// What voice input sends the device, pinned on both sides to one file: the
// request body for a fixed recording,
// `crates/droppen-server/src/api/voice_transcribe/contract-request.multipart`.
// Here: the real encoder makes the file's WAV from the same samples, and the
// real composer sends it as the file's multipart body byte for byte (the
// part's name, file name and content type, in that order; the boundary is
// the browser's own, so it is set to the file's before comparing). The
// server's side (`contract_tests.rs` beside the file) sends the file through the
// router as the server builds it to a provider stub, which must get the
// same WAV. The browser to a real server is run by hand, not here.
//
// The file changes only when the format does, on purpose:
// `VOICE_CONTRACT_WRITE=1` writes what the client sends now, and the
// server's test then says whether the device still takes it.
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import test from "node:test";
import { encodeWav, toPcm16 } from "../src/features/voice-input/wav.js";
import type { Transport } from "../src/lib/transport/types.js";
import { until } from "./live-dom.js";
import { bootVoiceTest } from "./voice-harness.js";

const FILE = new URL("../../crates/droppen-server/src/api/voice_transcribe/contract-request.multipart", import.meta.url);
/** The file's boundary: the server's test posts it with this one. */
const BOUNDARY = "voice-route-test-boundary";
const HEAD = `--${BOUNDARY}\r\nContent-Disposition: form-data; name="audio"; filename="recording.wav"\r\nContent-Type: audio/wav\r\n\r\n`;
const TAIL = `\r\n--${BOUNDARY}--\r\n`;
const RATE = 16_000;

/**
 * 0.6 s at 16 kHz: the clamping, scaling and rounding first (out of range,
 * the half steps, the smallest, not a number), then a sawtooth. Every value
 * is exact in binary and none needs a sine, so the samples are the same
 * wherever the test runs.
 */
function samples(): Float32Array {
  const out = new Float32Array(9_600);
  const edges = [0, 1, -1, 1.5, -1.5, 0.5, -0.5, 1 / 65_536, -1 / 65_536, Number.NaN];
  out.set(edges);
  for (let n = edges.length; n < out.length; n++) out[n] = ((n % 80) - 40) / 64;
  return out;
}

const latin1 = (bytes: Uint8Array) => Buffer.from(bytes).toString("latin1");

/** Where two byte strings first differ, with a few bytes of each around it. */
function firstDifference(got: Uint8Array, want: Uint8Array): string {
  const at = got.findIndex((byte, i) => byte !== want[i]);
  const from = Math.max(0, (at < 0 ? Math.min(got.length, want.length) : at) - 8);
  const hex = (bytes: Uint8Array) => Buffer.from(bytes.subarray(from, from + 24)).toString("hex");
  return `${got.length} bytes against ${want.length}; first difference at ${at < 0 ? "the end" : at}: got ${hex(got)}, want ${hex(want)}`;
}

function sameBytes(got: Uint8Array, want: Uint8Array, what: string) {
  assert.ok(Buffer.compare(Buffer.from(got), Buffer.from(want)) === 0, `${what}: ${firstDifference(got, want)}`);
}

/** The recording inside the file, after checking the part around it. */
function fileAudio(file: Uint8Array): Uint8Array {
  const text = latin1(file);
  assert.ok(text.startsWith(HEAD), "the file starts with the audio part's head");
  assert.ok(text.endsWith(TAIL), "and ends with the closing boundary");
  return file.subarray(HEAD.length, file.length - TAIL.length);
}

const voice = await bootVoiceTest();
const { React } = voice;

/** What the composer hands the device for the fixed recording. */
interface Upload {
  method: string;
  path: string;
  query: string;
  contentType: string;
  lane: string | undefined;
  body: Uint8Array;
}

async function sentByTheComposer(): Promise<Upload> {
  let upload: Upload | null = null;
  const device = voice.device([], () => Response.json({ text: "unused" }));
  const transport: Transport = {
    ...device,
    fetch: async (request, options) => {
      const url = new URL(request.url);
      if (url.pathname !== "/api/voice/transcribe") return device.fetch(request, options);
      upload = {
        method: request.method,
        path: url.pathname,
        query: url.search,
        contentType: request.headers.get("content-type") ?? "",
        lane: options?.class,
        body: new Uint8Array(await request.arrayBuffer()),
      };
      return Response.json({ text: "the stub's words", providerId: "openai" });
    },
  };
  const mic = voice.microphone();
  const page = await voice.mount(transport, <voice.Composer name="a" initial="" />);
  try {
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    // In the worklet's pieces, at the rate the WAV is sent at: nothing to resample.
    const pcm = samples();
    await React.act(async () => {
      for (let at = 0; at < pcm.length; at += 128) mic.state.sink?.take(pcm.slice(at, at + 128), RATE);
    });
    await voice.press(voice.button());
    await until("the recording sent", () => upload !== null);
    await until("its text in", () => voice.field()?.value === "the stub's words");
  } finally {
    page.unmount();
  }
  return upload as unknown as Upload;
}

test("the encoder makes the file's WAV from the fixed samples", () => {
  const wav = encodeWav(toPcm16(samples()));
  if (process.env.VOICE_CONTRACT_WRITE === "1") return;
  sameBytes(wav, fileAudio(new Uint8Array(readFileSync(FILE))), "the WAV");
});

test("the composer sends the fixed recording as the file's multipart body", async () => {
  const upload = await sentByTheComposer();
  assert.equal(upload.method, "POST");
  assert.equal(upload.path, "/api/voice/transcribe");
  assert.equal(upload.query, "", "the default provider: no query");
  assert.equal(upload.lane, "blob", "on the blob lane, as attachments");
  const boundary = /^multipart\/form-data; boundary=(.+)$/.exec(upload.contentType)?.[1];
  assert.ok(boundary, `a multipart body with its boundary: ${upload.contentType}`);
  const body = new Uint8Array(Buffer.from(latin1(upload.body).split(boundary).join(BOUNDARY), "latin1"));
  if (process.env.VOICE_CONTRACT_WRITE === "1") writeFileSync(FILE, body);
  sameBytes(body, new Uint8Array(readFileSync(FILE)), "the body");
});
