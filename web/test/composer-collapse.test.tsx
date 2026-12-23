// Mobile (< 768px) idle-collapse logic and ComposerBox interaction tests.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { shouldCollapseComposer, collapsedDangerLabel, isInsideComposerPortal } = await import("../src/features/sessions/composer-collapse.js");
const { ComposerBox } = await import("../src/features/sessions/composer-box.js");
const { SetupToasts, showSetupToast, dismissSetupToast } = await import("../src/features/setup/toast.js");
const { TransferList } = await import("../src/components/blob-transfers.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");

let mobileMatches = false;
const listeners = new Set<() => void>();
Object.defineProperty(window, "matchMedia", {
  configurable: true,
  writable: true,
  value: (query: string) => ({
    matches: query.includes("max-width: 767px") ? mobileMatches : false,
    media: query,
    onchange: null,
    addEventListener: (_: string, fn: () => void) => listeners.add(fn),
    removeEventListener: (_: string, fn: () => void) => listeners.delete(fn),
    addListener: (fn: () => void) => listeners.add(fn),
    removeListener: (fn: () => void) => listeners.delete(fn),
    dispatchEvent: () => false,
  }),
});

function setMobile(next: boolean): void {
  mobileMatches = next;
  for (const fn of listeners) fn();
}

function installLocalMachine(): void {
  registry.openMachine(
    LOCAL,
    {
      tunneled: false,
      fetch: async () => new Response(JSON.stringify({ providers: [], defaultProviderId: null }), { status: 200 }),
      openSocket: () => {
        throw new Error("no socket in unit test");
      },
    } as never,
    {
      info: constantStore({
        key: LOCAL,
        name: "Test",
        state: "online",
        since: 0,
        canManage: true,
        live: "live",
        path: { kind: "direct", rttMs: 1 },
      }),
      hold: () => () => {},
    } as never,
  );
}

installLocalMachine();

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  setMobile(false);
  await i18n.changeLanguage("en");
});

const emptyAttachments = () => ({
  attachments: [],
  latest: () => [],
  addFiles: () => {},
  remove: () => {},
  clear: () => {},
  take: () => {},
  putBack: () => [],
  refused: [],
  heldBack: 0,
  heldBackFor: undefined,
  anyUploading: false,
  anyFailed: false,
});

async function render(node: React.ReactNode): Promise<void> {
  await act(async () => root?.unmount());
  root = createRoot(container);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () =>
    root!.render(
      <QueryClientProvider client={qc}>
        <MachineProvider value={LOCAL}>
          <I18nextProvider i18n={i18n}>{node}</I18nextProvider>
        </MachineProvider>
      </QueryClientProvider>,
    ),
  );
}

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 25))));

test("shouldCollapseComposer requires every idle condition simultaneously", () => {
  const base = {
    collapsible: true,
    mobileViewport: true,
    engaged: false,
    text: "",
    hasAttachmentsOrNotices: false,
    hasOpenOverlay: false,
    voiceActive: false,
    disabled: false,
  };
  assert.equal(shouldCollapseComposer(base), true);
  assert.equal(shouldCollapseComposer({ ...base, text: "   \n\t  " }), true, "whitespace-only draft counts as empty");
  assert.equal(shouldCollapseComposer({ ...base, collapsible: false }), false);
  assert.equal(shouldCollapseComposer({ ...base, mobileViewport: false }), false);
  assert.equal(shouldCollapseComposer({ ...base, engaged: true }), false);
  assert.equal(shouldCollapseComposer({ ...base, text: "hi" }), false);
  assert.equal(shouldCollapseComposer({ ...base, hasAttachmentsOrNotices: true }), false);
  assert.equal(shouldCollapseComposer({ ...base, hasOpenOverlay: true }), false);
  assert.equal(shouldCollapseComposer({ ...base, voiceActive: true }), false);
  assert.equal(shouldCollapseComposer({ ...base, disabled: true }), false);
});

