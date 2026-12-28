import { type Browser, type BrowserContext, devices, type Page } from "@playwright/test";

/*
 * Two devices of one account, for the specs: a computer's page, which has the
 * mock hub, and a phone's, whose hub requests are carried to it. The real app
 * is on both.
 */

export type HubCall = { url: string; method: string; headers: [string, string][]; body: string | null };
export type HubAnswer = { status: number; headers: [string, string][]; body: string | null };

/** The computer's browser holds the account's passkey and answers with it; the phone's has none, and its prompt is closed. */
export function fakePasskeys(holdsOne: boolean): void {
  const bytes = (...n: number[]) => new Uint8Array(n).buffer;
  const w = window as unknown as Record<string, unknown>;
  if (typeof w.PublicKeyCredential !== "function") w.PublicKeyCredential = function PublicKeyCredential() {};
  Object.defineProperty(w.PublicKeyCredential, "isConditionalMediationAvailable", { configurable: true, value: async () => false });
  Object.defineProperty(navigator, "credentials", {
    configurable: true,
    value: {
      create: async () => null,
      get: async () => {
        if (!holdsOne) throw new DOMException("closed", "NotAllowedError");
        return {
          id: "AQID",
          rawId: bytes(1, 2, 3),
          type: "public-key",
          authenticatorAttachment: "platform",
          response: { clientDataJSON: bytes(4), authenticatorData: bytes(5), signature: bytes(6), userHandle: bytes(7) },
          getClientExtensionResults: () => ({}),
        };
      },
    },
  });
}

/** Signed in on the computer; `joinCodes: false`: its hub takes no join codes. */
export async function openComputer(browser: Browser, baseURL: string, { joinCodes = true, clock = false, at = "/?scenario=cloud-link-done&theme=light&lang=en&chrome=0" } = {}): Promise<{ context: BrowserContext; page: Page }> {
  // Named in full: a context made here starts from the project's own, which may be a phone's.
  const { defaultBrowserType: _, ...desktop } = devices[browser.browserType().name() === "webkit" ? "Desktop Safari" : "Desktop Chrome"];
  const context = await browser.newContext({ ...desktop, viewport: { width: 1280, height: 900 }, isMobile: false, hasTouch: false, locale: "en-US", baseURL });
  const page = await context.newPage();
  if (clock) await page.clock.install();
  await page.addInitScript(fakePasskeys, true);
  if (!joinCodes) await page.addInitScript(() => Object.assign(window, { __previewJoinCodesOff: true }));
  await page.goto(at);
  return { context, page };
}

/** A phone's network: none, as long as it is `down`. */
export type Net = { down: boolean };

/** The phone's network goes, or comes back, which its page is told of as a browser tells it. */
export async function network(phone: Page, net: Net, up: boolean): Promise<void> {
  net.down = !up;
  await phone.context().setOffline(!up);
}

/** A phone that never signed in; `calls`: every request it makes to the hub, as sent. `clock`: its page's own, for a spec to wind. */
export async function openPhone(browser: Browser, baseURL: string, computer: Page, { at = "/?scenario=cloud-sign-in&theme=light&lang=en&chrome=0", calls = [] as HubCall[], net = { down: false } as Net, clock = false, userAgent }: { at?: string; calls?: HubCall[]; net?: Net; clock?: boolean; userAgent?: string } = {}): Promise<{ context: BrowserContext; page: Page }> {
  const { defaultBrowserType: _, ...iphone } = devices["iPhone 13"];
  const context = await browser.newContext({ ...iphone, ...(userAgent ? { userAgent } : {}), locale: "en-US", baseURL });
  const page = await context.newPage();
  if (clock) await page.clock.install();
  await page.addInitScript(fakePasskeys, false);
  await page.exposeFunction("__previewSharedHub", (call: HubCall) => {
    if (net.down) throw new Error("no network");
    calls.push(call);
    return computer.evaluate((c) => (window as unknown as { __previewHub: (call: HubCall) => Promise<HubAnswer> }).__previewHub(c), call);
  });
  await page.goto(at);
  return { context, page };
}
