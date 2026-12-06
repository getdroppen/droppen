/*
 * Settings › Agents & accounts: what a new session can run on and under
 * which login, laid out on one sheet with a section per provider — Claude
 * Code, Codex (with the shared CLI limit log beneath), ACP agents, and
 * Instant chat (API provider). (The section's id stays `accounts`, so old
 * links still land here.)
 *
 * - A sticky 36px directory bar at the top jumps to any provider section and
 *   shows compact attention counts so long pages (especially on phones) stay
 *   easy to navigate. The sheet's scroll container carries `scroll-pt-9` so
 *   focused controls (Tab / Shift+Tab) and deep-linked headings are never
 *   hidden behind the sticky bar.
 * - Each provider section header carries its icon, title, count/subtitle, and
 *   explicit status signals (red "cannot run", amber "need you") so problems
 *   are visible at a glance without hovering.
 * - Deep links (`?section=accounts&provider=claude|codex|acp|chat`, legacy
 *   `&tab=claude|codex|acp`, and `&agent=<id>`) scroll and focus the target
 *   section or ACP agent card (opening its details dialog when `agent` is
 *   named), and re-align if above-fold async data finishes loading on a cold
 *   start before the user scrolls.
 */
import { RobotIcon } from "@phosphor-icons/react";
import { useQuery } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMachineNavigate } from "@/app/machine-route";
import { GlyphIcon } from "@/components/glyph";
import { Sheet } from "@/components/sheet";
import { SourceIcon } from "@/components/source-icon";
import { accountsForProvider, useAccounts, useQuota, type AccountProvider } from "@/features/accounts/use-accounts";
import { useAcpAgents } from "@/features/sessions/acp-agent";
import { ACP_GLYPH } from "@/features/sessions/acp-agent-icons";
import { AccountsSection } from "@/features/settings/accounts-section";
import { ChatProviderSection } from "@/features/settings/chat-provider-section";
import { LimitEventsPanel } from "@/features/settings/limit-events-panel";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { AcpTab } from "./acp-tab";
import {
  accountsSignal,
  acpSignal,
  AGENTS_PROVIDERS,
  agentsSearch,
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
  return (provider: AgentsProvider) => (provider === "chat" ? t("Instant chat") : TAB_NAME[provider]);
}

/** Compact square and count for the sticky directory bar; hidden when nothing needs attention. */
export function SignalCount({ signal }: { signal: TabSignal }) {
  const { t } = useTranslation();
  const tone = signal.danger > 0 ? "danger" : signal.warn > 0 ? "warn" : null;
  if (!tone) return null;
  const parts = [
    signal.danger > 0 ? t("{{n}} cannot run", { n: signal.danger }) : null,
    signal.warn > 0 ? t("{{n}} need you", { n: signal.warn }) : null,
  ].filter(Boolean);
  return (
    <span
      data-signal={tone === "danger" ? "failed" : "warn"}
      title={parts.join(" · ")}
      aria-label={parts.join(" · ")}
      className="flex items-center gap-1 font-mono text-2xs text-muted tabular-nums"
    >
      <span aria-hidden="true" className={cn("size-[7px] shrink-0", tone === "danger" ? "bg-danger" : "bg-warn")} />
      {signal.danger + signal.warn}
    </span>
  );
}

/** Explicit section-header signals: both red "cannot run" and amber "need you" when present. */
export function SectionSignals({ signal }: { signal: TabSignal }) {
  const { t } = useTranslation();
  if (signal.danger === 0 && signal.warn === 0) return null;
  return (
    <div data-section-signals="" className="flex flex-wrap items-center gap-x-3 gap-y-1">
      {signal.danger > 0 && (
        <span
          data-signal="failed"
          className="inline-flex items-center gap-1.5 font-mono text-2xs tabular-nums text-danger"
        >
          <span aria-hidden="true" className="size-[7px] shrink-0 bg-danger" />
          {t("{{n}} cannot run", { n: signal.danger })}
        </span>
      )}
      {signal.warn > 0 && (
        <span
          data-signal="warn"
          className="inline-flex items-center gap-1.5 font-mono text-2xs tabular-nums text-warn-fg"
        >
          <span aria-hidden="true" className="size-[7px] shrink-0 bg-warn" />
          {t("{{n}} need you", { n: signal.warn })}
        </span>
      )}
    </div>
  );
}

