import { expect, test, type Page } from "@playwright/test";

// Voice input's real capture path (`openBrowserMicrophone`) when a recording
// is thrown away or breaks, in both engines, on the capture page
// (`web/test/playwright/voice-capture.html`) with a synthetic stream whose
// tracks the page keeps:
// - thrown away (cancel, or the composer going) while the audio worklet's
//   module is still loading — held back here: the page's import of its
//   address, the step before `addModule` (whose own fetch a page route does
//   not see) — the granted stream is let go at once, not when it arrives;
// - thrown away while the permission is still being asked for, the stream
//   granted afterwards is stopped as it arrives;
// - the audio thread failing (a processor that throws as it is built,
//   handed in as that address) is a failed recording: the stream is let go
//   and nothing is made to send.

/** The import of the worklet's address, whatever else its query holds (a dev server's reload stamp). */
const WORKLET_ADDRESS = (url: URL) =>
  url.pathname.endsWith("/capture.worklet.ts") && url.searchParams.has("worker") && url.searchParams.has("url");

interface Capture {
  states: string[];
  wav: number[] | null;
  failure: string | null;
}

const capture = (page: Page) => page.evaluate(() => (window as unknown as { __voiceCapture: Capture }).__voiceCapture);
const tracks = (page: Page) =>
  page.evaluate(() => (window as unknown as { __voiceTracks: MediaStreamTrack[] }).__voiceTracks.map((track) => track.readyState));

/** Hold the worklet's module back until `release` is called. */
async function holdWorklet(page: Page) {
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route(WORKLET_ADDRESS, async (route) => {
    await held;
    await route.continue();
  });
  return release;
}

for (const button of ["cancel", "dispose"] as const) {
  test(`${button} while the worklet loads: the granted stream is let go at once`, async ({ page }) => {
    const release = await holdWorklet(page);
    await page.goto("/test/playwright/voice-capture.html?microphone=synthetic");
    await page.locator("#record").click();
    await expect.poll(() => tracks(page)).toEqual(["live"]);
    await page.locator(`#${button}`).click();
    // The module is still held back: the stream must already be stopped.
    await expect.poll(() => tracks(page), { timeout: 2_000 }).toEqual(["ended"]);
    release();
    await page.waitForTimeout(500);
    expect(await tracks(page)).toEqual(["ended"]);
    const { states, wav } = await capture(page);
    expect(states).not.toContain("recording");
    expect(wav).toBeNull();
  });
}

test("cancel while the permission is asked for: the stream granted afterwards is stopped as it arrives", async ({ page }) => {
  // The worklet held back too, so the stream must be stopped on arrival, not at the next step.
  const release = await holdWorklet(page);
  await page.goto("/test/playwright/voice-capture.html?microphone=synthetic&grantDelay=800");
  await page.locator("#record").click();
  await page.locator("#cancel").click();
  await expect.poll(() => tracks(page), { timeout: 5_000 }).toEqual(["ended"]);
  release();
  await page.waitForTimeout(500);
  expect(await tracks(page)).toEqual(["ended"]);
  expect((await capture(page)).states).not.toContain("recording");
});

test("the audio thread fails: the recording fails, the stream is let go, nothing is made to send", async ({ page }) => {
  // It breaks once, as it is built: a processor that throws on every render
  // quantum floods WebKit's page with errors until it stops answering.
  const broken =
    'class Broken extends AudioWorkletProcessor { constructor() { super(); throw new Error("broken on purpose"); } process() { return true; } }\nregisterProcessor("droppen-voice-capture", Broken);\n';
  await page.route(WORKLET_ADDRESS, (route) =>
    route.fulfill({
      contentType: "text/javascript",
      body: `export default URL.createObjectURL(new Blob([${JSON.stringify(broken)}], { type: "text/javascript" }));\n`,
    }),
  );
  await page.goto("/test/playwright/voice-capture.html?microphone=synthetic");
  await page.locator("#record").click();
  await expect.poll(async () => (await capture(page)).failure, { timeout: 5_000 }).toBe("microphone_failed");
  expect((await capture(page)).states.at(-1)).toBe("error");
  await expect.poll(() => tracks(page)).toEqual(["ended"]);
  // No file was made: there is nothing to send. (Pressing again would start a
  // new recording, through the same broken processor.)
  await page.waitForTimeout(300);
  expect((await capture(page)).wav).toBeNull();
  expect((await capture(page)).states.at(-1)).toBe("error");
});
