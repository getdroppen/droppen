// The app's own yes/no question and one-line prompt (`components/confirm-dialog.tsx`),
// which stand where `window.confirm` and `window.prompt` were: the macOS
// app's WKWebView implements neither and cancels both without showing a
// thing. Driven the way a person does: Enter, Esc, a double press, an input
// method's Enter.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });
const { act } = await import("react");
const { ConfirmHost, requestConfirm, requestPrompt } = await import("../src/components/confirm-dialog.js");
const { COMPOSITION_END_GRACE_MS } = await import("../src/lib/ime.js");

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
const buttons = () => [...(dialog()?.querySelectorAll<HTMLButtonElement>("button") ?? [])];
const button = (text: string) => buttons().find((b) => b.textContent === text) ?? null;
function key(target: Element, name: string, init: { keyCode?: number; repeat?: boolean } = {}): KeyboardEvent {
  const event = new window.KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, repeat: init.repeat ?? false });
  if (init.keyCode !== undefined) Object.defineProperty(event, "keyCode", { value: init.keyCode });
  target.dispatchEvent(event);
  return event;
}
const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
function type(field: HTMLInputElement, value: string) {
  setValue.call(field, value);
  field.dispatchEvent(new window.Event("input", { bubbles: true }));
}

async function host(t: test.TestContext) {
  // Inside `act`, so the host is listening before the first question: with
  // none, the browser's own dialog is asked.
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<ConfirmHost />, { withRouter: false });
  });
  t.after(() => page.unmount());
}

/** Ask, and let the dialog draw and take the focus. */
async function asked<T>(question: () => Promise<T>): Promise<{ answer: Promise<T>; settled: () => boolean }> {
  let done = false;
  let answer!: Promise<T>;
  await act(async () => {
    answer = question();
    void answer.then(() => (done = true));
  });
  await until("the dialog drawn", () => dialog() !== null);
  await settle();
  return { answer, settled: () => done };
}

test("a question is the app's dialog: its message, cancel and confirm, the focus on confirm; Enter there is yes", async (t) => {
  await host(t);
  const { answer } = await asked(() => requestConfirm("Archive all 3 sessions?", { title: "archive all (3)", confirmLabel: "archive", danger: true }));
  assert.ok(dialog(), "drawn in the page");
  assert.match(dialog()!.textContent ?? "", /archive all \(3\)/);
  assert.match(dialog()!.textContent ?? "", /Archive all 3 sessions\?/);
  const yes = button("archive")!;
  assert.ok(yes, "the confirm button says what it does");
  assert.equal(yes.getAttribute("data-variant"), "danger", "a destructive action is drawn as one");
  assert.ok(document.activeElement === yes, "focus starts on confirm, so Enter answers");
  await act(async () => {
    // A button's Enter activates it: the browser's default action, a click.
    if (!key(yes, "Enter").defaultPrevented) click(yes);
  });
  assert.equal(await answer, true);
  await settle();
  assert.equal(dialog(), null, "and it goes");
});

test("Esc, the ×, or cancel is no", async (t) => {
  await host(t);
  for (const how of ["escape", "close", "cancel"] as const) {
    const { answer } = await asked(() => requestConfirm("Stop it?"));
    await act(async () => {
      if (how === "escape") key(document.activeElement ?? document.body, "Escape");
      else if (how === "close") click(dialog()!.querySelector('[aria-label="cancel"]')!);
      else click(button("cancel")!);
    });
    assert.equal(await answer, false, how);
    await settle();
  }
});

test("a double press answers its own question once, never the next one waiting behind it", async (t) => {
  await host(t);
  let first!: Promise<boolean>;
  let second!: Promise<boolean>;
  let secondAnswered = false;
  await act(async () => {
    first = requestConfirm("first?");
    second = requestConfirm("second?");
    void second.then(() => (secondAnswered = true));
  });
  await settle();
  assert.match(dialog()!.textContent ?? "", /first\?/);
  const yes = button("confirm")!;
  await act(async () => {
    click(yes);
    click(yes);
  });
  assert.equal(await first, true);
  await settle();
  assert.equal(secondAnswered, false, "the second question is still asked");
  assert.match(dialog()?.textContent ?? "", /second\?/, "and on screen now");
  // A held Enter on the next one's button is one press too.
  const next = button("confirm")!;
  const repeat = key(next, "Enter", { repeat: true });
  assert.ok(repeat.defaultPrevented, "a key repeat is not a press");
  await act(async () => void click(button("cancel")!));
  assert.equal(await second, false);
});

