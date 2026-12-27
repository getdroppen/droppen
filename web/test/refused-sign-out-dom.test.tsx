// The screen of a device the hub refuses (`RefusedScreen`, `features/cloud/ended-screens.tsx`),
// driven in a real DOM: its "sign out" ends the refused account's sign-in in
// this browser (`life/v1`, `lib/hub/account/life.ts`), as any sign-out does,
// and goes to the sign-in page.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const replaced: string[] = [];
(globalThis as { location?: unknown }).location = { replace: (url: string) => void replaced.push(url), pathname: "/", search: "", hash: "", origin: "http://localhost" };

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("../src/i18n/index.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { AccountLife, LIFE } = await import("../src/lib/hub/account.js");
const { startLife } = await import("../src/lib/hub/account/life.js");
const { RefusedScreen } = await import("../src/features/cloud/cloud-app.js");
const { MemoryStorage } = await import("./storage.js");
type Account = import("../src/lib/hub/account.js").CloudAccount;

test("a refused device's sign-out ends its account's sign-in in this browser", async () => {
  await i18n.changeLanguage("en");
  const store = new MemoryKeyStore();
  const storage = new MemoryStorage();
  const life = new AccountLife(await startLife(store, "a-1", storage), "a-1", store, storage);
  const calls: string[] = [];
  const account = {
    account: "a-1",
    life,
    store,
    stopSession: () => void calls.push("stopSession"),
    api: { logout: async () => void calls.push("logout") },
    session: { token: "t" },
  } as unknown as Account;
  const root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () => root.render(<I18nextProvider i18n={i18n}>{<RefusedScreen reason="denied" account={account} />}</I18nextProvider>));
  const button = document.querySelector<HTMLElement>('[data-testid="refused-sign-out"]');
  assert.ok(button, "the screen offers a sign-out");
  await act(async () => void button.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
  for (let i = 0; i < 50 && !replaced.length; i++) await act(async () => new Promise((resolve) => setTimeout(resolve, 20)));
  assert.deepEqual(replaced, ["/signin"]);
  assert.equal(await store.get(LIFE), undefined, "the sign-in record is gone");
  assert.ok(calls.includes("stopSession"));
  await act(async () => root.unmount());
});
