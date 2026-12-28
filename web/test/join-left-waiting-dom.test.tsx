// A phone a join code registered, its page left (or reloaded) before anybody
// confirmed it: the app opens it as any browser waiting to be added. The hub
// then stops taking join codes and turns it away: the app says so, with a
// way to sign in, instead of a pairing that stops however often it starts. So
// it does while the phone waits out the day its recovery words take, which it
// goes on with once it may.
//
// The whole app over the tests' hub (`fake-join-codes.ts`).
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"] as const) {
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value: window[name].bind(window) });
}
const meta = document.createElement("meta");
meta.name = "rh-hub";
meta.content = "wss://hub.test";
document.head.appendChild(meta);
Object.defineProperty(globalThis, "indexedDB", {
  configurable: true,
  writable: true,
  value: {
    open() {
      throw new Error("test uses MemoryKeyStore");
    },
  },
});
// Where the page goes (it reloads into the sign-in page): kept, not followed.
const replaced: string[] = [];
(globalThis as { location?: unknown }).location = { replace: (url: string) => void replaced.push(url), pathname: "/sessions", search: "", hash: "", origin: "http://localhost", href: "http://localhost/sessions" };

const originalFetch = globalThis.fetch;
after(() => {
  globalThis.fetch = originalFetch;
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { JoinHub, reaches, scan } = await import("./fake-join-codes.js");
const { browserStorage, HUB_ORIGIN } = await import("./fake-keys-hub.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { CloudAccount } = await import("../src/lib/hub/account.js");
const { clearSession, loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");

const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
async function until(holds: () => boolean, what: string): Promise<void> {
  for (const end = Date.now() + 8_000; !holds(); ) {
    if (Date.now() > end) assert.fail(`waited for ${what}: ${container.textContent}`);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  }
}

type Hub = InstanceType<typeof JoinHub>;
type Account = InstanceType<typeof CloudAccount>;

/** A phone that joined by a code `computer` shows, up to the check code, its page then left: this browser is it from here on. */
async function leftWaiting(hub: Hub, computer: Account) {
  const offer = hub.offer(computer, { goneMs: 30_000 });
  await offer.start();
  const store = new MemoryKeyStore();
  const phone = hub.phone(scan(offer), store);
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const device = hub.registrations.at(-1)!;
  phone.stop();
  localStorage.clear();
  for (const [key, value] of browserStorage(store).values) localStorage.setItem(key, value);
  const token = [...hub.sessions].find(([, who]) => who.kind === "device" && who.device === device)![0];
  saveSession({ account: hub.account, token, expiresMs: Date.now() + 3_600_000, device });
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    // The typed client hands over a whole `Request`; the rest of the page, a URL and its options.
    if (!(input instanceof Request)) return hub.fetch(String(input), init);
    const body = await input.text();
    return hub.fetch(input.url, { method: input.method, headers: input.headers, ...(body ? { body } : {}) });
  }) as typeof fetch;
  return { offer, store, device };
}

/** The app opened in it; closed again by the function returned. */
async function openApp(store: InstanceType<typeof MemoryKeyStore>): Promise<() => Promise<void>> {
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={store} keyReadRetryMs={[0]}>
            <div data-testid="the-app" />
          </CloudApp>
        </I18nextProvider>
      </QueryClientProvider>,
    ),
  );
  return () => act(async () => root.unmount());
}

/** The page says the hub turned this device away, and how to go on; the sign-in it ended is not taken up again. */
async function saidTurnedAway(title: string, why: RegExp): Promise<void> {
  await until(() => at("device-refused") !== null || at("pairing-failed") !== null, "the page to say it");
  assert.ok(at("device-refused"), container.textContent!);
  assert.equal(container.querySelector("h1")!.textContent, title);
  assert.match(at("refused-why")!.textContent!, why);
  assert.equal(loadSession(), null, "the sign-in the hub ended is not taken up by the next page");
}

test("a phone left waiting by a code, and codes switched off as it waits in the app: told so, and out by signing in", async () => {
  const hub = new JoinHub();
  const { offer, store } = await leftWaiting(hub, await hub.computer());
  const close = await openApp(store);
  await until(() => (at("pairing-code") ?? at("pairing-text")) !== null, "the page of a device waiting to be added");

  hub.joins.mode = "off";
  await saidTurnedAway("this device was signed out", /Nothing is lost\. Sign in again here/);
  await act(async () => container.querySelector<HTMLElement>('[data-variant="primary"]')!.click());
  assert.deepEqual(replaced, ["/signin"]);
  await close();
  offer.close();
});

test("codes switched off while such a phone waits out its recovery words' day: said too, and once they are on again it goes on with that day", async () => {
  const hub = new JoinHub();
  const computer = await hub.device();
  const words = (await computer.createGenesis(true))!;
  const { offer, store, device } = await leftWaiting(hub, computer);
  const open = (session: Parameters<typeof CloudAccount.open>[1]) => CloudAccount.open(hub.api(), session, store, { origin: HUB_ORIGIN, onSession: saveSession, lifeHints: null });
  const kept = await open(loadSession()!);
  await kept.recover(words.join(" "));
  assert.equal(kept.standing, "pending");
  const [readyAt, registered] = [kept.recoveryReadyAt()!, hub.registrations.length];
  kept.stopSession();
  const close = await openApp(store);
  await until(() => container.querySelector("h1")?.textContent === "waiting for approval", "the day's wait");

  hub.joins.mode = "off";
  // The account's chain names it by now: another word for it, and the same way on.
  await saidTurnedAway("the hub refuses this device", /so its keys stay here\. Sign in again/);
  await close();
  // Signed in anew it is the same device still, turned away while codes are off, and its day is the one that began then.
  for (const [mode, refusal] of [["off", "denied"], ["on", null]] as const) {
    hub.joins.mode = mode;
    const again = await open(await hub.api().login("someone@example.test", "a password"));
    assert.equal(again.refusal, refusal, mode);
    assert.equal(again.deviceId, device, mode);
    assert.equal(hub.registrations.length, registered, `${mode}: nothing registered`);
    if (mode === "on") {
      assert.equal(again.standing, "pending");
      assert.equal(again.recoveryReadyAt(), readyAt, "not from the start again");
    }
    again.stopSession();
    clearSession();
  }
  offer.close();
});