test("a prompt: the field starts with the value and the focus, Enter gives the trimmed text, an empty one cannot be confirmed", async (t) => {
  await host(t);
  const { answer, settled } = await asked(() => requestPrompt("terminal name:", { value: "build", title: "rename terminal", confirmLabel: "rename" }));
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  assert.ok(field, "a field");
  assert.equal(field.value, "build");
  assert.ok(document.activeElement === field, "focused");
  assert.match(dialog()!.querySelector(`label[for="${field.id}"]`)?.textContent ?? "", /terminal name:/, "and named by the question");

  await act(async () => void type(field, "   "));
  assert.equal(button("rename")!.disabled, true, "nothing to rename to");
  await act(async () => {
    const enter = key(field, "Enter");
    if (!enter.defaultPrevented) field.form?.requestSubmit();
  });
  await settle();
  assert.equal(settled(), false, "Enter on an empty field does nothing");

  await act(async () => void type(field, "  deploy logs  "));
  await act(async () => {
    const enter = key(field, "Enter");
    if (!enter.defaultPrevented) field.form?.requestSubmit();
  });
  assert.equal(await answer, "deploy logs");
});

test("a prompt's Enter that confirms an input method's candidate is not the answer; Esc is null", async (t) => {
  await host(t);
  const { answer, settled } = await asked(() => requestPrompt("terminal name:", { value: "" }));
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  await act(async () => void type(field, "日志"));
  const submit = (event: KeyboardEvent) => {
    if (!event.defaultPrevented) field.form?.requestSubmit();
  };
  await act(async () => void submit(key(field, "Enter", { keyCode: 229 })));
  await act(async () => {
    field.dispatchEvent(new window.CompositionEvent("compositionend", { bubbles: true, data: "日志" }));
    submit(key(field, "Enter"));
  });
  await act(async () => void key(field, "Escape", { keyCode: 229 }));
  await settle();
  assert.equal(settled(), false, "the input method's keys neither answer nor cancel");
  assert.ok(dialog(), "still asking");
  await settle(COMPOSITION_END_GRACE_MS + 20);
  await act(async () => void key(field, "Escape"));
  assert.equal(await answer, null);
});

test("with no dialog host on the page, the browser's own is asked", async () => {
  const confirm = window.confirm;
  const prompt = window.prompt;
  window.confirm = () => true;
  window.prompt = () => "  from the browser ";
  try {
    assert.equal(await requestConfirm("yes?"), true);
    assert.equal(await requestPrompt("name:"), "from the browser");
  } finally {
    window.confirm = confirm;
    window.prompt = prompt;
  }
});

test("the message describes the dialog, so it is read out with the focused button or field", async (t) => {
  await host(t);
  const { answer } = await asked(() => requestConfirm("Stop the task? It cannot be resumed.", { danger: true, confirmLabel: "stop" }));
  const described = dialog()!.getAttribute("aria-describedby");
  assert.ok(described, "the dialog names its description");
  assert.match(document.getElementById(described!)?.textContent ?? "", /Stop the task\? It cannot be resumed\./);
  await act(async () => void click(button("cancel")!));
  assert.equal(await answer, false);
  await settle();

  const prompt = await asked(() => requestPrompt("terminal name:", { value: "build" }));
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  const id = dialog()!.getAttribute("aria-describedby");
  assert.match(document.getElementById(id ?? "")?.textContent ?? "", /terminal name:/, "a prompt's question too");
  assert.equal(document.getElementById(id ?? "")?.getAttribute("for"), field.id, "still the label of its field");
  await act(async () => void key(field, "Escape"));
  assert.equal(await prompt.answer, null);
});

