/*
 * Settings › Agents & accounts:
 *
 * - Page header with total managed account count, page-wide status signals
 *   (red "cannot run", amber "need you"), and the page's sole primary `+ add`
 *   button opening the two-step type picker modal (Claude Code OAuth, Claude
 *   Code env, Codex env, ACP agent).
 * - Compact 2-row "Default for new sessions" bar (Claude Code & Codex) above a
 *   single unified, browser-locally sortable list of all managed accounts with
 *   a fixed leading type column.
 * - Shared collapsible CLI limit log strip right beneath the account list.
 * - ACP agents card grid and Instant chat (API provider) sections below.
 * - Deep links (`?provider=claude|codex|acp|chat`, legacy `?tab=`, `&agent=`)
 *   highlight or scroll to the target with cold-start `useLayoutEffect`
 *   re-alignment cancelled on any user-initiated scroll.
 */
import { PlusIcon, RobotIcon } from "@phosphor-icons/react";
import { useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMachineNavigate } from "@/app/machine-route";
import { GlyphIcon } from "@/components/glyph";
import { SettingsPage } from "@/features/settings/settings-page";
import { SourceIcon } from "@/components/source-icon";
import { Button } from "@/components/ui/button";
import { CLI_PROVIDERS, isCliProvider } from "@/features/accounts/providers";
import { useAccounts, useLocalAccountSupport, useQuota, type AccountProvider } from "@/features/accounts/use-accounts";
import { useAcpAgents } from "@/features/sessions/acp-agent";
import { ACP_GLYPH } from "@/features/sessions/acp-agent-icons";
import { SettingsHeader } from "@/features/settings/layout";
import { SectionSignals } from "@/features/settings/section-signals";
import { AccountsSection } from "@/features/settings/accounts-section";
import type { AddAccountStep } from "@/features/settings/add-account-modal";
import { ChatProviderSection } from "@/features/settings/chat-provider-section";
import { LimitEventsPanel } from "@/features/settings/limit-events-panel";
import { cn } from "@/lib/cn";
import { useMachineSettings } from "@/lib/machines/queries";
import { AcpTab } from "./acp-tab";
import {
  accountsSignal,
  acpSignal,
  agentsSearch,
  combineSignals,
  NO_SIGNAL,
  TAB_NAME,
  targetProvider,
  type AgentsProvider,
  type TabSignal,
} from "./agents-tabs";

function ProviderIcon({ provider, className }: { provider: AgentsProvider; className?: string }) {
  if (provider === "chat") return <RobotIcon className={className} />;
  if (provider === "acp") return <GlyphIcon glyph={ACP_GLYPH} className={className} />;
  return <SourceIcon source={provider} className={className} />;
}

function useProviderTitle() {
  const { t } = useTranslation();
  return (provider: AgentsProvider) => {
    if (provider === "chat") return t("Instant chat");
    return TAB_NAME[provider];
  };
}

/** Shared page header: title, account count, combined signals, and the sole primary `+ add` action. */
export function AgentsPageHeader({
  countText,
  signal,
  onAdd,
}: {
  countText?: string | null;
  signal: TabSignal;
  onAdd: () => void;
}) {
  const { t } = useTranslation();
  const hasSignals = signal.danger > 0 || signal.warn > 0;
  return (
    <SettingsHeader
      data-agents-header=""
      headingId="provider-heading-accounts"
      title={t("agents & accounts")}
      count={
        countText ? (
          <span data-accounts-count="" className="font-mono text-2xs tabular-nums text-faint">
            {countText}
          </span>
        ) : null
      }
      signal={hasSignals ? <SectionSignals signal={signal} /> : null}
      actions={
        <Button variant="primary" data-add-entry="" onClick={onAdd} className="shrink-0">
          <PlusIcon className="size-3.5" />
          {t("add")}
        </Button>
      }
      pinActionOnMobile
    />
  );
}

/** Shared section header introducing lower blocks (ACP and Instant chat) on the page. */
export function ProviderSectionHeader({
  provider,
  countText,
  signal,
  className,
}: {
  provider: AgentsProvider;
  countText?: string | null;
  signal: TabSignal;
  className?: string;
}) {
  const titleOf = useProviderTitle();
  return (
    <SettingsHeader
      data-provider-header={provider}
      headingId={`provider-heading-${provider}`}
      icon={<ProviderIcon provider={provider} className="size-4 shrink-0 text-fg" />}
      title={titleOf(provider)}
      count={
        countText ? (
          <span data-provider-count="" className="font-mono text-2xs tabular-nums text-faint">
            {countText}
          </span>
        ) : null
      }
      signal={<SectionSignals signal={signal} />}
      className={cn("mb-2", className)}
    />
  );
}

