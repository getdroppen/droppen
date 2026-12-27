import { expect, type Page, test } from "@playwright/test";
import { APEX, API, APP, HUB_WS, hubLog, LINK_EMAIL, LINK_TOKEN, SITE, waitForHub } from "./helpers";

/**
 * The link in a sign-in mail, over the real hosts. It names the hub's own name
 * (`droppen.test`), whatever that name serves in the deployment it is sent
 * from: the app itself, a page that sends the browser on to the app host, or a
 * redirect there. In each of them the token after the `#` must reach the page
 * that signs in, and be on no address once that page is open.
 */

const LINK = `${APEX}/signin#t=${LINK_TOKEN}`;

/** Every address the page asked for, as the browser sent it, and the page's own from the first script on. */
async function watch(page: Page): Promise<{ asked: string[]; signIns: (since: number) => string[] }> {
  const asked: string[] = [];
  page.on("request", (request) => asked.push(`${request.url()} ${request.headers().referer ?? ""}`));
  return {
    asked,
    signIns: (since) => hubLog().flatMap((e) => (e.ts >= since && e.kind === "http" && e.method === "POST" && e.path?.startsWith("/v1/login/email") ? [e.path] : [])),
  };
}

/** The link's page on `origin`: whose account it is, asked of the hub at `api.`, and nothing used. */
async function expectLinkPage(page: Page, origin: string, since: number, seen: Awaited<ReturnType<typeof watch>>): Promise<void> {
  await expect(page.getByTestId("link-address")).toHaveText(LINK_EMAIL);
  await expect(page.getByTestId("link-sign-in")).toBeVisible();
  expect(await page.evaluate(() => location.href)).toBe(`${origin}/signin`);
  const look = await waitForHub((e) => e.kind === "http" && e.ts >= since && e.method === "POST" && e.path === "/v1/login/email/look");
  expect(look).toMatchObject({ origin, allowed: true, host: new URL(API).host });
  expect(seen.signIns(since)).toEqual(["/v1/login/email/look"]);
  // A fragment is in no request; nor did the page put the token anywhere that is.
  expect(seen.asked.filter((line) => line.includes(LINK_TOKEN.slice(3)) && !line.startsWith(LINK))).toEqual([]);
  // Nor does the browser keep it, or Back lead to it.
  expect(await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, history.state, document.cookie]))).not.toContain("e2e-link");
}

test.describe("signing in with a link sent by e-mail", () => {
  test("on my.: the sign-in page asks the hub across origins, and offers a link once it says it sends them", async ({ page }) => {
    const since = Date.now();
    await page.goto(`${APP}/signin`);
    await page.getByTestId("signin-help-toggle").click();
    await expect(page.getByTestId("signin-by-link")).toBeVisible();
    // Asked of the hub: the document `my.` serves is the build's, which has no such field.
    const asked = await waitForHub((e) => e.kind === "http" && e.ts >= since && e.path === "/.well-known/droppen-hub" && e.method === "GET");
    expect(asked).toMatchObject({ origin: APP, allowed: true, host: new URL(API).host });
    expect(await page.evaluate(async () => (await (await fetch("/.well-known/droppen-hub")).json()).email_sign_in)).toBeUndefined();

    await page.getByTestId("signin-by-link").click();
    await page.getByTestId("link-email").fill(LINK_EMAIL);
    await page.getByTestId("link-send").click();
    await expect(page.getByTestId("link-sent")).toContainText(LINK_EMAIL);
    await waitForHub((e) => e.kind === "done" && e.ts >= since && e.path === "/v1/login/email" && e.method === "POST" && e.status === 202);
  });

  test("the hub's name redirects to the app (`redirect`): the browser takes the token along", async ({ page }) => {
    const seen = await watch(page);
    const since = Date.now();
    await page.goto(LINK);
    await expectLinkPage(page, APP, since, seen);
  });

  for (const mode of ["move", "app"] as const) {
    test.describe(`the hub's name serves the app's own build (\`${mode}\`)`, () => {
      // The pages of this name come from the test, which a worker would not ask.
      test.use({ serviceWorkers: "block" });
      test(mode === "move" ? "the page sends the browser on to my., token and all" : "the page signs in there", async ({ page, context, browserName }) => {
        // To Chromium a page a test serves is a public one, and may not ask the hub of this harness, on loopback, without this.
        if (browserName === "chromium") await context.grantPermissions(["local-network-access"], { origin: APEX });
        await page.route(`${APEX}/**`, async (route) => {
          const { pathname } = new URL(route.request().url());
          if (pathname === "/.well-known/droppen-hub") {
            return route.fulfill({ json: { origin: HUB_WS, app: APP, site: SITE, apex_mode: mode, email_sign_in: true } });
          }
          await route.fulfill({ response: await route.fetch({ url: `${APP}${pathname}` }) });
        });
        const seen = await watch(page);
        const since = Date.now();
        await page.goto(LINK);
        await expectLinkPage(page, mode === "move" ? APP : APEX, since, seen);
      });
    });
  }

  test("only the click uses the link, once; Back does not bring it back", async ({ page }) => {
    const seen = await watch(page);
    const since = Date.now();
    await page.goto(`${SITE}/`);
    await page.goto(LINK);
    await expectLinkPage(page, APP, since, seen);
    await page.getByTestId("link-sign-in").dblclick();
    await waitForHub((e) => e.kind === "done" && e.ts >= since && e.path === "/v1/login/email/redeem" && e.status === 200);
    await waitForHub((e) => e.kind === "http" && e.ts >= since && e.path === "/v1/devices" && e.method === "POST");
    expect(seen.signIns(since)).toEqual(["/v1/login/email/look", "/v1/login/email/redeem"]);
    await page.goBack();
    await expect(page).toHaveURL(`${SITE}/`);
    await page.goForward();
    await expect(page.getByTestId("auth-email")).toBeVisible();
    expect(page.url()).not.toContain("#t=");
    expect(seen.signIns(since)).toHaveLength(2);
  });
});
