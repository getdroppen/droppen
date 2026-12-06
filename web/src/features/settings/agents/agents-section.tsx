/*
 * Settings › Agents & accounts: what a new session can run on and under
 * which login, laid out on one sheet with a section per provider — Claude
 * Code, Codex, then the ACP agents, followed by the instant-chat API
 * provider. (The section's id stays `accounts`, so old links still land here.)
 *
 * - A sticky directory bar at the top jumps to any provider section and shows
 *   compact attention counts so long pages (especially on phones) stay easy to
 *   navigate.
 * - Each provider section header carries its icon, title, count, and explicit
 *   status signals (red "cannot run", amber "need you") so problems are
 *   visible at a glance without hovering.
 * - Deep links (`?section=accounts&provider=claude|codex|acp`, legacy
 *   `&tab=…`, and `&agent=<id>`) scroll and focus the target section or ACP
 *   agent card (opening its details dialog when `agent` is named).
 */
import { useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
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
import { AcpTab } from "./acp-tab";
import {
  accountsSignal,
  acpSignal,
  AGENTS_PROVIDERS,
  agentsSearch,
  TAB_NAME,
  targetProvider,
  type AgentsProvider,
  type TabSignal,
} from "./agents-tabs";

function ProviderIcon({ provider, className }: { provider: AgentsProvider; className?: string }) {
  return provider === "acp" ? <GlyphIcon glyph={ACP_GLYPH} className={className} /> : <SourceIcon source={provider} className={className} />;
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
  return (
    <nav
      data-provider-nav=""
      aria-label={t("agents & accounts")}
      className="sticky top-0 z-10 flex h-9 items-stretch gap-5 overflow-x-auto border-b border-border bg-bg px-3"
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
            <ProviderIcon provider={provider} className="size-3.5" />
            <span>{TAB_NAME[provider]}</span>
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
          {TAB_NAME[provider]}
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
      className={cn("scroll-mt-9 border-b border-border", className)}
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

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export function AgentsSection() {
  const { t } = useTranslation();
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
  const lockUntilRef = useRef(0);

  const { data: accounts } = useAccounts();
  const { data: quota } = useQuota();
  const { data: acp } = useAcpAgents();
  const signals: Record<AgentsProvider, TabSignal> = {
    claude: accountsSignal(accounts, quota, "claude"),
    codex: accountsSignal(accounts, quota, "codex"),
    acp: acpSignal(acp?.agents),
  };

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
  useEffect(() => {
    if (!target) {
      handledTargetRef.current = null;
      return;
    }
    const key = `${target}:${openAgent ?? ""}`;
    if (handledTargetRef.current === key) return;
    handledTargetRef.current = key;
    setActive(target);
    lockUntilRef.current = Date.now() + 1000;
    scrollToProvider(target, { smooth: false, focusHeading: !(target === "acp" && openAgent) });
  }, [target, openAgent, scrollToProvider]);

  // When an address names an ACP agent (`&agent=<id>`), scroll its card into
  // view once loaded; if the agent is missing, focus the ACP section heading.
  useEffect(() => {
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
    } else {
      document.getElementById("provider-heading-acp")?.focus?.({ preventScroll: true });
    }
  }, [openAgent, acp]);

  // After an ACP details dialog closes and unmounts (`openAgent` clears),
  // return keyboard focus to the card button that corresponds to it.
  useEffect(() => {
    if (openAgent || !returnFocusAgentRef.current) return;
    const closing = returnFocusAgentRef.current;
    returnFocusAgentRef.current = null;
    findAcpCard(closing)?.querySelector<HTMLElement>("button")?.focus?.({ preventScroll: true });
  }, [openAgent]);

  // Track which provider section is currently in view while scrolling the sheet.
  useEffect(() => {
    const scrollRoot = containerRef.current?.closest("[data-sheet]")?.parentElement;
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
      if (!frame) frame = requestAnimationFrame(syncActive);
    };
    scrollRoot.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      scrollRoot.removeEventListener("scroll", onScroll);
      if (frame) cancelAnimationFrame(frame);
    };
  }, []);

  const onJump = (next: AgentsProvider) => {
    setActive(next);
    lockUntilRef.current = Date.now() + 1000;
    handledTargetRef.current = `${next}:`;
    scrollToProvider(next, { smooth: true, focusHeading: true });
    void navigate({ to: "/settings", search: agentsSearch(next), replace: true });
  };

  const onOpenAgent = (agent: string | null) => {
    returnFocusAgentRef.current = !agent ? openAgent : null;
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
    <Sheet>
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
            className="mt-0 border-t-0 border-b border-border px-3 py-2.5"
          />
        )}
        <ProviderSection provider="acp" countText={acpCountText} signal={signals.acp} className="border-b-0">
          <AcpTab openAgent={openAgent} onOpenAgent={onOpenAgent} embedded />
        </ProviderSection>
        <ChatProviderSection />
      </div>
    </Sheet>
  );
}