/** Sticky quick-jump anchor bar at the top of the sheet. */
export function AgentsJumpBar({
  active,
  onJump,
  signals,
}: {
  active: AgentsProvider;
  onJump: (provider: AgentsProvider) => void;
  signals: Record<AgentsProvider, TabSignal>;
}) {
  const { t } = useTranslation();
  const titleOf = useProviderTitle();
  const navRef = useRef<HTMLElement>(null);

  // If the bar overflows horizontally on a narrow or enlarged viewport, keep
  // the active anchor inside the bar's visible edge without touching page scroll.
  useEffect(() => {
    const nav = navRef.current;
    if (!nav || nav.scrollWidth <= nav.clientWidth) return;
    const anchor = nav.querySelector<HTMLElement>(`[data-provider-jump="${active}"]`);
    if (!anchor) return;
    const navRect = nav.getBoundingClientRect();
    const anchorRect = anchor.getBoundingClientRect();
    const pad = 12;
    let nextLeft: number | null = null;
    if (anchorRect.left < navRect.left + pad) {
      nextLeft = Math.max(0, nav.scrollLeft + (anchorRect.left - (navRect.left + pad)));
    } else if (anchorRect.right > navRect.right - pad) {
      nextLeft = nav.scrollLeft + (anchorRect.right - (navRect.right - pad));
    }
    if (nextLeft === null) return;
    if (typeof nav.scrollTo === "function") {
      nav.scrollTo({ left: nextLeft, behavior: prefersReducedMotion() ? "auto" : "smooth" });
    } else {
      nav.scrollLeft = nextLeft;
    }
  }, [active]);

  return (
    <nav
      ref={navRef}
      data-provider-nav=""
      aria-label={t("agents & accounts")}
      className="sticky top-0 z-10 flex h-9 items-stretch gap-3 overflow-x-auto border-b border-border bg-bg px-3 sm:gap-4"
    >
      {AGENTS_PROVIDERS.map((provider) => {
        const current = active === provider;
        return (
          <a
            key={provider}
            href={`#provider-${provider}`}
            data-provider-jump={provider}
            aria-current={current ? "location" : undefined}
            onClick={(event) => {
              event.preventDefault();
              onJump(provider);
            }}
            className={cn(
              "flex shrink-0 items-center gap-1.5 whitespace-nowrap px-0.5 text-xs font-medium transition-colors select-none",
              current ? "text-fg shadow-[inset_0_-2px_0_0_var(--color-fg)]" : "text-muted hover:text-fg",
            )}
          >
            <ProviderIcon provider={provider} className="hidden size-3.5 shrink-0 sm:block" />
            <span>{titleOf(provider)}</span>
            <SignalCount signal={signals[provider]} />
          </a>
        );
      })}
    </nav>
  );
}

/** Full-bleed section header separating each provider on the unified page. */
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
    <header
      data-provider-header={provider}
      className={cn(
        "flex min-h-11 flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-b border-border px-3 pt-4 pb-2.5",
        className,
      )}
    >
      <div className="flex min-w-0 items-center gap-2">
        <ProviderIcon provider={provider} className="size-4 shrink-0 text-fg" />
        <h2
          id={`provider-heading-${provider}`}
          tabIndex={-1}
          className="text-sm font-semibold leading-5 text-fg outline-offset-2"
        >
          {titleOf(provider)}
        </h2>
        {countText && (
          <span data-provider-count="" className="font-mono text-2xs tabular-nums text-faint">
            {countText}
          </span>
        )}
      </div>
      <SectionSignals signal={signal} />
    </header>
  );
}

