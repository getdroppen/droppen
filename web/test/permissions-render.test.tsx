import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({ lng: "en", resources: {}, keySeparator: false, nsSeparator: false, interpolation: { escapeValue: false } });
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { PendingPermissions } = await import("../src/features/sessions/permission-card.js");
const { composerAnswersQuestion } = await import("../src/features/sessions/session-questions.js");
const {
  effectivePermission,
  hasRejectOption,
  isRejectedPermission,
  pendingPermissionsOf,
  rejectedToolCallIdsOf,
  selectedOptionName,
} = await import("../src/features/sessions/session-permissions.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionPermission = import("../src/features/sessions/session-permissions.js").SessionPermission;
type PermissionHold = import("../src/features/sessions/permission-card.js").PermissionHold;

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

const samplePermission = (overrides: Partial<SessionPermission> = {}): SessionPermission => ({
  requestId: "perm-1",
  toolCallId: "call-1",
  title: "rm -rf build",
  toolName: "shell",
  reason: "Deletes directory",
  input: '{"command": "rm -rf build"}',
  options: [
    { id: "once", name: "Allow once", kind: "allow_once" },
    { id: "deny", name: "Deny", kind: "reject_once" },
  ],
  state: "pending",
  selectedOptionId: null,
  answeredBy: null,
  answeredAt: null,
  createdAt: "2026-11-28T03:00:00.000Z",
  ...overrides,
});

let root: ReturnType<typeof createRoot> | null = null;
const container = document.body.appendChild(document.createElement("div"));
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

/**
 * Each mount its own session: what a device answered is kept by the request
 * (`decision-flight.ts`) for every card of it, so two tests on one session
 * and one request id would be one request. `props` says whether it waits, and
 * `session: false` mounts it with nowhere to send a decision.
 */
let mounts = 0;

function mountWith(
  sent: Sent[],
  handler: (req: Request, body: unknown) => Response,
  permissions: SessionPermission[],
  props: { session?: false; hold?: PermissionHold | null } = {},
) {
  const session = `sess-${++mounts}`;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, body });
      return handler(request, body);
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  root = createRoot(container);
  return act(async () => {
    root!.render(
      <QueryClientProvider client={queries}>
        <MachineProvider machine={LOCAL}>
          <PendingPermissions permissions={permissions} session={props.session === false ? undefined : { source: "acp", id: session }} hold={props.hold} />
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
}

const settle = (ms = 30) => act(async () => new Promise((resolve) => setTimeout(resolve, ms)));
const click = (el: HTMLElement | null) =>
  act(async () => {
    assert.ok(el, "button exists");
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });

test("permission helpers filter pending, detect reject options, and keep composer off question mode", () => {
  const pending = samplePermission();
  const resolved = samplePermission({ requestId: "perm-2", state: "resolved", selectedOptionId: "once" });
  assert.deepEqual(pendingPermissionsOf([pending, resolved]).map((p) => p.requestId), ["perm-1"]);
  assert.equal(hasRejectOption(pending.options), true);
  assert.equal(hasRejectOption([{ id: "once", name: "Allow once", kind: "allow_once" }]), false);
  assert.equal(selectedOptionName(resolved), "Allow once");
  assert.equal(effectivePermission(pending, { ...pending, state: "resolved", selectedOptionId: "once" })?.state, "resolved");

  // Pending permission sets resident.asking, so composerAnswersQuestion must stay false.
  assert.equal(
    composerAnswersQuestion({
      questions: [],
      permissions: [pending],
      row: { status: "running", resident: { phase: "working", queued: 0, background: 0, asking: true } } as never,
    }),
    false,
  );
});

test("clicking an option posts the decision and settles the permission card", async () => {
  const sent: Sent[] = [];
  const perm = samplePermission();
  await mountWith(
    sent,
    () =>
      Response.json({
        permission: {
          ...perm,
          state: "resolved",
          selectedOptionId: "once",
          answeredBy: "alice",
          answeredAt: "2026-11-28T03:00:05.000Z",
        },
      }),
    [perm],
  );
  assert.ok(document.querySelector('[data-permission="pending"]'));
  assert.equal(document.querySelector('[data-permission-cancel]'), null, "explicit reject option hides fallback cancel");
  await click(document.querySelector<HTMLElement>('[data-permission-option="once"]'));
  await settle();
  assert.equal(sent.length, 1);
  assert.equal(sent[0]!.path, "/api/sessions/acp/sess-1/permissions/perm-1");
  assert.deepEqual(sent[0]!.body, { optionId: "once" });
  assert.ok(document.querySelector('[data-settled="resolved"]'));
  assert.match(document.querySelector('[data-settled="resolved"]')!.textContent!, /Allow once.*alice/);
});

test("409 permission_settled is no error, and not yet the winner's decision: the card waits for the session to list it, which it then draws", async () => {
  const sent: Sent[] = [];
  const perm = samplePermission({
    options: [{ id: "once", name: "Allow once", kind: "allow_once" }],
  });
  await mountWith(
    sent,
    () =>
      Response.json(
        {
          error: "permission_settled",
          hint: "bob already decided this permission",
          permission: {
            ...perm,
            state: "resolved",
            selectedOptionId: "once",
            answeredBy: "bob",
            answeredAt: "2026-11-28T03:00:03.000Z",
          },
        },
        { status: 409 },
      ),
    [perm],
  );
  assert.ok(document.querySelector('[data-permission-cancel]'), "fallback cancel shown when no reject option");
  await click(document.querySelector<HTMLElement>('[data-permission-cancel]'));
  await settle();
  assert.deepEqual(sent[0]!.body, { cancel: true });
  assert.equal(document.querySelector('[data-signal="failed"]') === null, true, "race loss is not shown as an error");
  // The device may only have taken bob's decision, and take it back.
  assert.equal(document.querySelector('[data-settled="resolved"]') === null, true, "nothing is drawn decided on the refusal alone");
  assert.equal(document.querySelector("[data-permission-unconfirmed]") !== null, true, "it says the device lists it decided");
  // The session's state lists it decided, as bob left it: a card handed that record draws it. (The
  // composer docks pending prompts only, so there the card goes instead: see composer-interactions.)
  const resolved = { ...perm, state: "resolved" as const, selectedOptionId: "once", answeredBy: "bob", answeredAt: "2026-11-28T03:00:03.000Z" };
  await act(async () =>
    root!.render(
      <QueryClientProvider client={new QueryClient()}>
        <MachineProvider machine={LOCAL}>
          <PendingPermissions permissions={[resolved]} session={{ source: "acp", id: `sess-${mounts}` }} />
        </MachineProvider>
      </QueryClientProvider>,
    ),
  );
  assert.match(document.querySelector('[data-settled="resolved"]')!.textContent!, /Allow once.*bob/);
});

const posts = (sent: Sent[]) => sent.filter((s) => s.method === "POST");

test("a hold keeps a pending permission's options shut and says why: its retry is offered, and a press sends nothing", async () => {
  const sent: Sent[] = [];
  let retried = 0;
  await mountWith(sent, () => Response.json({}), [samplePermission()], {
    hold: { note: "checking that this session's agent is still set up…", retry: () => void retried++ },
  });
  assert.equal(container.querySelector("fieldset")?.disabled, true, "offered, not yet to be pressed");
  assert.match(container.querySelector("[data-permission-hold]")?.textContent ?? "", /checking that this session's agent is still set up/);
  await click(container.querySelector<HTMLElement>('[data-permission-option="once"]'));
  await settle();
  assert.deepEqual(posts(sent), [], "nothing is decided while it waits");
  await click(container.querySelector<HTMLElement>("[data-permission-retry]"));
  assert.equal(retried, 1, "the retry is the hold's");
});

test("with nowhere to send a decision, a pending permission is shown, not offered, and not drawn as settled", async () => {
  const sent: Sent[] = [];
  await mountWith(sent, () => Response.json({}), [samplePermission()], { session: false });
  const card = container.querySelector<HTMLElement>("[data-permission-id]");
  assert.equal(card?.getAttribute("data-permission"), "pending", "the prompt is shown");
  assert.equal(container.querySelector("[data-permission-option]") === null, true, "with nothing to press");
  assert.doesNotMatch(card?.textContent ?? "", /cancelled|decided|✓|⊘/, "it is still open on the device");
  assert.deepEqual(posts(sent), []);
});

test("with nowhere to send a decision, a pending permission says it waits for one", async () => {
  await mountWith([], () => Response.json({}), [samplePermission()], { session: false });
  const settled = container.querySelector<HTMLElement>('[data-settled="pending"]');
  assert.match(settled?.textContent ?? "", /waiting for a decision/);
  assert.equal(settled?.className.includes("text-warn-fg"), true, "in the tone of something still asked");
});

test("isRejectedPermission and rejectedToolCallIdsOf track reject_once, reject_always, and cancelled prompts", () => {
  const pending = samplePermission({ requestId: "p-pending", toolCallId: "tu-pending", state: "pending" });
  const allowed = samplePermission({
    requestId: "p-allow",
    toolCallId: "tu-allow",
    state: "resolved",
    selectedOptionId: "once",
  });
  const denied = samplePermission({
    requestId: "p-deny",
    toolCallId: "tu-deny",
    state: "resolved",
    selectedOptionId: "deny",
  });
  const deniedAlways = samplePermission({
    requestId: "p-deny-always",
    toolCallId: "tu-deny-always",
    options: [{ id: "never", name: "Always deny", kind: "reject_always" }],
    state: "resolved",
    selectedOptionId: "never",
  });
  const cancelled = samplePermission({
    requestId: "p-cancel",
    toolCallId: "tu-cancel",
    state: "cancelled",
  });
  const withoutId = samplePermission({
    requestId: "p-no-id",
    toolCallId: null,
    state: "resolved",
    selectedOptionId: "deny",
  });

  assert.equal(isRejectedPermission(pending), false);
  assert.equal(isRejectedPermission(allowed), false);
  assert.equal(isRejectedPermission(denied), true);
  assert.equal(isRejectedPermission(deniedAlways), true);
  assert.equal(isRejectedPermission(cancelled), true);

  assert.equal(rejectedToolCallIdsOf([]), rejectedToolCallIdsOf(undefined));
  assert.deepEqual(
    [...rejectedToolCallIdsOf([pending, allowed, denied, deniedAlways, cancelled, withoutId])],
    ["tu-deny", "tu-deny-always", "tu-cancel"],
  );
  // A later non-rejected entry for the same toolCallId overrides an earlier one.
  assert.deepEqual(
    [...rejectedToolCallIdsOf([denied, { ...allowed, toolCallId: "tu-deny" }])],
    [],
  );
});
