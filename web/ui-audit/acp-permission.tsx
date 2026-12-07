/*
 * An ACP session's composer (`?fixture=acp-permission`): the session composer's
 * own box and pickers (`features/sessions/composer.tsx`) backed by the shared
 * `web/fixtures/` mock server.
 *
 * `&permission=<id>` is the session's stored pick (none by default: the
 * agent's default), `&lang=` the page's language. In Turbo the transcript above
 * the composer says the session's process restarted with the skip-all flag.
 * `&source=claude` draws a Claude Code session's composer instead, with its
 * model's effort ladder and the CLI's own permission modes.
 */
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { ComposerBox } from "@/features/sessions/composer-box";
import { ComposerChoiceChips, useComposerChoice } from "@/features/sessions/composer-controls";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { createTranscriptItem, type TranscriptItem } from "../fixtures/datasets/sessions";
import { mountMockMachine, NO_ATTACHMENTS, noop, renderAuditApp } from "./harness";

type ModelList = components["schemas"]["ModelList"];

const SESSION = "5e0b7d2a-91c4-4f3e-b8a6-2d17c9e40f58";
const AGENT = "agy";
const TS = "2026-11-28T09:12:00.000Z";

/** ACP agent models and permission modes (`GET /api/models?source=acp&acpAgent=agy`). */
const ACP_MODELS: ModelList = {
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
    {
      id: "turbo",
      label: "Turbo",
      description:
        "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks",
      dangerous: true,
    },
  ],
  defaultPermission: "default",
};

/** Claude Code models and full effort ladder (`GET /api/models?source=claude`). */
const CLAUDE_MODELS: ModelList = {
  models: [
    { id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ["low", "medium", "high", "xhigh", "max", "ultra"], defaultEffort: "high" },
    { id: "claude-sonnet-5", label: "Claude Sonnet 5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
  ],
  source: "cache",
};

type FixtureSource = "acp" | "claude";

/** The session's process restarted in Turbo, and a command it then ran unasked, as the transcript draws them. */
const TRACE: TranscriptItem[] = [
  createTranscriptItem({
    role: "system",
    text: "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto",
    turbo: { on: true, flag: "--dangerously-skip-permissions", mode: "auto" },
    timestamp: TS,
  }),
  createTranscriptItem({
    kind: "tool_use",
    toolName: "shell",
    text: "rm -rf build",
    toolUseId: "call-rm",
    detail: "rm -rf build",
    timestamp: TS,
  }),
  createTranscriptItem({ role: "assistant", text: "Done.", timestamp: TS }),
];

function AcpPermissionFixture({ source, trace }: { source: FixtureSource; trace: boolean }) {
  const { t } = useTranslation();
  const choice = useComposerChoice(source, SESSION, null, null, null, source === "acp" ? AGENT : null);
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
            chips={<ComposerChoiceChips source={source} choice={choice} />}
            send={{ disabled: true, label: t("send"), busy: false }}
          />
        </div>
      </div>
    </div>
  );
}

export async function mountAcpPermission(query: URLSearchParams): Promise<void> {
  const source: FixtureSource = query.get("source") === "claude" ? "claude" : "acp";
  const permission = query.get("permission");
  mountMockMachine(
    (state) => {
      state.prefs = { ...state.prefs, composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" };
      state.composerPrefs = {
        defaults: {},
        sessions: permission ? { [`${source}/${SESSION}`]: { permission, updatedAt: "2026-11-28T09:00:00.000Z" } } : {},
      };
      state.modelsBySource = { ...state.modelsBySource, claude: CLAUDE_MODELS, acp: ACP_MODELS };
    },
    { holdSockets: true },
  );
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  renderAuditApp(<AcpPermissionFixture source={source} trace={source === "acp" && permission === "turbo"} />);
}
