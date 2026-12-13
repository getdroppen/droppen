import { expect, test } from "@playwright/test";
import { captureOnce, readWav } from "./voice-capture";

// Voice input's real capture path from the browser's own microphone:
// Chromium's fake capture device, granted without a prompt, through
// `getUserMedia`, the audio worklet and the resampler to the WAV file the
// composer would send (`web/test/playwright/voice-capture.html`). WebKit has
// no such device; `voice-input.spec.ts` records a synthetic tone on both.

test.use({
  launchOptions: { args: ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"] },
});
test.skip(({ browserName }) => browserName !== "chromium", "a fake capture device is a Chromium switch");

test("the browser's own microphone records into a 16 kHz mono WAV file with sound in it", async ({ page, context }) => {
  await context.grantPermissions(["microphone"]);
  const { seconds, peak } = readWav(await captureOnce(page, "/test/playwright/voice-capture.html"));
  expect(seconds).toBeGreaterThan(1.2);
  expect(seconds).toBeLessThan(2.5);
  expect(peak).toBeGreaterThan(1_000);
});
