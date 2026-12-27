import { devices, expect, type Page, test } from "@playwright/test";

/**
 * A forgotten password and no passkey: from "Can't sign in?" to the page that
 * waits to be let in, by a link sent by e-mail. The real app over the mock
 * hub, which sends no mail: a link's token says itself what becomes of it
 * (`web/fixtures/mock-hub.ts`).
 */

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;
const WAY_IN = /\/v1\/login\/email(?:\/look|\/redeem)?$/;

async function openSignIn(page: Page, { scenario = "cloud-email-sign-in", lang = "en" }: { scenario?: string; lang?: string } = {}): Promise<void> {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=${lang}&chrome=0`);
  await expect(page.getByTestId("auth-email")).toBeVisible();
}

/** Open a link in this very tab, as a click on one in a mail does where the page is open already. */
async function openLink(page: Page, what: string): Promise<void> {
  await page.evaluate((token) => {
    if (location.pathname !== "/signin") history.pushState(null, "", "/signin");
    location.hash = `#t=${token}`;
  }, `v1.preview-${what}.1.sample`);
}

async function toAskForLink(page: Page): Promise<void> {
  await page.getByTestId("signin-help-toggle").click();
  await page.getByTestId("signin-by-link").click();
}

/** The page's calls for a link, in order, a repeated one once: the preview runs React's development build, which starts an effect twice. (The mock hub answers in the page, so they are read there.) */
async function callsFor(page: Page): Promise<() => Promise<string[]>> {
  await page.addInitScript(() => {
    const w = window as unknown as { __asked: string[] };
    w.__asked = [];
    let real = window.fetch;
    // The preview puts its own `fetch` in place as it starts: what it puts is what is counted.
    Object.defineProperty(window, "fetch", {
      configurable: true,
      get: () => (input: RequestInfo | URL, init?: RequestInit) => {
        w.__asked.push(`${init?.method ?? (input instanceof Request ? input.method : "GET")} ${input instanceof Request ? input.url : String(input)}`);
        return real(input, init);
      },
      set: (next: typeof fetch) => {
        real = next;
      },
    });
  });
  return async () =>
    (await page.evaluate(() => (window as unknown as { __asked: string[] }).__asked))
      .map((line) => line.split(" ") as [string, string])
      .filter(([method, url]) => method === "POST" && WAY_IN.test(url))
      .map(([, url]) => new URL(url).pathname)
      .filter((path, i, all) => path !== all[i - 1] || path.endsWith("/redeem"));
}

test("a forgotten password: five steps from the sign-in page to the page that waits to be let in", async ({ page }) => {
  const calls = await callsFor(page);
  await openSignIn(page);
  await page.getByTestId("auth-email").fill("alex@example.test");
  let steps = 0;
  const click = async (testId: string) => {
    steps++;
    await page.getByTestId(testId).click();
  };

  await click("signin-help-toggle");
  await expect(page.getByTestId("signin-help-body")).toContainText("Signing in alone does not open your sessions in a new browser");
  await click("signin-by-link");
  // What was typed on the sign-in form is here already.
  await expect(page.getByTestId("link-email")).toHaveValue("alex@example.test");
  await click("link-send");
  await expect(page.getByRole("heading", { name: "check your e-mail" })).toBeFocused();
  await expect(page.getByTestId("link-sent")).toContainText("If this address has a Droppen account, a link is on its way.");
  await expect(page.getByTestId("link-again")).toBeDisabled();

  steps++; // the link in the mail
  await openLink(page, "ok");
  await expect(page.getByRole("heading", { name: "sign in to this account?" })).toBeFocused();
  await expect(page.getByTestId("link-address")).toHaveText("alex@example.test");
  await expect(page.getByTestId("link-window")).toContainText("it cannot show your sessions yet");
  expect(await page.evaluate(() => location.href)).not.toContain("preview-ok");
  expect(await calls()).toEqual(["/v1/login/email", "/v1/login/email/look"]);

  steps++;
  await page.getByTestId("link-sign-in").dblclick();
  await expect(page.getByTestId("pairing-neither")).toBeVisible();
  await expect(page.getByTestId("pairing-neither")).toContainText("No other browser or phone, and no recovery words?");
  expect(await calls()).toEqual(["/v1/login/email", "/v1/login/email/look", "/v1/login/email/redeem"]);
  expect(steps).toBe(5);
});

test("a hub that sends no links: the page says what it always said, and names none", async ({ page }) => {
  await openSignIn(page, { scenario: "cloud-sign-in" });
  await page.getByTestId("signin-help-toggle").click();
  await expect(page.getByTestId("signin-help-body")).toContainText("Droppen cannot reset it by e-mail yet. A device where you are already signed in keeps working. If you also have a passkey, sign in with that.");
  await expect(page.getByTestId("signin-by-link")).toHaveCount(0);
  await expect(page.getByTestId("signin-help")).not.toContainText("link");
});

