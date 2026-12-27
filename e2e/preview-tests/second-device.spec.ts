import { type Browser, type BrowserContext, devices, expect, type Page, test } from "@playwright/test";

/**
 * An account made with a passkey, on the computer it was made on, and a phone
 * the passkey does not reach: from the computer's "next step" to the phone
 * signed in and let in. Two pages, one mock hub — the computer's, which the
 * phone's requests are carried to — and the real app on both: the account's
 * chain, the 8-digit code's exchange and the keys handed over are the ones a
 * person's devices do.
 */

const PASSWORD = "synthetic battery staple";

type HubCall = { url: string; method: string; headers: [string, string][]; body: string | null };
type HubAnswer = { status: number; headers: [string, string][]; body: string | null };

/** The computer's browser holds the account's passkey and answers with it; the phone's has none, and its prompt is closed. */
function fakePasskeys(holdsOne: boolean): void {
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

async function openComputer(browser: Browser, baseURL: string): Promise<{ context: BrowserContext; page: Page }> {
  // Named in full: a context made here starts from the project's own, which may be a phone's.
  const { defaultBrowserType: _, ...desktop } = devices[browser.browserType().name() === "webkit" ? "Desktop Safari" : "Desktop Chrome"];
  const context = await browser.newContext({ ...desktop, viewport: { width: 1280, height: 900 }, isMobile: false, hasTouch: false, locale: "en-US", baseURL });
  const page = await context.newPage();
  await page.addInitScript(fakePasskeys, true);
  await page.goto("/?scenario=cloud-link-done&theme=light&lang=en&chrome=0");
  return { context, page };
}

async function openPhone(browser: Browser, baseURL: string, computer: Page): Promise<{ context: BrowserContext; page: Page }> {
  const { defaultBrowserType: _, ...iphone } = devices["iPhone 13"];
  const context = await browser.newContext({ ...iphone, locale: "en-US", baseURL });
  const page = await context.newPage();
  await page.addInitScript(fakePasskeys, false);
  await page.exposeFunction("__previewSharedHub", (call: HubCall) =>
    computer.evaluate((c) => (window as unknown as { __previewHub: (call: HubCall) => Promise<HubAnswer> }).__previewHub(c), call),
  );
  await page.goto("/?scenario=cloud-sign-in&theme=light&lang=en&chrome=0");
  return { context, page };
}

/** The fingerprint a pairing page shows, to compare with the other device's. */
async function fingerprintOn(page: Page): Promise<string> {
  const text = await page.locator("body").innerText();
  const found = /\b[A-Z2-7]{4}(?:-[A-Z2-7]{4})+\b/.exec(text)?.[0];
  expect(found, "a fingerprint to compare").toBeTruthy();
  return found!;
}

test("an account with a passkey alone: from the computer's next step to the phone signed in", async ({ browser, baseURL }) => {
  const { context: atDesk, page: computer } = await openComputer(browser, baseURL!);
  const { context: inHand, page: phone } = await openPhone(browser, baseURL!, computer);
  try {
    // The phone first, as a person tries it: its passkey is not here, and no password works. It says where to go.
    await phone.getByTestId("passkey-signin").click();
    await expect(phone.getByTestId("signin-next")).toContainText("A passkey may be on another device only.");
    await phone.getByTestId("signin-next-help").click();
    await expect(phone.getByTestId("signin-help-body")).toContainText("open my devices → my account and set a password");
    await phone.getByTestId("use-password").click();
    await phone.getByTestId("auth-email").fill("alex@example.test");
    await phone.getByTestId("auth-password").fill(PASSWORD);
    await phone.getByTestId("password-submit").click();
    await expect(phone.getByText("wrong e-mail or password")).toBeVisible();

    // The computer's "next step": a password for the phone comes first.
    await expect(computer.getByTestId("link-next-step")).toBeVisible();
    await computer.getByTestId("password-offer-set").click();
    await expect(computer.getByTestId("password-for-device")).toContainText("sign in with on your phone");
    await computer.getByTestId("password-form").locator('input[type="password"]').fill(PASSWORD);
    await computer.getByTestId("password-form").locator('button[type="submit"]').click();

    // On to adding the phone, on the code: this one has a keyboard.
    await expect(computer.getByTestId("add-browser-section")).toBeVisible();
    await expect(computer.getByTestId("add-device-pairing")).toHaveAttribute("data-mode", "code");
    await expect(computer.getByTestId("password-offer")).toHaveCount(0);

    // The same words on the phone sign in now, and it shows its 8-digit code first.
    await phone.getByTestId("password-submit").click();
    const shown = phone.getByTestId("pairing-code");
    await expect(shown).toBeVisible();
    const code = ((await shown.textContent()) ?? "").replace(/\D/g, "");
    expect(code).toMatch(/^\d{8}$/);
    const fingerprint = await fingerprintOn(phone);

    // The computer heard of it, says it is not in yet, and its notice leads to that code.
    const notice = computer.getByTestId("registered-devices");
    await expect(notice).toContainText("It can read nothing until you add it.");
    await notice.getByTestId("registered-add").click();
    const field = computer.getByTestId("add-device-pairing").locator('input[inputmode="numeric"]');
    await expect(field).toBeFocused();
    await field.fill(code);
    await field.press("Enter");

    // Both show the same fingerprint; the person says so, and the phone is in.
    const confirm = computer.getByRole("button", { name: "the fingerprints match: add it" });
    await expect(confirm).toBeVisible();
    expect(await fingerprintOn(computer)).toBe(fingerprint);
    await confirm.click();
    await expect(phone.getByText("This browser is now a device of the account, with its keys.")).toBeVisible({ timeout: 20_000 });
    await phone.getByRole("button", { name: "continue" }).click();
    await expect(phone.getByRole("heading", { name: "my devices" })).toBeVisible({ timeout: 20_000 });
    await expect(phone.getByText("3 devices", { exact: true })).toBeVisible();
    // In, so there is nothing left to say of it on the computer, nor of a password to set.
    await expect(computer.getByText("added d-preview-1")).toBeVisible();
    await expect(computer.getByTestId("registered-devices")).toHaveCount(0);
    await computer.getByRole("button", { name: "done" }).click();
    await expect(computer.getByTestId("password-hint")).toHaveCount(0);
  } finally {
    await inHand.close();
    await atDesk.close();
  }
});

/** On the phone: its e-mail and `password`, up to the 8-digit code it shows. */
async function signInOnPhone(phone: Page, password: string): Promise<string> {
  await phone.getByTestId("use-password").click();
  await phone.getByTestId("auth-email").fill("alex@example.test");
  await phone.getByTestId("auth-password").fill(password);
  await phone.getByTestId("password-submit").click();
  const shown = phone.getByTestId("pairing-code");
  await expect(shown).toBeVisible();
  return ((await shown.textContent()) ?? "").replace(/\D/g, "");
}

test("the password changed while a phone waits to be added: the computer says so first, the phone says what happened, and signs in again", async ({ browser, baseURL }) => {
  const { context: atDesk, page: computer } = await openComputer(browser, baseURL!);
  const { context: inHand, page: phone } = await openPhone(browser, baseURL!, computer);
  const change = async (password: string) => {
    await computer.getByTestId("password-form").locator('input[autocomplete="new-password"]').fill(password);
    await computer.getByTestId("password-form").locator('button[type="submit"]').click();
  };
  try {
    await computer.getByTestId("password-offer-set").click();
    await expect(computer.getByTestId("password-form")).toBeVisible();
    await expect(computer.getByTestId("password-waiting")).toHaveCount(0);
    await change(PASSWORD);
    await expect(computer.getByTestId("add-browser-section")).toBeVisible();
    const first = await signInOnPhone(phone, PASSWORD);
    await expect(computer.getByTestId("registered-d-preview-1")).toBeVisible();

    // Back to the password on the computer: it names the phone that waits, before anything is sent.
    await computer.getByTestId("my-devices-account").click();
    await computer.getByTestId("password-edit").click();
    await expect(computer.getByTestId("password-waiting")).toContainText("Devices still waiting to be added (d-preview-1) are signed out");
    await expect(phone.getByTestId("pairing-code")).toBeVisible();
    await change(`${PASSWORD} two`);

    // The phone, on its own: signed out, why, and the way on. The computer has nothing left to add.
    await expect(phone.getByTestId("device-refused")).toHaveText("signed out before it was added to the account");
    await expect(phone.getByTestId("refused-why")).toContainText("Sign in again here, with the new password if there is one");
    await expect(phone.getByRole("button", { name: "sign in again" })).toBeVisible();
    await computer.getByTestId("account-back").click();
    await expect(computer.getByRole("heading", { name: "my devices" })).toBeVisible();
    await expect(computer.getByTestId("registered-devices")).toHaveCount(0);

    // Signed in again with the new one, it waits as before, with a new code. (A page of the preview keeps nothing over a reload: a new device to the hub.)
    await phone.goto("/?scenario=cloud-sign-in&theme=light&lang=en&chrome=0");
    const second = await signInOnPhone(phone, `${PASSWORD} two`);
    expect(second).toMatch(/^\d{8}$/);
    expect(second).not.toBe(first);
    await expect(computer.getByTestId("registered-d-preview-2")).toBeVisible();
  } finally {
    await inHand.close();
    await atDesk.close();
  }
});

test("a tablet, or a phone on its side: the one-time code first and narrow, the App's steps wide, one rule between them", async ({ browser, baseURL }) => {
  const { defaultBrowserType: _, ...ipad } = devices["iPad Mini"];
  const context = await browser.newContext({ ...ipad, locale: "en-US", baseURL });
  const page = await context.newPage();
  try {
    for (const viewport of [{ width: 768, height: 1024 }, { width: 1024, height: 768 }, { width: 844, height: 390 }]) {
      await page.setViewportSize(viewport);
      await page.goto("/?scenario=cloud-devices&theme=light&lang=en&chrome=0");
      await page.getByRole("button", { name: "add a device", exact: true }).first().click();
      await page.getByTestId("add-computer").click();
      const [code, app] = await Promise.all(["add-way-code", "add-way-app"].map((id) => page.getByTestId(id).evaluate((e) => ({ x: e.getBoundingClientRect().x, y: e.getBoundingClientRect().y, width: e.getBoundingClientRect().width, rule: getComputedStyle(e).borderLeftWidth, above: getComputedStyle(e).borderTopWidth }))));
      const at = `${viewport.width}x${viewport.height}`;
      expect(code!.x + code!.width, at).toBeCloseTo(app!.x, 0);
      expect(code!.y, at).toBeCloseTo(app!.y, 0);
      expect(app!.width / code!.width, at).toBeCloseTo(1.5, 1);
      expect([code!.rule, app!.rule, code!.above, app!.above], at).toEqual(["0px", "1px", "0px", "0px"]);
    }
  } finally {
    await context.close();
  }
});

test("on a phone, the way the sign-in page gives is what is there: its two icons in the top bar, then the account by name", async ({ browser, baseURL }) => {
  const { defaultBrowserType: _, ...iphone } = devices["iPhone 13"];
  const context = await browser.newContext({ ...iphone, viewport: { width: 360, height: 740 }, locale: "en-US", baseURL });
  const page = await context.newPage();
  const drawn = (el: Element) => [...el.querySelectorAll("svg")].map((svg) => svg.innerHTML);
  try {
    for (const { lang, devicesName, accountName } of [
      { lang: "en", devicesName: "my devices", accountName: "my account" },
      { lang: "ja", devicesName: "マイデバイス", accountName: "マイアカウント" },
    ]) {
      await page.goto(`/?scenario=cloud-sign-in&theme=light&lang=${lang}&chrome=0`);
      await page.getByTestId("signin-help-toggle").click();
      const [devicesIcon, accountIcon] = await page.getByTestId("signin-help-body").evaluate(drawn);

      await page.goto(`/?scenario=cloud-second-computer&theme=light&lang=${lang}&chrome=0`);
      const toDevices = page.getByRole("button", { name: devicesName, exact: true });
      expect(await toDevices.evaluate(drawn)).toEqual([devicesIcon]);
      expect(await page.getByRole("button", { name: accountName, exact: true }).evaluate(drawn)).toEqual([accountIcon]);
      await toDevices.click();

      // The page's own bar has the way back, the account by name and signing out: all whole, on one line.
      const toAccount = page.getByTestId("my-devices-account");
      await expect(page.getByTestId("my-devices-back")).toBeVisible();
      await expect(toAccount).toHaveText(accountName, { useInnerText: true });
      expect(await toAccount.evaluate(drawn)).toEqual([accountIcon]);
      for (const width of [320, 360, 390]) {
        await page.setViewportSize({ width, height: 740 });
        const bar = await page.locator("header").first().evaluate((header) => {
          const buttons = [...header.querySelectorAll("button")].map((b) => ({ box: b.getBoundingClientRect(), cut: b.scrollWidth > b.clientWidth }));
          return { right: Math.max(...buttons.map((b) => b.box.right)), tallest: Math.max(...buttons.map((b) => b.box.height)), cut: buttons.some((b) => b.cut), over: document.documentElement.scrollWidth > innerWidth };
        });
        expect(bar.right, `${lang} ${width}`).toBeLessThanOrEqual(width);
        expect({ ...bar, right: 0 }, `${lang} ${width}`).toEqual({ right: 0, tallest: 28, cut: false, over: false });
      }
      await toAccount.click();
      await expect(page.getByTestId("account-title")).toHaveText(accountName);
    }
  } finally {
    await context.close();
  }
});

test("the way to set that password from a window of its own: the account's page opens on its form, once", async ({ page }) => {
  await page.addInitScript(fakePasskeys, true);
  await page.goto("/?scenario=cloud-passkey-only&route=%2Faccount%3Fset%3Dpassword&theme=light&lang=en&chrome=0");
  await expect(page.getByTestId("password-form").locator('input[type="password"]')).toBeFocused();
  // Put away once taken: this address again, or Back, opens no form.
  await expect.poll(() => page.evaluate(() => location.pathname + location.search)).toBe("/account");
});