test("collapsedDangerLabel translates the permission prefix across locales and returns null for normal modes", async () => {
  const t = (key: string) => i18n.t(key);
  assert.equal(
    collapsedDangerLabel({ activePermission: "auto", permissionOptions: [{ value: "auto", label: "auto" }] }, null, t),
    null,
  );
  assert.equal(
    collapsedDangerLabel({ activePermission: "turbo", permissionOptions: [{ value: "turbo", label: "Turbo", danger: true }] }, null, t),
    "permission: Turbo",
  );
  assert.equal(
    collapsedDangerLabel({ activePermission: "auto", permissionOptions: [{ value: "auto", label: "Auto" }], turboStillOn: true }, null, t),
    "permission: Turbo",
  );
  assert.equal(
    collapsedDangerLabel(
      { activePermission: "bypassPermissions", permissionOptions: [{ value: "bypassPermissions", label: "bypassPermissions" }] },
      null,
      t,
    ),
    "permission: bypassPermissions",
  );

  await i18n.changeLanguage("zh-CN");
  assert.equal(
    collapsedDangerLabel({ activePermission: "turbo", permissionOptions: [{ value: "turbo", label: "Turbo", danger: true }] }, null, t),
    `${i18n.t("permission")}: Turbo`,
  );
  assert.notEqual(
    collapsedDangerLabel({ activePermission: "turbo", permissionOptions: [{ value: "turbo", label: "Turbo", danger: true }] }, null, t),
    "permission: Turbo",
    "non-English locale translates the permission prefix",
  );
});

test("isInsideComposerPortal recognizes Text nodes inside portalled voice dialogs (WebKit touchstart)", () => {
  const dialog = document.createElement("div");
  dialog.setAttribute("data-voice-dialog", "");
  const btn = document.createElement("button");
  const textNode = document.createTextNode("cancel");
  btn.appendChild(textNode);
  dialog.appendChild(btn);
  document.body.appendChild(dialog);
  try {
    assert.equal(isInsideComposerPortal(textNode, null), true, "Text node inside [data-voice-dialog] resolves via parentElement");
    assert.equal(isInsideComposerPortal(textNode, dialog), true, "Text node inside voiceModal ref matches directly");
    const outsideText = document.createTextNode("outside");
    document.body.appendChild(outsideText);
    assert.equal(isInsideComposerPortal(outsideText, dialog), false);
    outsideText.remove();
  } finally {
    dialog.remove();
  }
});

