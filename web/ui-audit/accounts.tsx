/*
 * Settings › Agents & accounts, the Claude Code tab, as the real page draws it
 * (`?fixture=accounts`, `&theme=light|dark`): the local login and four
 * accounts, against a device that answers with synthetic data only.
 *
 * 1. Work — OAuth, the default, no auto-compact window of its own.
 * 2. Team — OAuth, a 500k window: the estimate beside it.
 * 3. Relay — an env block that sets `CLAUDE_CODE_AUTO_COMPACT_WINDOW` itself:
 *    the field greyed out, with why.
 * 4. Gateway — an env block that declares `CLAUDE_CODE_MAX_CONTEXT_TOKENS`,
 *    and an 800k window it caps.
 * 5. Spare — an env block that sets the variable itself over a 500k window
 *    saved before it did: shown as not in use, with a way to clear it.
 *
 * A PATCH is answered as the server stores it, or, with `&server=old`, as a
 * device too old for the setting answers: the account as it was. The audit
 * types into the boxes for the warning, saved and error states.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import { createRoot } from "react-dom/client";
import { AccountsSection } from "@/features/settings/accounts-section";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { ICON_CONTEXT } from "@/lib/icon";
import { MachineProvider } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";

const created = "2026-10-01T00:00:00Z";
const account = (id: string, label: string, extra: Record<string, unknown> = {}) => ({
  id, label, kind: "oauth_token", provider: "claude", usageEnabled: false, rotation: true, rest: [],
  createdAt: created, updatedAt: created, ...extra,
});
const block = (keys: string[]) => ({ kind: "env", rotation: false, envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", ...keys] });

const ACCOUNTS = {
  defaultAccountId: "a0000000-0000-4000-8000-000000000001",
  defaultCodexAccountId: null,
  local: { claude: { state: "signed_in", rest: [], isDefault: false }, codex: { state: "unknown", rest: [], isDefault: false } },
  accounts: [
    account("a0000000-0000-4000-8000-000000000001", "Work"),
    account("a0000000-0000-4000-8000-000000000002", "Team", { autoCompactWindow: 500_000 }),
    account("a0000000-0000-4000-8000-000000000003", "Relay", block(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"])),
    account("a0000000-0000-4000-8000-000000000004", "Gateway", { ...block(["CLAUDE_CODE_MAX_CONTEXT_TOKENS"]), autoCompactWindow: 800_000 }),
    account("a0000000-0000-4000-8000-000000000005", "Spare", { ...block(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]), autoCompactWindow: 500_000 }),
  ],
};

function accountsDevice(oldServer: boolean): Transport {
  const answers: Record<string, unknown> = {
    "/api/accounts": ACCOUNTS,
    "/api/accounts/start": { accountId: ACCOUNTS.defaultAccountId, reason: "default", model: null, placed: true },
    "/api/accounts/limit-events": { events: [] },
    "/api/stats/quota": { accounts: [], claude: null, codex: null },
    "/api/settings": { claudeDir: "/home/studio/.claude", claudeManagedDir: "/home/studio/.local/share/remote-hand/instances/default/claude" },
    "/api/models": { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    "/api/composer-prefs": { defaults: {}, sessions: {} },
  };
  return {
    fetch: async (request: Request) => {
      const path = new URL(request.url).pathname;
      if (request.method === "PATCH" && path.startsWith("/api/accounts/")) {
        const { autoCompactWindow } = (await request.json()) as { autoCompactWindow?: number | null };
        const index = ACCOUNTS.accounts.findIndex((a) => a.id === path.slice("/api/accounts/".length));
        if (index < 0) return Response.json({ error: "account not found" }, { status: 404 });
        if (oldServer) return Response.json(ACCOUNTS.accounts[index]);
        const { autoCompactWindow: _was, ...rest } = ACCOUNTS.accounts[index] as Record<string, unknown>;
        const updated = autoCompactWindow == null ? rest : { ...rest, autoCompactWindow };
        ACCOUNTS.accounts[index] = updated as (typeof ACCOUNTS.accounts)[number];
        return Response.json(updated);
      }
      const answer = answers[path];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path: string) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

export async function mountAccounts(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  setShell("local", LOCAL);
  openMachine(LOCAL, accountsDevice(query.get("server") === "old"), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const router = createRouter({
    routeTree: createRootRoute(),
    history: createMemoryHistory({ initialEntries: ["/settings/accounts"] }),
  });
  await router.load();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={queryClient}>
      <IconContext.Provider value={ICON_CONTEXT}>
        <RouterContextProvider router={router}>
          <MachineProvider machine={LOCAL}>
            <div data-fixture-root="" className="@container/settings mx-auto max-w-3xl border-x border-border bg-bg">
              <AccountsSection provider="claude" />
            </div>
          </MachineProvider>
        </RouterContextProvider>
      </IconContext.Provider>
    </QueryClientProvider>,
  );
}
