import { expect, test, type Page, type Request } from "@playwright/test";

// The capture worklet's file not loading, on the real capture path
// (`openBrowserMicrophone`, `web/test/playwright/voice-capture.html`) with a
// synthetic stream, in both engines. Held back here is the page's import of
// the worklet's address, the step before `addModule` (whose own fetch a page
// route does not see):
// - never had: the recording fails as the recorder not loading
//   (`capture_load_failed`), not as the microphone; it was asked for once
//   more first, and the stream is let go;
// - had on the second ask, a moment later (a device back from a restart):
//   the recording starts;
// - fetched ahead, as the composer does once its button is offered: the
//   address and the file are asked for before any press, and the press needs
//   the address from nowhere.
// Whether a press then takes the file from the browser's cache with the
// device gone is up to the engine: Chromium's `addModule` does, WebKit's asks
// again (measured against a production build; a dev server's files are
// `no-cache`, so it is not checked here).

/** The import of the worklet's address, whatever else its query holds (a dev server's reload stamp). */
const WORKLET_ADDRESS = (url: URL) =>
  url.pathname.endsWith("/capture.worklet.ts") && url.searchParams.has("worker") && url.searchParams.has("url");
/** The worklet's own file, as the dev server serves it. */
const WORKLET_FILE = (request: Request) => {
  const url = new URL(request.url());
  return url.pathname.endsWith("/capture.worklet.ts") && url.searchParams.has("worker_file");
};
/** The wait before the second ask (`WORKLET_RETRY_MS`). */
const RETRY_MS = 1_500;

interface Capture {
  states: string[];
  wav: number[] | null;
  failure: string | null;
}

const capture = (page: Page) => page.evaluate(() => (window as unknown as { __voiceCapture: Capture }).__voiceCapture);
const tracks = (page: Page) =>
  page.evaluate(() => (window as unknown as { __voiceTracks: MediaStreamTrack[] }).__voiceTracks.map((track) => track.readyState));
const settled = (page: Page) =>
  expect.poll(async () => (await capture(page)).states.at(-1) ?? "", { timeout: 10_000 }).toMatch(/^(recording|error|denied)$/);

/** Refuse the first `refused` asks for the worklet's address (all of them, by default); count every ask. */
async function refuseAddress(page: Page, refused = Number.POSITIVE_INFINITY) {
  const asked = { count: 0 };
  await page.route(WORKLET_ADDRESS, async (route) => {
    asked.count++;
    if (asked.count <= refused) await route.abort("connectionrefused");
    else await route.continue();
  });
  return asked;
}

test("the worklet never had: the recording fails as the recorder not loading, after one more ask, and the stream is let go", async ({ page }) => {
  const asked = await refuseAddress(page);
  await page.goto("/test/playwright/voice-capture.html?microphone=synthetic");
  const pressed = Date.now();
  await page.locator("#record").click();
  await settled(page);
  const { states, failure, wav } = await capture(page);
  expect(states.at(-1)).toBe("error");
  expect(failure).toBe("capture_load_failed");
  expect(Date.now() - pressed).toBeGreaterThanOrEqual(RETRY_MS);
  expect(asked.count).toBeGreaterThanOrEqual(2);
  expect(wav).toBeNull();
  await expect.poll(() => tracks(page)).toEqual(["ended"]);
});

test("the worklet had on the second ask, a moment later: the recording starts", async ({ page }) => {
  const asked = await refuseAddress(page, 1);
  await page.goto("/test/playwright/voice-capture.html?microphone=synthetic");
  await page.locator("#record").click();
  await settled(page);
  const { states, failure } = await capture(page);
  expect(failure).toBeNull();
  expect(states.at(-1)).toBe("recording");
  expect(asked.count).toBe(2);
  await page.waitForTimeout(1_000);
  await page.locator("#stop").click();
  await expect.poll(async () => (await capture(page)).wav !== null).toBe(true);
});

test("fetched ahead: the address and the file are asked for before any press, and the press needs the address from nowhere", async ({ page }) => {
  const files: string[] = [];
  page.on("request", (request) => {
    if (WORKLET_FILE(request)) files.push(request.url());
  });
  let addressAsked = 0;
  await page.route(WORKLET_ADDRESS, async (route) => {
    addressAsked++;
    await route.continue();
  });
  await page.goto("/test/playwright/voice-capture.html?microphone=synthetic");
  expect(addressAsked).toBe(0);
  await page.locator("#prefetch").click();
  await page.waitForFunction(() => (window as unknown as { __voicePrefetched?: boolean }).__voicePrefetched === true);
  expect(addressAsked).toBe(1);
  expect(files.length).toBe(1);

  // The address is not to be had any more: the press does not need it.
  await page.unroute(WORKLET_ADDRESS);
  await refuseAddress(page);
  await page.locator("#record").click();
  await settled(page);
  expect((await capture(page)).states.at(-1)).toBe("recording");
});