/** One standalone provider section below the unified account list (ACP or Instant chat). */
export function ProviderSection({
  provider,
  countText,
  signal,
  className,
  children,
}: {
  provider: AgentsProvider;
  countText?: string | null;
  signal: TabSignal;
  className?: string;
  children?: ReactNode;
}) {
  return (
    <section
      id={`provider-${provider}`}
      data-provider-section={provider}
      aria-labelledby={`provider-heading-${provider}`}
      className={className}
    >
      <ProviderSectionHeader provider={provider} countText={countText} signal={signal} />
      {children}
    </section>
  );
}

function findAcpCard(agentId: string): HTMLElement | null {
  for (const el of document.querySelectorAll<HTMLElement>("[data-acp-card]")) {
    if (el.getAttribute("data-acp-card") === agentId) return el;
  }
  return null;
}

const SCROLL_KEYS = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);

export function AgentsSection() {
  const { t } = useTranslation();
  const search = useSearch({ strict: false }) as { provider?: string; tab?: string; agent?: string; add?: string };
  const navigate = useMachineNavigate();
  const target = targetProvider(search);
  const openAgent = search.agent ?? null;
  const requestedAdd: AddAccountStep | null =
    search.add === "claude-env" || search.add === "codex-env" ? search.add : null;

  const [addModalOpen, setAddModalOpen] = useState(requestedAdd !== null);
  const [addModalInitialStep, setAddModalInitialStep] = useState<AddAccountStep>(requestedAdd ?? "pick");
  const [acpAddRequest, setAcpAddRequest] = useState(0);
  const [highlightedProvider, setHighlightedProvider] = useState<AccountProvider | null>(
    isCliProvider(target) ? target : null,
  );

  const containerRef = useRef<HTMLDivElement>(null);
  const handledTargetRef = useRef<string | null>(null);
  const scrolledAgentRef = useRef<string | null>(null);
  const returnFocusAgentRef = useRef<string | null>(null);
  const pendingColdAlignRef = useRef<AgentsProvider | null>(null);
  const alignedReadyRef = useRef({ accounts: false, settings: false, acp: false });
  const expectedScrollTopRef = useRef<number | null>(null);
  const userScrolledRef = useRef(false);

  const accountsQuery = useAccounts();
  const { data: accounts } = accountsQuery;
  const settingsQuery = useMachineSettings();
  const { data: quota } = useQuota();
  const acpQuery = useAcpAgents();
  const { data: acp } = acpQuery;

  const acpSig = acpSignal(acp?.agents);
  const localSupport = useLocalAccountSupport({ serverVersion: settingsQuery.data?.serverVersion });
  const legacyAccounts = localSupport.ready && !localSupport.supported;
  const totalSignal = combineSignals(
    ...CLI_PROVIDERS.map((p) => accountsSignal(accounts, quota, p, undefined, legacyAccounts)),
    acpSig,
  );

  const accountsReady = Boolean(accounts);
  const settingsReady = Boolean(settingsQuery.data);
  const acpReady = Boolean(acp);

  const getScrollRoot = useCallback(
    () =>
      containerRef.current?.closest("[data-settings-page]") ??
      containerRef.current?.closest("[data-sheet]")?.parentElement ??
      null,
    [],
  );

  const recordAlignedScrollTop = useCallback(() => {
    const scrollRoot = getScrollRoot();
    expectedScrollTopRef.current = scrollRoot ? scrollRoot.scrollTop : null;
  }, [getScrollRoot]);

  const cancelColdAlign = useCallback(() => {
    userScrolledRef.current = true;
    pendingColdAlignRef.current = null;
    expectedScrollTopRef.current = null;
  }, []);

  const focusAndScrollTarget = useCallback((provider: AgentsProvider, { focusTarget }: { focusTarget: boolean }) => {
    if (isCliProvider(provider)) {
      const row = document.getElementById(`default-row-${provider}`);
      const firstAccount = document.querySelector<HTMLElement>(`[data-account-row][data-provider="${provider}"]`);
      const anchor = row ?? firstAccount ?? document.getElementById("provider-accounts");
      anchor?.scrollIntoView?.({ behavior: "auto", block: "nearest" });
      if (focusTarget) {
        (row ?? document.getElementById("provider-heading-accounts"))?.focus?.({ preventScroll: true });
      }
      return;
    }
    const section = document.getElementById(`provider-${provider}`);
    section?.scrollIntoView?.({ behavior: "auto", block: "start" });
    if (focusTarget) {
      document.getElementById(`provider-heading-${provider}`)?.focus?.({ preventScroll: true });
    }
  }, []);

  // Honor deep links (`?provider=…`, legacy `?tab=…`, `&agent=…`):
  // - claude / codex highlight and focus that CLI's default row (and first matching account)
  // - acp / chat scroll to and focus their section heading
  useLayoutEffect(() => {
    if (!target) {
      handledTargetRef.current = null;
      pendingColdAlignRef.current = null;
      expectedScrollTopRef.current = null;
      setHighlightedProvider(null);
      return;
    }
    const key = `${target}:${openAgent ?? ""}`;
    if (handledTargetRef.current === key) return;
    handledTargetRef.current = key;
    userScrolledRef.current = false;
    setHighlightedProvider(isCliProvider(target) ? target : null);
    focusAndScrollTarget(target, { focusTarget: !(target === "acp" && openAgent) });

    // On a cold start, queries above the target may still be in flight and
    // shift the target down (or mount the default bar) once they paint.
    const aboveStillLoading =
      accountsQuery.isPending ||
      settingsQuery.isPending ||
      (target === "chat" && acpQuery.isPending);
    pendingColdAlignRef.current = aboveStillLoading ? target : null;
    alignedReadyRef.current = { accounts: accountsReady, settings: settingsReady, acp: acpReady };
    if (aboveStillLoading) recordAlignedScrollTop();
    else expectedScrollTopRef.current = null;
  }, [
    target,
    openAgent,
    focusAndScrollTarget,
    recordAlignedScrollTop,
    accountsQuery.isPending,
    settingsQuery.isPending,
    acpQuery.isPending,
    accountsReady,
    settingsReady,
    acpReady,
  ]);

  // Re-align a cold-started deep link before paint when async data above resolves.
  useLayoutEffect(() => {
    const pending = pendingColdAlignRef.current;
    if (!pending || userScrolledRef.current) return;
    const prev = alignedReadyRef.current;
    const changed =
      (accountsReady && !prev.accounts) ||
      (settingsReady && !prev.settings) ||
      (pending === "chat" && acpReady && !prev.acp);
    if (changed) {
      alignedReadyRef.current = { accounts: accountsReady, settings: settingsReady, acp: acpReady };
      if (pending === "acp" && openAgent) {
        const card = findAcpCard(openAgent);
        if (card) card.scrollIntoView?.({ block: "center" });
        else focusAndScrollTarget("acp", { focusTarget: false });
      } else {
        // When `claude`/`codex` default rows just mounted after cold-start loading,
        // move focus onto the specific default row only if focus has not already
        // moved elsewhere (e.g., user tabbed away while accounts were loading).
        const active = document.activeElement;
        const focusAtFallback =
          !active || active === document.body || active.id === "provider-heading-accounts";
        const focusRow = isCliProvider(pending) && focusAtFallback;
        focusAndScrollTarget(pending, { focusTarget: focusRow });
      }
      recordAlignedScrollTop();
    }
    const aboveSettled =
      !accountsQuery.isPending &&
      !settingsQuery.isPending &&
      (pending !== "chat" || !acpQuery.isPending);
    if (aboveSettled) {
      pendingColdAlignRef.current = null;
      expectedScrollTopRef.current = null;
    }
  }, [
    accountsReady,
    settingsReady,
    acpReady,
    accountsQuery.isPending,
    settingsQuery.isPending,
    acpQuery.isPending,
    openAgent,
    focusAndScrollTarget,
    recordAlignedScrollTop,
  ]);

  // Honor deep links (`?add=claude-env` / `?add=codex-env`) that jump directly
  // from a signed-out local login notice into the matching `env` account form.
  useEffect(() => {
    if (!requestedAdd) return;
    setAddModalInitialStep(requestedAdd);
    setAddModalOpen(true);
    const provider = requestedAdd === "codex-env" ? "codex" : "claude";
    void navigate({ to: "/settings", search: agentsSearch(target ?? provider), replace: true });
  }, [requestedAdd, target, navigate]);

  // Clear deep-link highlight after a brief moment so it does not linger forever.
  useEffect(() => {
    if (!highlightedProvider) return;
    const timer = setTimeout(() => setHighlightedProvider(null), 4_000);
    return () => clearTimeout(timer);
  }, [highlightedProvider]);

  // When an address names an ACP agent (`&agent=<id>`), scroll its card into view once loaded.
  useLayoutEffect(() => {
    if (!openAgent) {
      scrolledAgentRef.current = null;
      return;
    }
    if (!acp) return;
    if (scrolledAgentRef.current === openAgent) return;
    scrolledAgentRef.current = openAgent;
    const card = findAcpCard(openAgent);
    if (card) {
      card.scrollIntoView?.({ block: "center" });
      if (pendingColdAlignRef.current) recordAlignedScrollTop();
    } else {
      document.getElementById("provider-heading-acp")?.focus?.({ preventScroll: true });
    }
  }, [openAgent, acp, recordAlignedScrollTop]);

  // Return keyboard focus to the ACP card button after its details dialog closes.
  useEffect(() => {
    if (openAgent || !returnFocusAgentRef.current) return;
    const closing = returnFocusAgentRef.current;
    returnFocusAgentRef.current = null;
    findAcpCard(closing)?.querySelector<HTMLElement>("button")?.focus?.({ preventScroll: true });
  }, [openAgent]);

  // Cancel cold-start re-alignment on any user-initiated scroll (wheel, touch,
  // scrollbar drag, keyboard scroll keys, or scrollTop moving away from our offset).
  useEffect(() => {
    const scrollRoot = getScrollRoot();
    if (!scrollRoot) return;
    const onScroll = () => {
      if (
        pendingColdAlignRef.current &&
        expectedScrollTopRef.current !== null &&
        Math.abs(scrollRoot.scrollTop - expectedScrollTopRef.current) > 2
      ) {
        cancelColdAlign();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (SCROLL_KEYS.has(event.key)) cancelColdAlign();
    };
    scrollRoot.addEventListener("scroll", onScroll, { passive: true });
    scrollRoot.addEventListener("wheel", cancelColdAlign, { passive: true });
    scrollRoot.addEventListener("touchstart", cancelColdAlign, { passive: true });
    scrollRoot.addEventListener("pointerdown", cancelColdAlign, { passive: true });
    window.addEventListener("keydown", onKeyDown, { passive: true });
    return () => {
      scrollRoot.removeEventListener("scroll", onScroll);
      scrollRoot.removeEventListener("wheel", cancelColdAlign);
      scrollRoot.removeEventListener("touchstart", cancelColdAlign);
      scrollRoot.removeEventListener("pointerdown", cancelColdAlign);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [getScrollRoot, cancelColdAlign]);

  const onOpenAgent = (agent: string | null) => {
    returnFocusAgentRef.current = !agent ? openAgent : null;
    pendingColdAlignRef.current = null;
    expectedScrollTopRef.current = null;
    handledTargetRef.current = `acp:${agent ?? ""}`;
    scrolledAgentRef.current = agent;
    void navigate({ to: "/settings", search: agentsSearch("acp", agent), replace: true });
  };

  const totalAccountsText = !accounts
    ? null
    : accounts.accounts.length === 0
      ? t("no accounts yet")
      : accounts.accounts.length === 1
        ? t("1 account")
        : t("{{n}} accounts", { n: accounts.accounts.length });

  const acpCountText = !acp
    ? null
    : acp.agents.length === 0
      ? t("no ACP agents yet")
      : acp.agents.length === 1
        ? t("1 agent")
        : t("{{n}} agents", { n: acp.agents.length });

  return (
    <SettingsPage>
      <div ref={containerRef} className="flex flex-col gap-6">
        <AgentsPageHeader
          countText={totalAccountsText}
          signal={totalSignal}
          onAdd={() => {
            setAddModalInitialStep("pick");
            setAddModalOpen(true);
          }}
        />
        <section
          id="provider-accounts"
          data-provider-section="accounts"
          aria-labelledby="provider-heading-accounts"
        >
          <AccountsSection
            embedded
            showLimitLog={false}
            highlightedProvider={highlightedProvider}
            addModalOpen={addModalOpen}
            addModalInitialStep={addModalInitialStep}
            onAddModalOpenChange={(open) => {
              setAddModalOpen(open);
              if (!open) setAddModalInitialStep("pick");
            }}
            onSelectAcp={() => setAcpAddRequest((n) => n + 1)}
          />
        </section>
        {accounts && (
          <LimitEventsPanel
            accounts={accounts.accounts}
            scope={t("Claude Code, Codex & Antigravity")}
            className="mt-0"
          />
        )}
        <ProviderSection provider="acp" countText={acpCountText} signal={acpSig} className="border-b-0">
          <AcpTab openAgent={openAgent} onOpenAgent={onOpenAgent} embedded addRequest={acpAddRequest} />
        </ProviderSection>
        <ProviderSection provider="chat" countText={t("API provider")} signal={NO_SIGNAL} className="border-b-0">
          <ChatProviderSection />
        </ProviderSection>
      </div>
    </SettingsPage>
  );
}