test("a link pasted here is looked at like any other; what is not one says so, and is gone from the field", async ({ page }) => {
  const calls = await callsFor(page);
  await openSignIn(page);
  await toAskForLink(page);
  await page.getByTestId("link-email").fill("alex@example.test");
  await page.getByTestId("link-send").click();
  const field = page.getByTestId("link-paste");
  await field.fill("https://example.test/signin");
  await page.getByTestId("link-paste-go").click();
  await expect(page.getByTestId("link-paste-form")).toContainText("That is not the link from the e-mail");
  await expect(field).toHaveValue("");
  await field.fill("https://example.test/signin#t=v1.preview-ok.1.sample");
  await field.press("Enter");
  await expect(page.getByTestId("link-address")).toHaveText("alex@example.test");
  expect(await calls()).toEqual(["/v1/login/email", "/v1/login/email/look"]);
});

test("links that lead nowhere say why, and the way on", async ({ page }) => {
  await openSignIn(page);
  await openLink(page, "expired");
  await expect(page.getByRole("heading", { name: "this link does not work any more" })).toBeVisible();
  await expect(page.getByTestId("link-invalid")).toBeVisible();

  await openLink(page, "rate");
  await expect(page.getByText("Too many tries from this network. Try again in 57 min.")).toBeVisible();
  await expect(page.getByTestId("link-retry")).toBeDisabled();

  await openLink(page, "human");
  await expect(page.getByTestId("link-human")).toContainText("Sign in another way.");

  // Used, and its one browser added before the answer came.
  await openLink(page, "added");
  await page.getByTestId("link-sign-in").click();
  await expect(page.getByTestId("link-used")).toContainText("the connection dropped before it finished");
  await page.getByTestId("link-ask-again").click();
  await expect(page.getByTestId("link-email")).toBeVisible();
});

test("the account hears of it: what happened, and its devices to look at", async ({ page }) => {
  await page.goto("/?scenario=cloud-email-sign-in-used&route=%2Faccount&theme=light&lang=en&chrome=0");
  const notice = page.locator('[data-kind="email_link_used"]');
  await expect(notice).toContainText("Someone signed in to your account with a link sent to your e-mail");
  await expect(notice).toContainText("secure your mailbox");
  await notice.getByTestId("sign-in-change-devices").click();
  await expect(page.getByRole("heading", { name: "my devices" })).toBeVisible();
});

test("on a phone, in four languages: every way on is 44px high, and nothing is cut or wider than the page", async ({ browser, baseURL }) => {
  test.setTimeout(120_000);
  const { defaultBrowserType: _, ...iphone } = devices["iPhone 13"];
  const context = await browser.newContext({ ...iphone, viewport: { width: 360, height: 740 }, baseURL });
  const page = await context.newPage();
  const fits = async (at: string) => {
    const main = page.locator("main, [data-testid=root], body").first();
    const found = await main.evaluate(() => {
      const shown = (el: Element) => (el as HTMLElement).checkVisibility() && el.getBoundingClientRect().width > 0;
      const own = [...document.querySelectorAll<HTMLElement>('[data-testid^="link-"], [data-testid="signin-by-link"], [data-testid="signin-help-toggle"], [data-testid="pairing-neither"] summary')].filter(shown);
      return {
        low: own.filter((el) => el.matches("button, input, summary") && el.getBoundingClientRect().height < 44).map((el) => `${el.dataset.testid ?? el.textContent} ${el.getBoundingClientRect().height}`),
        cut: own.filter((el) => el.matches("button, summary") && el.scrollWidth > el.clientWidth + 1).map((el) => el.dataset.testid ?? el.textContent),
        over: document.documentElement.scrollWidth - innerWidth,
      };
    });
    expect(found, at).toEqual({ low: [], cut: [], over: 0 });
  };
  try {
    for (const lang of LANGS) {
      await openSignIn(page, { lang });
      await page.getByTestId("signin-help-toggle").click();
      await fits(`${lang}: the way in`);
      await page.getByTestId("signin-by-link").click();
      await fits(`${lang}: asking`);
      await page.getByTestId("link-email").fill("a-rather-long-address-somebody-has@a-long-domain.example.test");
      await page.getByTestId("link-send").click();
      await expect(page.getByTestId("link-sent")).toBeVisible();
      await fits(`${lang}: sent`);
      await openLink(page, "expired");
      await expect(page.getByTestId("link-invalid")).toBeVisible();
      await fits(`${lang}: a link that ran out`);
      await openLink(page, "ok");
      await expect(page.getByTestId("link-sign-in")).toBeVisible();
      await fits(`${lang}: opened`);
      await page.getByTestId("link-sign-in").click();
      await expect(page.getByTestId("pairing-neither")).toBeVisible();
      await page.getByTestId("pairing-neither").locator("summary").click();
      await fits(`${lang}: waiting`);
    }
  } finally {
    await context.close();
  }
});
