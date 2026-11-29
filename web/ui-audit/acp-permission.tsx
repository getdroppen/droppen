/*
 * An ACP session's composer (`?fixture=acp-permission`): the session composer's
 * own box and pickers (`features/sessions/composer.tsx`) for a session on
 * Antigravity, whose modes the device lists as `GET /api/models` does — the
 * agent's own, as its ACP handshake publishes them, then Droppen's Turbo.
 * `&permission=<id>` is the session's stored pick (none by default: the
 * agent's default), `&lang=` the page's language. In Turbo the transcript above
 * the composer says the session's process restarted with the skip-all flag. The
 * runner opens the permission picker. The device answers the composer's reads
 * with synthetic data only.
 */
import { createRoot } from "react-dom/client";
import { useTranslation } from "react-i18next";
import { ComposerBox, type ComposerAttachments } from "@/features/sessions/composer-box";
import { ComposerChoiceChips, useComposerChoice } from "@/features/sessions/composer-controls";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import type { components } from "@/api/schema";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { MachineProvider } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";

const SESSION = "5e0b7d2a-91c4-4f3e-b8a6-2d17c9e40f58";
const AGENT = "agy";
const noop = () => undefined;
const NO_ATTACHMENTS = { attachments: [], addFiles: noop, remove: noop, clear: noop, take: () => [], putBack: noop, anyUploading: false, anyFailed: false } as unknown as ComposerAttachments;

/** What the device lists for Antigravity (`GET /api/models?source=acp&acpAgent=agy`). */
const AGY_MODELS = {
  models: [
    { id: "gemini-4-neon", label: "Gemini 4 Neon", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ["low", "medium", "high"], defaultEffort: "high" },
  ],
  source: "cache",
  permissions: [
    { id: "default", label: "Default" },
    { id: "accept-edits", label: "Accept edits" },
    { id: "auto", label: "Auto" },
    { id: "plan", label: "Plan" },
    { id: "turbo", label: "Turbo", description: "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks", dangerous: true },
  ],
  defaultPermission: "default",
};

function device(permission: string | null): Transport {
  const answers: Record<string, unknown> = {
    "/api/prefs": { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" },
    "/api/composer-prefs": {
      defaults: {},
      sessions: permission ? { [`acp/${SESSION}`]: { permission, updatedAt: "2026-11-28T09:00:00.000Z" } } : {},
    },
    "/api/models": AGY_MODELS,
  };
  return {
    fetch: async (request: Request) => {
      const answer = answers[new URL(request.url).pathname];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path: string) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

type TranscriptItem = components["schemas"]["TranscriptItem"];
const row = (over: Partial<TranscriptItem>): TranscriptItem => ({
  role: "assistant",
  kind: "text",
  text: "",
  detail: null,
  isError: false,
  meta: null,
  question: null,
  timestamp: "2026-11-28T09:12:00.000Z",
  toolName: null,
  truncated: false,
  ...over,
});
/** The session's process restarted in Turbo, and a command it then ran unasked, as the transcript draws them. */
const TRACE: TranscriptItem[] = [
  row({
    role: "system",
    text: "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto",
    turbo: { on: true, flag: "--dangerously-skip-permissions", mode: "auto" },
  }),
  row({ kind: "tool_use", toolName: "shell", text: "rm -rf build", toolUseId: "call-rm", detail: "rm -rf build" }),
  row({ role: "assistant", text: "Done." }),
];

function AcpPermissionFixture({ trace }: { trace: boolean }) {
  const { t } = useTranslation();
  const choice = useComposerChoice("acp", SESSION, null, null, null, AGENT);
  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col justify-end">
      {trace && (
        <div data-audit-row="transcript">
          {TRACE.map((item, n) => (
            <ItemBlock key={n} item={item} />
          ))}
        </div>
      )}
      <div data-audit-row="composer" className="pb-safe shrink-0 border-t border-border bg-panel">
        <div className="px-3 pt-0 pb-3 max-md:px-2 max-md:pb-2">
          <ComposerBox
            attachments={NO_ATTACHMENTS}
            text=""
            onText={noop}
            placeholder={t("send a message to this session…")}
            onSubmit={noop}
            chips={<ComposerChoiceChips source="acp" choice={choice} />}
            send={{ disabled: true, label: t("send"), busy: false }}
          />
        </div>
      </div>
    </div>
  );
}

export async function mountAcpPermission(query: URLSearchParams): Promise<void> {
  setShell("local", LOCAL);
  openMachine(LOCAL, device(query.get("permission")), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: noop,
    hold: () => noop,
    dispose: noop,
  });
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
  createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MachineProvider machine={LOCAL}>
        <AcpPermissionFixture trace={query.get("permission") === "turbo"} />
      </MachineProvider>
    </QueryClientProvider>,
  );
}
