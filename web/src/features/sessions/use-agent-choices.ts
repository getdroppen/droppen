/*
 * The agents a session can start on, as the picker shows them: the CLIs, then
 * every configured ACP agent by its own name and mark. The new-session view
 * and a scheduled task offer the same ones.
 */
import { useTranslation } from "react-i18next";
import { cliGlyph } from "@/components/source-icon";
import { checkFailed, TAB_NAME } from "@/features/settings/agents/agents-tabs";
import { useAcpAgents } from "./acp-agent";
import { acpAgentGlyph, useAcpAgentGlyphs } from "./acp-agent-icons";
import type { AgentChoice } from "./agent-select";
import { agentKey, type SessionSource } from "./new-session-flow";

/** The CLIs that are always offered, by their marks and names; then one entry per configured ACP agent. */
const CLI_CHOICES: AgentChoice[] = (["claude", "codex", "agy"] as const).map((source) => ({
  key: source,
  label: TAB_NAME[source],
  glyph: cliGlyph(source),
  group: "cli",
}));

/**
 * What can be picked, and what the pick stands for now that the device has
 * answered. `keep`: the pick is what a saved task runs on, and stays that even
 * when the device no longer has the agent, rather than become another one.
 */
export function useAgentChoices(pickedSource: SessionSource, pickedAcpAgent: string | null, keep = false) {
  const { t } = useTranslation();
  // Every configured ACP agent is an agent of its own here, by its name and
  // mark. A draft may name one since removed, or none (`?agent=acp`): once
  // the list is in, a removed one falls back to Claude Code, and none is the
  // first agent there is.
  const { data: acpList } = useAcpAgents();
  const acpAgents = acpList?.agents ?? [];
  const acpAgent =
    pickedSource !== "acp"
      ? null
      : acpList === undefined || (keep && pickedAcpAgent !== null)
        ? pickedAcpAgent
        : (acpAgents.find((agent) => agent.id === (pickedAcpAgent ?? acpAgents[0]?.id))?.id ?? null);
  const source: SessionSource = pickedSource === "acp" && acpList !== undefined && acpAgent === null ? "claude" : pickedSource;
  // Each CLI runs under its own accounts: a Claude login cannot start a Codex
  // session. An ACP agent runs on its own configuration and has none.
  const acp = source === "acp";
  // An agent whose last check failed is offered in red and can still be
  // picked; picked, the composer says why, with the way to its details.
  const failingWord = (agent: (typeof acpAgents)[number]) =>
    checkFailed(agent.lastCheck) ? t(agent.lastCheck?.state === "not_found" ? "command not found" : "does not start") : null;
  const acpGlyphs = useAcpAgentGlyphs([...acpAgents.map((agent) => agent.id), acpAgent]);
  const choices: AgentChoice[] = [
    ...CLI_CHOICES,
    // Antigravity is a first-class CLI above; hide the legacy ACP entry so it does not appear twice.
    ...acpAgents
      .filter((agent) => agent.id !== "agy")
      .map((agent): AgentChoice => ({
        key: agentKey({ source: "acp", acpAgent: agent.id }),
        label: agent.name,
        glyph: acpAgentGlyph(agent.id, acpGlyphs),
        group: "acp",
        failing: failingWord(agent),
      })),
    // The pick while the list is on its way, so the picker never shows a blank.
    ...(acp && acpAgent && (!acpAgents.some((agent) => agent.id === acpAgent) || (keep && acpAgent === "agy"))
      ? [{ key: agentKey({ source, acpAgent }), label: acpAgent, glyph: acpAgentGlyph(acpAgent, acpGlyphs), group: "acp" as const }]
      : []),
  ];
  const found = acp ? acpAgents.find((agent) => agent.id === acpAgent && checkFailed(agent.lastCheck)) : undefined;
  /** The picked agent, when its last check failed: what the composer says of it. */
  const failing = found?.lastCheck ? { id: found.id, name: found.name, why: failingWord(found), checkedAt: found.lastCheck.checkedAt } : null;
  /** The pick is an agent the device does not have. Only ever so with `keep`. */
  const gone = acp && acpAgent !== null && acpList !== undefined && !acpAgents.some((agent) => agent.id === acpAgent);
  return { source, acpAgent, acp, choices, failing, gone };
}

export type FailingAgent = NonNullable<ReturnType<typeof useAgentChoices>["failing"]>;