test("ComposerBox collapses on mobile when idle, preserves textarea identity on focus, hides toolbar with hidden+inert, and keeps danger shield", async () => {
  setMobile(true);
  function Harness({ resetKey = "s1", initial = "", danger = "permission: Turbo" }: { resetKey?: string; initial?: string; danger?: string | null }) {
    const [text, setText] = React.useState(initial);
    return (
      <div>
        <button type="button" data-outside="">outside</button>
        <ComposerBox
          collapsible
          collapseResetKey={resetKey}
          collapsedDangerLabel={danger}
          attachments={emptyAttachments()}
          allowVoice={false}
          text={text}
          onText={setText}
          onSubmit={() => {}}
          placeholder="send a message…"
          chips={<button type="button" data-test-chip="">Model A</button>}
          send={{ disabled: !text.trim(), label: "send", busy: false }}
        />
      </div>
    );
  }

  await render(<Harness />);
  const card = container.querySelector<HTMLElement>("[data-composer]")!;
  const ta = container.querySelector<HTMLTextAreaElement>("[data-composer] textarea")!;
  const bar = container.querySelector<HTMLElement>("[data-composer-bar]")!;
  const outside = container.querySelector<HTMLButtonElement>("[data-outside]")!;

  assert.equal(card.hasAttribute("data-composer-collapsed"), true, "starts collapsed when idle on mobile");
  assert.equal(ta.rows, 1, "collapsed textarea uses 1 row");
  assert.equal(bar.hidden, true, "toolbar carries hidden attribute while collapsed");
  assert.equal(bar.hasAttribute("inert"), true, "toolbar carries inert attribute while collapsed");
  const danger = container.querySelector<HTMLElement>("[data-collapsed-danger]");
  assert.ok(danger, "collapsed danger shield renders when Turbo is active");
  assert.equal(danger.getAttribute("data-signal"), "danger");
  assert.equal(danger.getAttribute("aria-label"), "permission: Turbo");

  // Focus textarea natively -> expands without remounting textarea.
  await act(async () => {
    ta.focus();
  });
  assert.equal(card.hasAttribute("data-composer-collapsed"), false, "expands on textarea focus");
  assert.equal(container.querySelector("[data-composer] textarea") === ta, true, "textarea DOM node is never remounted");
  assert.equal(ta.rows, 2, "expanded textarea uses 2 rows");
  assert.equal(bar.hidden, false, "toolbar visible when expanded");
  assert.equal(bar.hasAttribute("inert"), false, "toolbar interactive when expanded");
  assert.equal(container.querySelector("[data-collapsed-danger]"), null, "collapsed danger badge hides while expanded");

  // Pointerdown inside composer followed by delayed blur (iOS Safari synthetic
  // mousedown > 50ms after touchend) keeps expanded until click or fallback >= 300ms.
  const chipBtn = container.querySelector<HTMLButtonElement>("[data-test-chip]")!;
  await act(async () => {
    chipBtn.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    window.dispatchEvent(new window.Event("touchend", { bubbles: true }));
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 120))));
  await act(async () => {
    ta.blur();
  });
  assert.equal(card.hasAttribute("data-composer-collapsed"), false, "delayed synthetic blur after touchend inside toolbar never collapses before click");
  await act(async () => {
    chipBtn.click();
  });

  // After a toolbar button tap leaves focus on document.body (as on iOS after Send),
  // scrolling/dragging outside without a click must NOT collapse the composer; an
  // explicit outside click collapses it afterwards.
  assert.equal(card.contains(document.activeElement), false, "focus fell back outside composer after inside button tap");
  await act(async () => {
    outside.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    outside.dispatchEvent(new window.Event("touchstart", { bubbles: true }));
    window.dispatchEvent(new window.Event("pointercancel", { bubbles: true }));
    window.dispatchEvent(new window.Event("touchend", { bubbles: true }));
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(card.hasAttribute("data-composer-collapsed"), false, "scroll gesture outside while unfocused after button tap keeps composer expanded");

  // Scrolling/dragging outside (pointerdown + pointercancel/touchend, no click) must
  // never steal textarea focus or collapse the composer, whether empty or with a draft.
  await act(async () => {
    ta.focus();
  });
  await act(async () => {
    outside.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    outside.dispatchEvent(new window.Event("touchstart", { bubbles: true }));
    window.dispatchEvent(new window.Event("pointercancel", { bubbles: true }));
    window.dispatchEvent(new window.Event("touchend", { bubbles: true }));
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(document.activeElement === ta, true, "scroll gesture outside never steals focus from empty textarea");
  assert.equal(card.hasAttribute("data-composer-collapsed"), false, "scroll gesture outside never collapses focused empty composer");

  // Re-test with a non-empty draft: scroll/outside gesture must keep focus on textarea.
  await render(<Harness initial="draft in progress" />);
  const draftTa = container.querySelector<HTMLTextAreaElement>("[data-composer] textarea")!;
  const draftOutside = container.querySelector<HTMLButtonElement>("[data-outside]")!;
  await act(async () => {
    draftTa.focus();
  });
  await act(async () => {
    draftOutside.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    draftOutside.dispatchEvent(new window.Event("touchstart", { bubbles: true }));
    window.dispatchEvent(new window.Event("pointercancel", { bubbles: true }));
    window.dispatchEvent(new window.Event("touchend", { bubbles: true }));
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(document.activeElement === draftTa, true, "scroll gesture outside never blurs textarea with a draft");

  // Restore empty harness for outside-click and keyboard-blur assertions.
  await render(<Harness />);
  const card2 = container.querySelector<HTMLElement>("[data-composer]")!;
  const ta2 = container.querySelector<HTMLTextAreaElement>("[data-composer] textarea")!;
  const outside2 = container.querySelector<HTMLButtonElement>("[data-outside]")!;
  let outsideClicked = false;
  outside2.addEventListener("click", () => {
    outsideClicked = true;
    assert.equal(card2.hasAttribute("data-composer-collapsed"), false, "composer stays steady until outside click handler finishes");
  });
  await act(async () => {
    ta2.focus();
  });
  await act(async () => {
    outside2.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    ta2.blur();
  });
  assert.equal(card2.hasAttribute("data-composer-collapsed"), false, "outside pointerdown does not shift controls before click");
  await act(async () => {
    outside2.dispatchEvent(new window.Event("pointerup", { bubbles: true }));
    outside2.click();
  });
  assert.equal(outsideClicked, true, "outside click handler ran");
  assert.equal(card2.hasAttribute("data-composer-collapsed"), true, "composer collapses right after outside click");

  // Keyboard blur (no pointer gesture) collapses immediately.
  await act(async () => {
    ta2.focus();
  });
  await act(async () => {
    outside2.focus();
  });
  assert.equal(card2.hasAttribute("data-composer-collapsed"), true, "focus moving outside collapses idle composer");

  // Focusing a [data-voice-button] while collapsed must NOT expand before click runs.
  const fakeMic = document.createElement("button");
  fakeMic.setAttribute("data-voice-button", "");
  card2.appendChild(fakeMic);
  await act(async () => {
    fakeMic.focus();
  });
  assert.equal(card2.hasAttribute("data-composer-collapsed"), true, "focus on collapsed mic does not unmount it before click");
  fakeMic.remove();
});

test("ComposerBox stays expanded on desktop, when collapsible is false, or when a saved draft is present", async () => {
  // Desktop viewport -> never collapses even when collapsible=true and empty.
  setMobile(false);
  await render(
    <ComposerBox
      collapsible
      collapseResetKey="s-desktop"
      attachments={emptyAttachments()}
      allowVoice={false}
      text=""
      onText={() => {}}
      onSubmit={() => {}}
      placeholder="send…"
      send={{ disabled: true, label: "send", busy: false }}
    />,
  );
  assert.equal(container.querySelector("[data-composer]")!.hasAttribute("data-composer-collapsed"), false, "desktop stays expanded");

  // Mobile viewport with non-empty draft -> starts expanded.
  setMobile(true);
  await render(
    <ComposerBox
      collapsible
      collapseResetKey="s-draft"
      attachments={emptyAttachments()}
      allowVoice={false}
      text="saved draft"
      onText={() => {}}
      onSubmit={() => {}}
      placeholder="send…"
      send={{ disabled: false, label: "send", busy: false }}
    />,
  );
  assert.equal(container.querySelector("[data-composer]")!.hasAttribute("data-composer-collapsed"), false, "saved draft opens expanded");

  // Mobile viewport with collapsible=false (new session) -> never collapses.
  await render(
    <ComposerBox
      collapsible={false}
      attachments={emptyAttachments()}
      allowVoice={false}
      text=""
      onText={() => {}}
      onSubmit={() => {}}
      placeholder="send…"
      send={{ disabled: true, label: "send", busy: false }}
    />,
  );
  assert.equal(container.querySelector("[data-composer]")!.hasAttribute("data-composer-collapsed"), false, "new session stays expanded");
});

// The composer stays the one it is as the window crosses 768px. What the reader did there is not
// followed at a desktop's width, so a phone's asks again: at once, not after it was drawn once.
test("becoming a phone's, an empty composer is expanded just while it is in use, from the first frame on", async (t) => {
  const outside = document.body.appendChild(document.createElement("button"));
  /** Turn it: is it collapsed now, and how often did that change on the way? */
  const turn = async (mobile: boolean) => {
    const card = container.querySelector("[data-composer]")!;
    let changes = 0;
    const watch = new window.MutationObserver((all) => void (changes += all.length));
    watch.observe(card, { attributes: true, attributeFilter: ["data-composer-collapsed"] });
    await act(async () => setMobile(mobile));
    changes += watch.takeRecords().length;
    watch.disconnect();
    return [card.hasAttribute("data-composer-collapsed") ? "collapsed" : "expanded", changes];
  };
  const leave = () => act(async () => outside.focus());
  t.after(async () => {
    outside.remove();
    await act(async () => setMobile(false));
  });

  await act(async () => setMobile(false));
  await render(
    <ComposerBox
      collapsible
      collapseResetKey="s-turn"
      attachments={emptyAttachments()}
      allowVoice={false}
      text=""
      onText={() => {}}
      onSubmit={() => {}}
      placeholder="send…"
      send={{ disabled: true, label: "send", busy: false }}
    />,
  );
  const field = container.querySelector("textarea")!;
  let blurred = 0;
  field.addEventListener("blur", () => blurred++);

  // Clicked into while wide: it is in use on the phone, there and back again.
  await act(async () => field.focus());
  for (let i = 0; i < 2; i++) {
    assert.deepEqual(await turn(true), ["expanded", 0], "under the caret");
    assert.deepEqual(await turn(false), ["expanded", 0]);
  }
  assert.equal(document.activeElement === field, true);
  assert.equal(blurred, 0, "the keyboard was never let go");

  // Opened on the phone, left while wide: it is not, there and back again.
  await turn(true);
  await turn(false);
  await leave();
  for (let i = 0; i < 2; i++) {
    assert.deepEqual(await turn(true), ["collapsed", 1], "nobody is in it");
    assert.deepEqual(await turn(false), ["expanded", 1]);
  }

  // A menu of its own is open: the button it hangs from stays.
  const button = container.querySelector("[data-composer] button")!;
  await act(async () => button.setAttribute("data-popup-open", ""));
  assert.deepEqual(await turn(true), ["expanded", 0], "with its menu");
  await act(async () => button.removeAttribute("data-popup-open"));
  await settle();
  assert.equal(container.querySelector("[data-composer-collapsed]"), null, "and after it, until something else is tapped, as when opened on the phone");
});

test("floating SetupToasts and BlobTransfers track collapsed and expanded ComposerBox heights on mobile", async () => {
  setMobile(true);
  const prevInnerHeight = window.innerHeight;
  Object.defineProperty(window, "innerHeight", { configurable: true, writable: true, value: 844 });
  const prevRO = globalThis.ResizeObserver;
  const roCallbacks: (() => void)[] = [];
  globalThis.ResizeObserver = class MockRO {
    private cb: () => void;
    constructor(cb: ResizeObserverCallback) {
      this.cb = () => cb([], this as unknown as ResizeObserver);
      roCallbacks.push(this.cb);
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;

  try {
    await render(
      <div>
        <SetupToasts />
        <TransferList transfers={[{ id: 1, name: "trace.zip", received: 50, total: 100 }]} />
        <ComposerBox
          collapsible
          collapseResetKey="s-float"
          attachments={emptyAttachments()}
          allowVoice={false}
          text=""
          onText={() => {}}
          onSubmit={() => {}}
          placeholder="send…"
          send={{ disabled: true, label: "send", busy: false }}
        />
      </div>,
    );
    const card = container.querySelector<HTMLElement>("[data-composer]")!;
    const ta = card.querySelector<HTMLTextAreaElement>("textarea")!;
    card.getBoundingClientRect = () =>
      (card.hasAttribute("data-composer-collapsed")
        ? { left: 8, right: 382, top: 792, bottom: 836, width: 374, height: 44, x: 8, y: 792, toJSON() {} }
        : { left: 8, right: 382, top: 725, bottom: 836, width: 374, height: 111, x: 8, y: 725, toJSON() {} }) as DOMRect;

    await act(async () => {
      showSetupToast("Ready", undefined, 60_000);
    });
    const toastBox = container.querySelector<HTMLElement>('[data-testid="setup-toast"]')!;
    toastBox.getBoundingClientRect = () =>
      ({ left: 20, right: 370, top: 740, bottom: 774, width: 350, height: 34, x: 20, y: 740, toJSON() {} }) as DOMRect;
    for (const cb of roCallbacks) await act(async () => cb());
    await settle();

    const toastWrapper = toastBox.parentElement as HTMLElement;
    const transferBox = container.querySelector<HTMLElement>('[data-testid="blob-transfers"]')!;
    assert.match(toastWrapper.style.bottom, /60px/, "collapsed toast clears 52px bottom dock + 8px gap");
    assert.match(transferBox.style.bottom, /60px/, "collapsed download progress clears 52px dock + toast");

    // Focus textarea -> expand composer to 111px (clearance = 119px -> bottom = 127px).
    await act(async () => {
      ta.focus();
    });
    for (const cb of roCallbacks) await act(async () => cb());
    await settle();
    assert.match(toastWrapper.style.bottom, /127px/, "expanded toast lifts above 111px composer");
    assert.match(transferBox.style.bottom, /127px/, "expanded download progress lifts above 111px composer");

    // Blur -> collapse back to 44px -> notices drop back to 60px.
    await act(async () => {
      ta.blur();
    });
    for (const cb of roCallbacks) await act(async () => cb());
    await settle();
    assert.match(toastWrapper.style.bottom, /60px/, "toast drops back down when composer collapses");
  } finally {
    dismissSetupToast();
    globalThis.ResizeObserver = prevRO;
    Object.defineProperty(window, "innerHeight", { configurable: true, writable: true, value: prevInnerHeight });
  }
});
