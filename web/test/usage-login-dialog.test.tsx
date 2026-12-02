// UsageLoginDialog lifecycle (DD-700 M1, M2, L6):
// - closing the dialog before verification kills its login terminal so
//   `claude auth login` never holds `ProbeLock` behind a dismissed dialog;
// - closing after verification leaves nothing killed;
// - a 409 on `POST usage-login` shows the actionable reason with Retry + Cancel;
// - a 409 busy on `POST usage-verify` shows a distinct warn note rather than
//   "not logged in yet", and lets retry succeed.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { domTree, installLiveDom, propsOf, until } from "./live-dom.js";

const container = installLiveDom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
const { all, first } = domTree(document.body);

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next
  .use(initReactI18next)
  .init({ lng: "en", resources: {}, keySeparator: false, nsSeparator: false, interpolation: { escapeValue: false } });
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { UsageLoginDialog } = await import("../src/features/settings/account-wizards.js");
type Account = import("../src/features/accounts/use-accounts.js").Account;
type Transport = import("../src/lib/transport/index.js").Transport;

interface Sent {
  method: string;
  path: string;
}

const ACCOUNT: Account = {
  id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
  label: "Alpha",
  kind: "oauth_token",
  provider: "claude",
  usageEnabled: false,
  rotation: true,
  rest: [],
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-01T00:00:00Z",
};

function setupRegistry(handler: (method: string, path: string) => Response): Sent[] {
  const sent: Sent[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      sent.push({ method: request.method, path: url.pathname });
      return handler(request.method, url.pathname);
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
  return sent;
}

function mountDialog(account: Account | null, onOpenChange: (open: boolean) => void) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const root = createRoot(container);
  const render = (acc: Account | null) => {
    root.render(
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <UsageLoginDialog account={acc} onOpenChange={onOpenChange} />
        </MachineProvider>
      </QueryClientProvider>,
    );
  };
  render(account);
  return {
    rerender: render,
    unmount: () => {
      root.unmount();
      queryClient.clear();
    },
  };
}

function findButton(label: string) {
  return all().find((n) => n.tagName === "BUTTON" && (n.textContent ?? "").trim() === label);
}

test("closing UsageLoginDialog before verifying kills its login terminal", async () => {
  const sent = setupRegistry((method, path) => {
    if (method === "POST" && path.endsWith("/usage-login")) {
      return Response.json({ terminalId: "term-abandoned-1" }, { status: 201 });
    }
    if (method === "DELETE" && path === "/api/terminals/term-abandoned-1") {
      return Response.json({ accepted: true }, { status: 200 });
    }
    return Response.json({ error: `unexpected ${method} ${path}` }, { status: 500 });
  });

  const view = mountDialog(ACCOUNT, () => {});
  try {
    await until("verify enabled once terminal starts", () => {
      const verifyBtn = findButton("verify");
      return verifyBtn !== undefined && Boolean(propsOf(verifyBtn).disabled) === false;
    });

    // Dismiss dialog without verifying.
    view.rerender(null);
    await until("closing an unverified dialog kills its login terminal", () =>
      sent.some((r) => r.method === "DELETE" && r.path === "/api/terminals/term-abandoned-1"),
    );
  } finally {
    view.unmount();
  }
});

test("409 on usage-login shows actionable busy error with retry and cancel, and retry succeeds", async () => {
  let startCalls = 0;
  let closed = false;
  const sent = setupRegistry((method, path) => {
    if (method === "POST" && path.endsWith("/usage-login")) {
      startCalls += 1;
      if (startCalls === 1) {
        return Response.json(
          { error: "a background usage or model probe is currently running for this account — wait a few seconds and try again" },
          { status: 409 },
        );
      }
      return Response.json({ terminalId: "term-retried-2" }, { status: 201 });
    }
    if (method === "DELETE") {
      return Response.json({ accepted: true }, { status: 200 });
    }
    return Response.json({ error: `unexpected ${method} ${path}` }, { status: 500 });
  });

  const view = mountDialog(ACCOUNT, (open) => {
    if (!open) closed = true;
  });
  try {
    await until("try again button shown on 409", () => findButton("try again") !== undefined);
    const warn = first((n) => n.getAttribute("data-signal") === "warn");
    assert.ok(warn, "409 lock conflict renders with warn tone");
    assert.match(warn.textContent ?? "", /background usage or model probe/);
    assert.ok(findButton("cancel"), "cancel button offered beside retry");

    // Clicking try again retries POST usage-login and starts the terminal.
    (propsOf(findButton("try again")!).onClick as () => void)();
    await until("retry starts login terminal cleanly", () => {
      const verifyBtn = findButton("verify");
      return verifyBtn !== undefined && Boolean(propsOf(verifyBtn).disabled) === false;
    });
    assert.equal(startCalls, 2);
    assert.equal(closed, false);

    // Unmounting kills the unverified terminal too.
    view.unmount();
    await until("unmounting kills unverified terminal", () =>
      sent.some((r) => r.method === "DELETE" && r.path === "/api/terminals/term-retried-2"),
    );
  } finally {
    view.unmount();
  }
});

test("409 busy on usage-verify shows distinct busy note (not 'not logged in yet') and does not kill on verified close", async () => {
  let verifyCalls = 0;
  let closed = false;
  const sent = setupRegistry((method, path) => {
    if (method === "POST" && path.endsWith("/usage-login")) {
      return Response.json({ terminalId: "term-verify-3" }, { status: 201 });
    }
    if (method === "POST" && path.endsWith("/usage-verify")) {
      verifyCalls += 1;
      if (verifyCalls === 1) {
        return Response.json(
          { error: "the login terminal is still running — finish signing in and verify again" },
          { status: 409 },
        );
      }
      return Response.json({ loggedIn: true, email: "alpha@example.com" }, { status: 200 });
    }
    if (method === "DELETE") {
      return Response.json({ accepted: true }, { status: 200 });
    }
    return Response.json({ error: `unexpected ${method} ${path}` }, { status: 500 });
  });

  const view = mountDialog(ACCOUNT, (open) => {
    if (!open) closed = true;
  });
  try {
    await until("verify enabled", () => {
      const verifyBtn = findButton("verify");
      return verifyBtn !== undefined && Boolean(propsOf(verifyBtn).disabled) === false;
    });

    // First verify gets 409 busy: must NOT say "not logged in yet".
    (propsOf(findButton("verify")!).onClick as () => void)();
    await until("busy warn note shown on 409 verify", () => {
      const warn = first((n) => n.getAttribute("data-signal") === "warn");
      return warn !== undefined && (warn.textContent ?? "").includes("login terminal is still running");
    });
    assert.equal(
      first((n) => (n.textContent ?? "").includes("not logged in yet")),
      undefined,
      "busy lock must not be misrepresented as not logged in",
    );

    // Second verify succeeds and closes dialog without firing DELETE terminal.
    (propsOf(findButton("verify")!).onClick as () => void)();
    await until("dialog closes once verified", () => closed);
    view.rerender(null);
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(
      sent.some((r) => r.method === "DELETE"),
      false,
      "verified close must not kill the terminal",
    );
  } finally {
    view.unmount();
  }
});