test("a double click answers the first question only: its second press lands on the next one's button and is not a press there", async (t) => {
  await host(t);
  const dbl = (el: Element, detail: number) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, detail }));
  const answered: string[] = [];
  let first!: Promise<boolean>;
  let second!: Promise<boolean>;
  let third!: Promise<boolean>;
  await act(async () => {
    first = requestConfirm("first?", { danger: true, confirmLabel: "archive" });
    second = requestConfirm("second?", { danger: true, confirmLabel: "archive" });
    third = requestConfirm("third?");
    void second.then(() => answered.push("second"));
    void third.then(() => answered.push("third"));
  });
  await settle();
  // The pointer stays put; the button under it is the next question's by the second press.
  await act(async () => void dbl(button("archive")!, 1));
  assert.equal(await first, true);
  await settle();
  assert.match(dialog()?.textContent ?? "", /second\?/);
  await act(async () => void dbl(button("archive")!, 2));
  await settle();
  assert.deepEqual(answered, [], "the danger button of the second question was not pressed by the first's double click");
  await act(async () => void dbl(dialog()!.querySelector('[aria-label="cancel"]')!, 2));
  await act(async () => void dbl(button("cancel")!, 2));
  await settle();
  assert.deepEqual(answered, [], "nor its cancel, nor its ×");
  assert.match(dialog()?.textContent ?? "", /second\?/, "still asked");

  // A key's press (detail 0) and a fresh click (detail 1) still answer.
  await act(async () => void dbl(button("archive")!, 0));
  assert.equal(await second, true);
  await settle();
  await act(async () => void dbl(button("confirm")!, 1));
  assert.equal(await third, true);
});

test("while a question is asked the view is held, so the app's chords that change it wait; let go once it is answered", async (t) => {
  const { NewSessionHotkey, IS_MAC } = await import("../src/features/sessions/new-session-open.js");
  const { viewHeld } = await import("../src/lib/view-hold.js");
  // The shell as the app has it: the chord beside the routed view, the dialog host beside both.
  const { router } = harness;
  const rootRoute = router.createRootRoute({
    component: () => (
      <>
        <router.Outlet />
        <NewSessionHotkey here={harness.LOCAL} desktop={false} />
        <ConfirmHost />
      </>
    ),
  });
  const route = (path: string) => router.createRoute({ getParentRoute: () => rootRoute, path, component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([route("sessions"), route("sessions/new")]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions"] }),
  });
  await routes.load();
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<router.RouterProvider router={routes} />, { withRouter: false });
  });
  const path = () => routes.state.location.pathname;
  t.after(() => page.unmount());
  const chord = () =>
    act(async () => {
      window.dispatchEvent(
        new window.KeyboardEvent("keydown", { key: "O", code: "KeyO", shiftKey: true, metaKey: IS_MAC, ctrlKey: !IS_MAC, bubbles: true, cancelable: true }),
      );
      await sleep(20);
    });
  assert.equal(viewHeld(), false, "nothing asked, nothing held");
  const { answer } = await asked(() => requestConfirm("Archive all?"));
  assert.equal(viewHeld(), true, "held while asked");
  await chord();
  assert.equal(path(), "/sessions", "the new-session chord does nothing behind the question");
  await act(async () => void click(button("cancel")!));
  assert.equal(await answer, false);
  await settle();
  assert.equal(viewHeld(), false, "let go once answered");
  await chord();
  await until("the chord's new-session address", () => path() === "/sessions/new");
});

test("a host that goes for good answers what it was asking no, and a page put in its place does not ask it again", async () => {
  let unmounted!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    unmounted = await harness.mountTree(<ConfirmHost />, { withRouter: false, flushMs: 0 });
  });
  let confirm!: Promise<boolean>;
  let prompt!: Promise<string | null>;
  await act(async () => {
    confirm = requestConfirm("archive all on this device?");
    prompt = requestPrompt("terminal name:");
  });
  await until("asked", () => dialog() !== null);
  await act(async () => unmounted.unmount());
  assert.equal(await confirm, false, "the confirmation is no");
  assert.equal(await prompt, null, "the prompt is cancelled");

  // Another device's page: the host is a new one, in the same commit as the old one goes.
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<ConfirmHost key="a" />, { withRouter: false, flushMs: 0 });
  });
  let fromA!: Promise<boolean>;
  let fromA2!: Promise<string | null>;
  await act(async () => {
    fromA = requestConfirm("stop the task on device a?");
    fromA2 = requestPrompt("rename on device a:");
  });
  await until("asked", () => dialog() !== null);
  await act(async () => page.rerender(<ConfirmHost key="b" />));
  assert.equal(await fromA, false, "device a's question is not asked on device b's page");
  assert.equal(await fromA2, null);
  await settle();
  assert.equal(dialog(), null, "nothing drawn on the new page");
  const { answer } = await asked(() => requestConfirm("asked on device b?"));
  await act(async () => void click(button("confirm")!));
  assert.equal(await answer, true, "and the new host asks what is asked on it");
  await act(async () => page.unmount());
});