/** One provider's full section on the sheet: anchor target, header, and body. */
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
      className={cn("border-b border-border", className)}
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

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export function AgentsSection() {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const search = useSearch({ strict: false }) as { provider?: string; tab?: string; agent?: string };
  const navigate = useMachineNavigate();
  const target = targetProvider(search);
  const openAgent = search.agent ?? null;
  const [active, setActive] = useState<AgentsProvider>(target ?? "claude");
  const [addingProvider, setAddingProvider] = useState<AccountProvider | null>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const handledTargetRef = useRef<string | null>(null);
  const scrolledAgentRef = useRef<string | null>(null);
  const returnFocusAgentRef = useRef<string | null>(null);
  const pendingColdAlignRef = useRef<AgentsProvider | null>(null);
  const alignedReadyRef = useRef({ accounts: false, settings: false, acp: false });
  const expectedScrollTopRef = useRef<number | null>(null);
  const userScrolledRef = useRef(false);
  const lockUntilRef = useRef(0);

  const accountsQuery = useAccounts();
  const { data: accounts } = accountsQuery;
  const settingsQuery = useQuery({
    queryKey: mq(machine, "settings"),
    queryFn: async () => (await api.GET("/api/settings")).data,
    staleTime: 5 * 60_000,
  });
  const { data: quota } = useQuota();
  const acpQuery = useAcpAgents();
  const { data: acp } = acpQuery;
  const signals: Record<AgentsProvider, TabSignal> = {
    claude: accountsSignal(accounts, quota, "claude"),
    codex: accountsSignal(accounts, quota, "codex"),
    acp: acpSignal(acp?.agents),
    chat: NO_SIGNAL,
  };

  const accountsReady = Boolean(accounts);
  const settingsReady = Boolean(settingsQuery.data);
  const acpReady = Boolean(acp);

  const getScrollRoot = useCallback(
    () => containerRef.current?.closest("[data-sheet]")?.parentElement ?? null,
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

  const scrollToProvider = useCallback((provider: AgentsProvider, { smooth, focusHeading }: { smooth: boolean; focusHeading: boolean }) => {
    const section = document.getElementById(`provider-${provider}`);
    section?.scrollIntoView?.({ behavior: smooth && !prefersReducedMotion() ? "smooth" : "auto", block: "start" });
    if (focusHeading) {
      const heading = document.getElementById(`provider-heading-${provider}`);
      heading?.focus?.({ preventScroll: true });
    }
  }, []);

  // Honor deep links (`?provider=…`, legacy `?tab=…`, `&agent=…`) by scrolling
  // and moving focus to the target section once per address change.
  useLayoutEffect(() => {
    if (!target) {
      handledTargetRef.current = null;
      pendingColdAlignRef.current = null;
      expectedScrollTopRef.current = null;
      return;
    }
    const key = `${target}:${openAgent ?? ""}`;
    if (handledTargetRef.current === key) return;
    handledTargetRef.current = key;
    setActive(target);
    userScrolledRef.current = false;
    lockUntilRef.current = Date.now() + 1000;
    scrollToProvider(target, { smooth: false, focusHeading: !(target === "acp" && openAgent) });

    // On a cold start, queries above the target section (accounts, settings,
    // and for Instant chat also ACP) may still be in flight and shift the
    // target down once they paint. Re-align before paint once those queries
    // resolve unless the person scrolls or interacts manually.
    const aboveStillLoading =
      target !== "claude" &&
      (accountsQuery.isPending || settingsQuery.isPending || (target === "chat" && acpQuery.isPending));
    pendingColdAlignRef.current = aboveStillLoading ? target : null;
    alignedReadyRef.current = { accounts: accountsReady, settings: settingsReady, acp: acpReady };
    if (aboveStillLoading) recordAlignedScrollTop();
    else expectedScrollTopRef.current = null;
  }, [target, openAgent, scrollToProvider, recordAlignedScrollTop, accountsQuery.isPending, settingsQuery.isPending, acpQuery.isPending, accountsReady, settingsReady, acpReady]);

  // Re-align a cold-started deep link before paint when above-fold async data
  // finishes loading, unless the person has started scrolling.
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
      lockUntilRef.current = Date.now() + 600;
      if (pending === "acp" && openAgent) {
        const card = findAcpCard(openAgent);
        if (card) card.scrollIntoView?.({ block: "center" });
        else scrollToProvider("acp", { smooth: false, focusHeading: false });
      } else {
        scrollToProvider(pending, { smooth: false, focusHeading: false });
      }
      recordAlignedScrollTop();
    }
    const aboveSettled =
      !accountsQuery.isPending && !settingsQuery.isPending && (pending !== "chat" || !acpQuery.isPending);
    if (aboveSettled) {
      pendingColdAlignRef.current = null;
      expectedScrollTopRef.current = null;
    }
  }, [accountsReady, settingsReady, acpReady, accountsQuery.isPending, settingsQuery.isPending, acpQuery.isPending, openAgent, scrollToProvider, recordAlignedScrollTop]);

  // When an address names an ACP agent (`&agent=<id>`), scroll its card into
  // view once loaded; if the agent is missing, focus the ACP section heading.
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

  // After an ACP details dialog closes and unmounts (`openAgent` clears),
  // return keyboard focus to the card button that corresponds to it.
  useEffect(() => {
    if (openAgent || !returnFocusAgentRef.current) return;
    const closing = returnFocusAgentRef.current;
    returnFocusAgentRef.current = null;
    findAcpCard(closing)?.querySelector<HTMLElement>("button")?.focus?.({ preventScroll: true });
  }, [openAgent]);

  // Track which provider section is currently in view while scrolling the sheet,
  // and cancel cold-start re-alignment on any user-initiated scroll (wheel,
  // touch, scrollbar drag, keyboard scroll keys, or scrollTop moving away from
  // our own aligned offset).
  useEffect(() => {
    const scrollRoot = getScrollRoot();
    if (!scrollRoot) return;
    let frame = 0;
    const syncActive = () => {
      frame = 0;
      if (Date.now() < lockUntilRef.current) return;
      const rootRect = scrollRoot.getBoundingClientRect();
      const threshold = rootRect.top + 52;
      const atBottom = scrollRoot.scrollTop + scrollRoot.clientHeight >= scrollRoot.scrollHeight - 4;
      let current: AgentsProvider = AGENTS_PROVIDERS[0];
      for (const id of AGENTS_PROVIDERS) {
        const el = document.getElementById(`provider-${id}`);
        if (!el) continue;
        const top = el.getBoundingClientRect().top;
        if (top <= threshold || (atBottom && top < rootRect.bottom)) {
          current = id;
        }
      }
      setActive(current);
    };
    const onScroll = () => {
      if (
        pendingColdAlignRef.current &&
        expectedScrollTopRef.current !== null &&
        Math.abs(scrollRoot.scrollTop - expectedScrollTopRef.current) > 2
      ) {
        cancelColdAlign();
      }
      if (!frame) frame = requestAnimationFrame(syncActive);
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
      if (frame) cancelAnimationFrame(frame);
    };
  }, [getScrollRoot, cancelColdAlign]);

  const onJump = (next: AgentsProvider) => {
    setActive(next);
    pendingColdAlignRef.current = null;
    expectedScrollTopRef.current = null;
    lockUntilRef.current = Date.now() + 1000;
    handledTargetRef.current = `${next}:`;
    scrollToProvider(next, { smooth: true, focusHeading: true });
    void navigate({ to: "/settings", search: agentsSearch(next), replace: true });
  };

  const onOpenAgent = (agent: string | null) => {
    returnFocusAgentRef.current = !agent ? openAgent : null;
    pendingColdAlignRef.current = null;
    expectedScrollTopRef.current = null;
    setActive("acp");
    handledTargetRef.current = `acp:${agent ?? ""}`;
    scrolledAgentRef.current = agent;
    void navigate({ to: "/settings", search: agentsSearch("acp", agent), replace: true });
  };

  const countAccounts = (provider: AccountProvider): string | null => {
    if (!accounts) return null;
    const n = accountsForProvider(accounts.accounts, provider).length;
    if (n === 0) return t("no accounts yet");
    return n === 1 ? t("1 account") : t("{{n}} accounts", { n });
  };

  const acpCountText = !acp
    ? null
    : acp.agents.length === 0
      ? t("no ACP agents yet")
      : acp.agents.length === 1
        ? t("1 agent")
        : t("{{n}} agents", { n: acp.agents.length });

  return (
    <Sheet scrollClassName="scroll-pt-9">
      <div ref={containerRef}>
        <AgentsJumpBar active={active} onJump={onJump} signals={signals} />
        <ProviderSection provider="claude" countText={countAccounts("claude")} signal={signals.claude}>
          <AccountsSection
            provider="claude"
            embedded
            showLimitLog={false}
            adding={addingProvider === "claude"}
            onAddingChange={(open) => setAddingProvider(open ? "claude" : null)}
          />
        </ProviderSection>
        <ProviderSection provider="codex" countText={countAccounts("codex")} signal={signals.codex}>
          <AccountsSection
            provider="codex"
            embedded
            showLimitLog={false}
            adding={addingProvider === "codex"}
            onAddingChange={(open) => setAddingProvider(open ? "codex" : null)}
          />
        </ProviderSection>
        {accounts && (
          <LimitEventsPanel
            accounts={accounts.accounts}
            scope={t("Claude Code & Codex")}
            className="mt-0 border-t-0 border-b border-border px-3 py-3"
          />
        )}
        <ProviderSection provider="acp" countText={acpCountText} signal={signals.acp}>
          <AcpTab openAgent={openAgent} onOpenAgent={onOpenAgent} embedded />
        </ProviderSection>
        <ProviderSection provider="chat" countText={t("API provider")} signal={signals.chat} className="border-b-0">
          <ChatProviderSection />
        </ProviderSection>
      </div>
    </Sheet>
  );
}
