import { devices, expect, test } from "@playwright/test";
import { API, APP, HOSTS, HUB_WS, SITE, cspSources, indexedDbNames, waitForHub, webauthnPolicy } from "./helpers";

/**
 * `www.droppen.test`: the real site-role build. The hub's marker is in its
 * pages, but they are the public pages only, each drawn into a file of its
 * own: no key store, no service worker, WebAuthn denied by policy, and every
 * way into the app absolute to `my.`.
 */
test.describe("site on www.", () => {
  test("is site mode: the hub marker, and only the HTTP API in connect-src", async ({ page }) => {
    const response = await page.goto(`${SITE}/`);
    expect(response?.status()).toBe(200);
    await expect(page.locator('meta[name="droppen-hub"]')).toHaveAttribute("content", HUB_WS);
    await expect(page.locator('[data-testid="landing"]')).toBeVisible();

    const csp = (await response?.headerValue("content-security-policy")) ?? "";
    const connect = cspSources(csp, "connect-src");
    expect(connect).toContain("'self'");
    // Its pages call the HTTP API (the latest release, the waitlist), never its socket.
    expect(connect).toContain(API);
    expect(connect.join(" ")).not.toContain(`wss://${HOSTS.api}`);
  });

  test.describe("a Mac visitor", () => {
    // Only a hero that offers a download asks for the release: a Windows or
    // phone hero names no file. The Chromium and Firefox desktop devices
    // report Windows, so every engine visits as a Mac here.
    test.use({ userAgent: devices["Desktop Safari"].userAgent });

    test("asks the API for the latest release, not www., which has no /v1/", async ({ page }) => {
      const startedAt = Date.now();
      await page.goto(`${SITE}/`);
      const asked = await waitForHub(
        (entry) => entry.kind === "http" && entry.ts >= startedAt && entry.path === "/v1/releases/latest" && entry.origin === SITE,
      );
      expect(asked.allowed, "the API must allow www.droppen.test's origin").toBe(true);
      expect(asked.host).toBe(HOSTS.api);
    });
  });

  test("Permissions-Policy denies WebAuthn", async ({ page, browserName }) => {
    const response = await page.goto(`${SITE}/`);
    const policy = webauthnPolicy(await response?.headerValue("permissions-policy"));
    expect(policy.get).toBe("()");
    expect(policy.create).toBe("()");

    // Where the browser exposes the effective policy, it says the same.
    const effective = await page.evaluate(() => {
      const doc = document as unknown as { featurePolicy?: { allowsFeature?: (name: string) => boolean } };
      return doc.featurePolicy?.allowsFeature ? doc.featurePolicy.allowsFeature("publickey-credentials-get") : undefined;
    });
    if (effective !== undefined) expect(effective, `${browserName} must deny publickey-credentials-get here`).toBe(false);
  });

  test("keeps no device keys and registers no worker", async ({ page }) => {
    await page.goto(`${SITE}/`);
    await expect(page.locator('[data-testid="landing"]')).toBeVisible();
    await page.waitForTimeout(1_000);
    const state = await page.evaluate(async () => {
      const registrations = "serviceWorker" in navigator ? (await navigator.serviceWorker.getRegistrations()).map((r) => r.scope) : [];
      const factory = indexedDB as IDBFactory & { databases?: () => Promise<{ name?: string }[]> };
      const names = typeof factory.databases === "function" ? (await factory.databases()).map((db) => db.name ?? "") : [];
      return { registrations, names };
    });
    expect(state.registrations).toEqual([]);
    expect(state.names).not.toContain("rh-e2e");
    expect(await indexedDbNames(page)).not.toContain("rh-e2e");
  });

  test("a page is a file of its own, the app's paths go to my., and any other path is a 404", async ({ page }) => {
    const get = async (path: string) => {
      const response = await page.request.get(`${SITE}${path}`, { maxRedirects: 0 });
      return { status: response.status(), location: response.headers().location, text: await response.text() };
    };
    for (const path of ["/pricing", "/pricing/", "/pricing?from=e2e"]) {
      const { status, text } = await get(path);
      expect(status, path).toBe(200);
      expect(text).toContain(`<link rel="canonical" href="${SITE}/pricing" />`);
      expect(text).toMatch(/<h1[ >]/);
    }
    expect(await get("/sessions/a%20b/c?x=1")).toMatchObject({ status: 302, location: `${APP}/sessions/a%20b/c?x=1` });
    expect(await get("/pricing.html?from=e2e")).toMatchObject({ status: 307, location: "/pricing?from=e2e" });
    for (const path of ["/no/such/page", "/_redirects", "/_headers"]) {
      const none = await get(path);
      expect(none.status, path).toBe(404);
      expect(none.text).toContain("Page not found");
    }
  });

  test("app links are absolute to my.", async ({ page }) => {
    await page.goto(`${SITE}/`);
    await expect(page.locator('[data-testid="landing"]')).toBeVisible();
    const links = await page.locator("a[href]").evaluateAll((anchors) => anchors.map((a) => (a as HTMLAnchorElement).href));
    const intoApp = links.filter((href) => href.startsWith(`${APP}/`) || href === APP);
    expect(intoApp.length).toBeGreaterThanOrEqual(2);
    for (const href of intoApp) expect(new URL(href).host).toBe(HOSTS.app);
    // Sign-in and the app itself are not pages of this host.
    expect(links.some((href) => href === `${SITE}/signin` || href === `${SITE}/sessions`)).toBe(false);
  });
});