test("two hosts on the page: one going leaves the question the other is drawing asked", async () => {
  // Two hosts at once (a page that draws its own, beside the root's): each draws the one queue.
  let first!: Awaited<ReturnType<typeof harness.mountTree>>;
  let second!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    first = await harness.mountTree(<ConfirmHost />, { withRouter: false, flushMs: 0 });
    second = await harness.mountTree(<ConfirmHost />, { withRouter: false, flushMs: 0 });
  });
  let done = false;
  let pending!: Promise<boolean>;
  await act(async () => {
    pending = requestConfirm("archive all on this device?");
    void pending.then(() => (done = true));
  });
  await until("asked", () => dialog() !== null);
  await act(async () => first.unmount());
  await settle();
  assert.equal(done, false, "the question is still asked: a host is still there to draw it");
  assert.ok(dialog(), "and still drawn");
  await act(async () => void click(button("confirm")!));
  assert.equal(await pending, true, "and answered there");
  await act(async () => second.unmount());
});

test("a host put in the old one's place, asked in that same commit, keeps its question", async () => {
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<ConfirmHost key="a" />, { withRouter: false, flushMs: 0 });
  });
  // Device b's page asks the moment it is drawn: in the commit that puts its host in place of a's.
  let fromB!: Promise<boolean>;
  let done = false;
  function AsksOnMount() {
    React.useEffect(() => {
      fromB = requestConfirm("asked as device b's page opens?");
      void fromB.then(() => (done = true));
    }, []);
    return null;
  }
  await act(async () =>
    page.rerender(
      <>
        <ConfirmHost key="b" />
        <AsksOnMount />
      </>,
    ),
  );
  await settle();
  assert.equal(done, false, "the new page's question is not answered by the old host's going");
  await until("drawn on the new page", () => dialog() !== null);
  await act(async () => void click(button("confirm")!));
  assert.equal(await fromB, true, "and is answered there");
  await act(async () => page.unmount());
});

test("drawn as the app draws them, the page and then its host: a page put in place that asks as it opens is asked in the app's dialog, never the browser's", async (t) => {
  const native: string[] = [];
  const was = window.confirm;
  window.confirm = (message?: string) => {
    native.push(String(message));
    return false;
  };
  t.after(() => {
    window.confirm = was;
  });
  let fromB!: Promise<boolean>;
  function AsksOnMount() {
    React.useEffect(() => {
      fromB = requestConfirm("asked as device b's page opens?");
    }, []);
    return null;
  }
  // The plugin registry draws its children first and the host after them.
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <React.Fragment key="a">
        <span />
        <ConfirmHost />
      </React.Fragment>,
      { withRouter: false, flushMs: 0 },
    );
  });
  let open = true;
  t.after(() => {
    if (open) page.unmount();
  });
  // Another device's page put in place, the whole tree with it.
  await act(async () =>
    page.rerender(
      <React.Fragment key="b">
        <AsksOnMount />
        <ConfirmHost />
      </React.Fragment>,
    ),
  );
  await settle();
  assert.deepEqual(native, [], "the browser's dialog is never asked: the macOS app's would say no, unseen");
  await until("drawn in the app's dialog", () => dialog() !== null);
  await act(async () => void click(button("confirm")!));
  assert.equal(await fromB, true, "and answered there");
  open = false;
  await act(async () => page.unmount());
});

test("with no host on the page at all, the browser's own dialog is asked", async (t) => {
  const was = window.confirm;
  window.confirm = () => true;
  t.after(() => {
    window.confirm = was;
  });
  assert.equal(await requestConfirm("asked of a view drawn alone?"), true);
});

test("under StrictMode the host's replayed mount keeps what it is asking", async () => {
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <React.StrictMode>
        <ConfirmHost />
      </React.StrictMode>,
      { withRouter: false, flushMs: 0 },
    );
  });
  let pending!: Promise<boolean>;
  let done = false;
  await act(async () => {
    pending = requestConfirm("first?");
    void pending.then(() => (done = true));
  });
  await until("asked", () => dialog() !== null);
  await settle();
  assert.equal(done, false, "still asked");
  await act(async () => page.unmount());
  assert.equal(await pending, false, "answered no once the host is gone");
});
