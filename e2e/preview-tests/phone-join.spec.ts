import { createHmac } from "node:crypto";
import { createRequire } from "node:module";
import { type Browser, expect, type Page, test } from "@playwright/test";
import { type HubCall, type Net, network, openComputer, openPhone } from "./two-devices";

/**
 * A device of the account shows a QR code, a phone's camera opens it, and the
 * phone is in the account with nothing typed on it. Two pages, one mock hub
 * (`two-devices.ts`), the real app on both. The code is read off the
 * computer's screen as a camera reads it, and opened as a camera opens it: its
 * link's path and what follows the `#`, on this preview.
 */

const jsQR = createRequire(new URL("../../web/package.json", import.meta.url))("jsqr") as (data: Uint8ClampedArray, width: number, height: number) => { data: string } | null;

type JoinCodes = { mode: "on" | "off" | "absent"; expire(): void; voidAll(): void };

/** What the hub does by itself, done now. */
const hub = (computer: Page, does: "expire" | "voidAll" | "off") =>
  computer.evaluate((what) => {
    const codes = (window as unknown as { __previewJoinCodes: JoinCodes }).__previewJoinCodes;
    if (what === "off") codes.mode = "off";
    else codes[what]();
  }, does);

/** The link in the QR code `page` shows, read from its pixels. */
async function scan(page: Page): Promise<URL> {
  const qr = page.getByTestId("phone-join-qr");
  await expect(qr).toBeVisible();
  const { data, size } = await qr.evaluate(async (el) => {
    const svg = el instanceof SVGElement ? el : el.querySelector("svg")!;
    const image = new Image();
    image.src = `data:image/svg+xml,${encodeURIComponent(new XMLSerializer().serializeToString(svg))}`;
    await image.decode();
    const canvas = Object.assign(document.createElement("canvas"), { width: 600, height: 600 });
    const drawn = canvas.getContext("2d")!;
    drawn.fillStyle = "#fff";
    drawn.fillRect(0, 0, 600, 600);
    drawn.drawImage(image, 0, 0, 600, 600);
    return { data: [...drawn.getImageData(0, 0, 600, 600).data], size: 600 };
  });
  const read = jsQR(new Uint8ClampedArray(data), size, size);
  expect(read, "a QR code a camera can read").not.toBeNull();
  return new URL(read!.data);
}

/** Where a phone's camera takes `link`, on this preview. */
const opened = (link: URL, lang = "en") => `${link.pathname}?scenario=cloud-sign-in&theme=light&lang=${lang}&chrome=0${link.hash}`;

const step = (phone: Page, name: string) => expect(phone.getByTestId("join-page")).toHaveAttribute("data-step", name, { timeout: 20_000 });
const card = (computer: Page, state: string) => expect(computer.getByTestId("phone-join")).toHaveAttribute("data-state", state, { timeout: 20_000 });
/** The check code `page` shows, to compare with the other device's. */
async function checkCode(page: Page): Promise<string> {
  const shown = page.getByTestId("join-check-code");
  await expect(shown).toBeVisible();
  const code = await shown.getAttribute("data-code");
  expect(code).toMatch(/^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/);
  return code!;
}

/** The phone is in the app, on a device's sessions. */
async function inSessions(phone: Page): Promise<void> {
  await expect(phone.getByPlaceholder("filter title / path…")).toBeVisible({ timeout: 20_000 });
  expect(new URL(phone.url()).pathname).toBe("/sessions");
}

/** The bytes of the secret in a join link, whose last 26 characters are its base32. */
function secretOf(link: URL): { text: string; bytes: Buffer } {
  const text = link.hash.split("-").at(-1)!;
  let bits = "";
  for (const c of text) bits += "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(c).toString(2).padStart(5, "0");
  return { text, bytes: Buffer.from(Array.from({ length: 16 }, (_, i) => Number.parseInt(bits.slice(i * 8, i * 8 + 8), 2))) };
}

/** Both pages, the code scanned and the phone on it, its person asked. */
async function scanned(browser: Browser, baseURL: string, calls: HubCall[] = [], more: { net?: Net; clock?: boolean } = {}) {
  const desk = await openComputer(browser, baseURL, { clock: more.clock });
  await desk.page.getByTestId("phone-join-start").click();
  const link = await scan(desk.page);
  const hand = await openPhone(browser, baseURL, desk.page, { at: opened(link), calls, ...more });
  await step(hand.page, "ask");
  return { computer: desk.page, phone: hand.page, link, close: async () => (await hand.context.close(), await desk.context.close()) };
}

test("from the computer's next step to the phone in the app: three clicks, nothing typed, and the secret nowhere", async ({ browser, baseURL }) => {
  const calls: HubCall[] = [];
  const started = Date.now();
  const { computer, phone, link, close } = await scanned(browser, baseURL!, calls);
  try {
    expect(link.origin).toBe(new URL(baseURL!).origin);
    expect(link.pathname).toBe("/join");
    expect(link.search).toBe("");
    expect(link.hash).toMatch(/^#J1-[A-Z2-7]{26}-[A-Z2-7]{26}$/);

    // Whose account, before anything is used: the hub was asked about the code and nothing more.
    await expect(phone.getByRole("heading", { name: "Add this phone to alex@example.test's Droppen account?" })).toBeVisible();
    expect(calls.map((c) => `${c.method} ${new URL(c.url).pathname}`)).toEqual(["POST /v1/join-codes/look"]);
    await card(computer, "waiting");
    await phone.getByTestId("join-go").click();

    // The same check code on both; "they match" is not to be clicked by accident.
    await step(phone, "check");
    await card(computer, "confirm");
    const match = computer.getByTestId("phone-join-match");
    expect(await checkCode(computer)).toBe(await checkCode(phone));
    expect(await computer.evaluate(() => document.activeElement?.getAttribute("data-testid") ?? null)).not.toBe("phone-join-match");
    await expect(match).not.toHaveAttribute("aria-disabled", "true");
    // Not said twice: the computer that asks here has no notice of a new device besides.
    await expect(computer.getByTestId("registered-devices")).toHaveCount(0);
    await match.click();

    await card(computer, "added");
    await expect(computer.getByTestId("phone-join")).toHaveAttribute("data-phone", "in", { timeout: 20_000 });
    // In: the app, by itself, on the sessions of the account's one device that runs AI. (No device of the preview answers the phone's page: none are listed.)
    await inSessions(phone);
    const seconds = (Date.now() - started) / 1000;
    test.info().annotations.push({ type: "from the page to the phone in", description: `${seconds.toFixed(1)} s, 3 clicks` });
    console.log(`the whole way: ${seconds.toFixed(1)} s, 3 clicks, nothing typed`);
    expect(seconds).toBeLessThan(60);
    await phone.getByRole("button", { name: "my devices" }).click();
    await expect(phone.getByText("3 devices", { exact: true })).toBeVisible();
    await expect(computer.getByTestId("registered-devices")).toHaveCount(0);

    // The hub was given what is made of the secret, and never the secret; nor is it anywhere on the phone.
    const { text, bytes } = secretOf(link);
    const token = createHmac("sha256", bytes).update("rh/v1 join-token").digest("hex").slice(0, 32);
    const sent = JSON.stringify(calls);
    expect(sent).toContain(token);
    const kept = await phone.evaluate(() => JSON.stringify([location.href, history.state, { ...localStorage }, { ...sessionStorage }, document.documentElement.outerHTML]));
    for (const secret of [text, bytes.toString("hex"), bytes.toString("base64").replace(/=+$/, "")]) {
      expect(sent).not.toContain(secret);
      expect(kept).not.toContain(secret);
    }
  } finally {
    await close();
  }
});

test("the address keeps nothing of the code: a reload says to scan again, and Back does not bring it", async ({ browser, baseURL }) => {
  const { phone, link, close } = await scanned(browser, baseURL!);
  try {
    expect(await phone.evaluate(() => location.href)).not.toContain(secretOf(link).text);
    await phone.reload();
    // The preview goes by its own address here, the scenario's page: opened as the phone's tab would be, at /join alone.
    await phone.goto(opened(new URL("/join", link)));
    await step(phone, "noCode");
    await phone.goBack();
    expect(await phone.evaluate(() => location.href)).not.toContain("J1-");
    // It was not used by any of that.
    await phone.goto(opened(link));
    await step(phone, "ask");
  } finally {
    await close();
  }
});

test("the phone waits, and says how to go on with a new code; one scanned into the same tab lets it in, and Back goes to no join page", async ({ browser, baseURL }) => {
  const { computer, phone, close } = await scanned(browser, baseURL!);
  try {
    await phone.getByTestId("join-go").click();
    await step(phone, "check");
    await expect(phone.getByText("Nothing there any more? Show a new code on that device and scan it.")).toBeVisible();
    // Another code is made, which ends the first.
    await hub(computer, "voidAll");
    await computer.getByTestId("phone-join-again").click();
    const next = await scan(computer);
    await phone.evaluate((hash) => void (location.hash = hash), next.hash);
    await step(phone, "ask");
    expect(phone.url()).not.toContain("J1-");
    await phone.getByTestId("join-go").click();
    await computer.getByTestId("phone-join-match").click();
    await inSessions(phone);
    // (The page the first code opened is in this tab's history still.)
    await phone.goBack();
    await inSessions(phone);
    await expect(phone.getByTestId("join-page")).toHaveCount(0);
  } finally {
    await close();
  }
});

test("not mine: one click turns it away, the phone says it was stopped, and the account is as it was", async ({ browser, baseURL }) => {
  const { computer, phone, close } = await scanned(browser, baseURL!);
  try {
    await phone.getByTestId("join-go").click();
    await card(computer, "confirm");
    await computer.getByTestId("phone-join-not-mine").click();
    await card(computer, "rejected");
    await expect(computer.getByTestId("phone-join")).toContainText("Nothing was added.");
    await step(phone, "cancelled");
    await expect(computer.getByTestId("registered-devices")).toHaveCount(0);

    // Another try, in place.
    await computer.getByTestId("phone-join-again").click();
    await card(computer, "waiting");
    await phone.goto(opened(await scan(computer)));
    await phone.getByTestId("join-go").click();
    await computer.getByTestId("phone-join-match").click();
    await card(computer, "added");
  } finally {
    await close();
  }
});

/** Both pages up to the codes compared, the phone's network gone since, and `ms` gone by on its clock in one go, as for one that sleeps. */
async function gone(browser: Browser, baseURL: string, ms: number) {
  const net: Net = { down: false };
  const n = await scanned(browser, baseURL, [], { net, clock: true });
  const { computer, phone } = n;
  await phone.getByTestId("join-go").click();
  await card(computer, "confirm");
  const code = await checkCode(phone);
  expect(await checkCode(computer)).toBe(code);
  await network(phone, net, false);
  const away = phone.getByTestId("join-away");
  await expect(away).toHaveText("This phone is offline. Keep this page open: it goes on as soon as it is back.", { timeout: 20_000 });
  await phone.clock.fastForward(ms);
  await phone.clock.runFor(10_000);
  await step(phone, "check");
  await expect(away).toBeVisible();
  expect(await checkCode(phone)).toBe(code);
  return { ...n, net, away };
}

test("the phone is locked for minutes while the codes are compared, and “they match” is said meanwhile: not said to be in; back, it goes in by itself", async ({ browser, baseURL }) => {
  const { computer, phone, net, away, close } = await gone(browser, baseURL!, 216_000);
  try {
    await computer.getByTestId("phone-join-match").click();
    await card(computer, "added");
    const added = computer.getByTestId("phone-join");
    await expect(added).toHaveAttribute("data-phone", "coming");
    await expect(computer.getByRole("heading", { name: "Added. Waiting for your phone." })).toBeVisible();
    await expect(added).not.toContainText("Your phone is in");
    await expect(away).toBeVisible();

    await network(phone, net, true);
    await inSessions(phone);
    await expect(added).toHaveAttribute("data-phone", "in", { timeout: 20_000 });
    await expect(computer.getByRole("heading", { name: "Your phone is in." })).toBeVisible();
  } finally {
    await close();
  }
});

test("back before it is answered, the phone goes on from where it was; “not mine”, said while it was away, it hears of then", async ({ browser, baseURL }) => {
  const { computer, phone, net, away, close } = await gone(browser, baseURL!, 70_000);
  try {
    await network(phone, net, true);
    await expect(away).toHaveCount(0);
    await expect(phone.getByText("Keep this page open. It goes on by itself.")).toBeVisible();
    await step(phone, "check");

    await network(phone, net, false);
    await expect(away).toBeVisible({ timeout: 20_000 });
    await computer.getByTestId("phone-join-not-mine").click();
    await card(computer, "rejected");
    await step(phone, "check");
    await network(phone, net, true);
    await step(phone, "cancelled");
  } finally {
    await close();
  }
});

test("a phone that was closed while it was away: added, and never said to be in; after a minute, what to do about it", async ({ browser, baseURL }) => {
  const { computer, phone, close } = await gone(browser, baseURL!, 30_000);
  try {
    await phone.close();
    await computer.getByTestId("phone-join-match").click();
    await card(computer, "added");
    await computer.clock.runFor(65_000);
    const added = computer.getByTestId("phone-join");
    await expect(added).toHaveAttribute("data-phone", "late");
    await expect(computer.getByRole("heading", { name: "Added, but your phone has not come in yet." })).toBeVisible();
    // To where it can be removed; and a code can be shown again from there.
    await computer.getByTestId("phone-join-remove").click();
    await expect(computer.getByText(/^3 devices/)).toBeVisible();
    await expect(computer.getByTestId("phone-join-open")).toBeVisible();
  } finally {
    await close();
  }
});

test("a code that ran out, and one that was replaced: each says so, and makes another in place", async ({ browser, baseURL }) => {
  const { computer, phone, link, close } = await scanned(browser, baseURL!);
  try {
    await hub(computer, "expire");
    await expect(computer.getByRole("heading", { name: "This code ran out." })).toBeVisible();
    await phone.getByTestId("join-go").click();
    await step(phone, "invalid");
    await computer.getByTestId("phone-join-again").click();
    const next = await scan(computer);
    expect(next.hash).not.toBe(link.hash);
    await hub(computer, "voidAll");
    await expect(computer.getByRole("heading", { name: "This code was replaced." })).toBeVisible();
    await expect(computer.getByTestId("phone-join-again")).toBeVisible();
  } finally {
    await close();
  }
});

test("a code whose account is not the one the hub answers with: the phone says to stop, and is not in", async ({ browser, baseURL }) => {
  const { computer, phone, link, close } = await scanned(browser, baseURL!);
  try {
    const [, account, secret] = link.hash.split("-");
    const other = `${account!.startsWith("A") ? "B" : "A"}${account!.slice(1)}`;
    const forged = new URL(link);
    forged.hash = `J1-${other}-${secret}`;
    await phone.goto(opened(forged));
    await phone.getByTestId("join-go").click();
    await step(phone, "mismatch");
    await expect(phone.getByRole("heading", { name: "Do not continue." })).toBeVisible();
    await expect(phone.getByTestId("join-tell-us")).toHaveAttribute("href", "mailto:security@droppen.app");
    await expect(computer.getByTestId("phone-join")).not.toHaveAttribute("data-state", "added");
  } finally {
    await close();
  }
});

test("switched off with a code out: the computer goes to the 8-digit code and says why, the phone to its sign-in", async ({ browser, baseURL }) => {
  const { computer, phone, close } = await scanned(browser, baseURL!);
  try {
    await hub(computer, "off");
    await expect(computer.getByTestId("phone-join-off")).toBeVisible({ timeout: 20_000 });
    await phone.getByTestId("join-go").click();
    await step(phone, "off");
    await phone.getByTestId("join-use-code").click();
    await expect(phone.getByTestId("passkey-signin")).toBeVisible();
  } finally {
    await close();
  }
});

test("a phone may show the code too, for another; and there is the 8-digit code for one without a camera", async ({ browser, baseURL }) => {
  const desk = await openComputer(browser, baseURL!);
  const hand = await openPhone(browser, baseURL!, desk.page, { at: "/?scenario=cloud-passkey-only&theme=light&lang=en&chrome=0" });
  try {
    await hand.page.getByTestId("phone-join-open").click();
    await expect(hand.page.getByRole("heading", { name: "Scan this with the other phone's camera" })).toBeVisible();
    await scan(hand.page);
    // Opened from further down the page: all of it on the screen.
    await expect(hand.page.getByTestId("phone-join-qr")).toBeInViewport({ ratio: 1 });
    await hand.page.getByTestId("phone-join-code").click();
    await expect(hand.page.getByTestId("add-browser-section")).toBeVisible();
  } finally {
    await hand.context.close();
    await desk.context.close();
  }
});

test("opened inside another app: it says to use the phone's own browser, has used nothing, and can still go on", async ({ browser, baseURL }) => {
  const desk = await openComputer(browser, baseURL!);
  await desk.page.getByTestId("phone-join-start").click();
  const calls: HubCall[] = [];
  const userAgent = "Mozilla/5.0 (iPhone; CPU iPhone OS 26_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/23B85 Instagram 400.0.0.0.0";
  const hand = await openPhone(browser, baseURL!, desk.page, { at: opened(await scan(desk.page)), calls, userAgent });
  try {
    await step(hand.page, "inApp");
    expect(calls).toEqual([]);
    await hand.page.getByTestId("join-here-anyway").click();
    await step(hand.page, "ask");
  } finally {
    await hand.context.close();
    await desk.context.close();
  }
});
