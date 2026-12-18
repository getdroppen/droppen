/*
 * Key state summary (4 cells) and verified device-chain timeline for `/devices`.
 *
 * Mounted inside the folded `security-settings` disclosure (and inside
 * `MoreSettings` during the first-run `noHostYet` state). Read-only for every
 * device with a verified `account.chain`, including limited non-admin devices
 * and `rotationDue` states; write controls remain admin-only in the caller.
 */
import { createContext, type ReactNode, useContext, useEffect, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { CaretRightIcon } from "@phosphor-icons/react";
import { CapsLabel } from "@/components/ui/caps-label";
import { cn } from "@/lib/cn";
import { hex, PAUSE_COMPLETED } from "@/lib/e2e";
import { formatExactTime, formatRelative } from "@/lib/format";
import { type CloudAccount, deviceFingerprint } from "@/lib/hub/account";
import { agentKeyState, onAgentKeyState } from "@/lib/hub/deliver";
import type { HubLink } from "@/lib/hub/link";
import type { StatusState } from "@/lib/hub/streams";
import {
  computePauseResumedMap,
  deriveKeyStateSummary,
  entryTimestampIso,
  formatChainEntry,
  type TimelineChain,
} from "./chain-timeline-format";
import { useAccountVersion } from "./context";
import { useAccountDeviceNames } from "./device-names";

/** Default number of newest chain entries rendered before expanding the full log. */
export const TIMELINE_DEFAULT_LIMIT = 10;

/** Tracks whether an enclosing `<details>` disclosure is open (defaults to `true` when mounted standalone). */
export const DisclosureOpenContext = createContext<boolean>(true);

let agentKeyVersion = 0;
function subscribeAgentKeys(notify: () => void): () => void {
  return onAgentKeyState(() => {
    agentKeyVersion += 1;
    notify();
  });
}
function getAgentKeyVersion(): number {
  return agentKeyVersion;
}

/** Unique cache key isolating every `rotateHostKey` fingerprint by account, seq, and full key pair. */
export function fingerprintCacheKey(
  accountId: string,
  seq: number,
  signKey: Uint8Array,
  dhKey: Uint8Array,
): string {
  return `${accountId}:${seq}:${hex(signKey)}:${hex(dhKey)}`;
}

export interface KeyStateAndTimelineProps {
  account: CloudAccount;
  link: HubLink;
  statuses?: ReadonlyMap<string, StatusState | null> | null;
  /** Optional override for trusted device names (tests). */
  names?: ReadonlyMap<string, string> | null;
  /** Whether the section is currently visible (overrides `DisclosureOpenContext`). */
  active?: boolean;
  /** Optional override for async fingerprint calculation (tests). */
  computeFingerprint?: (signKey: Uint8Array, dhKey: Uint8Array) => Promise<string>;
}

/** One square, hairline-separated cell of the 4-cell key state summary grid. */
function SummaryCell({ testId, label, children }: { testId: string; label: string; children: ReactNode }) {
  return (
    <div data-testid={testId} className="flex min-w-0 flex-col gap-1 bg-bg px-3.5 py-2.5">
      <CapsLabel>{label}</CapsLabel>
      {children}
    </div>
  );
}

/** Read-only 4-cell key state summary and reverse-chronological device chain timeline. */
export function KeyStateAndTimeline({
  account,
  link,
  statuses,
  names: givenNames,
  active,
  computeFingerprint = deviceFingerprint,
}: KeyStateAndTimelineProps) {
  const { t } = useTranslation();
  useAccountVersion(typeof account?.onChange === "function" ? account : null);
  useSyncExternalStore(subscribeAgentKeys, getAgentKeyVersion, getAgentKeyVersion);
  const disclosureOpen = useContext(DisclosureOpenContext);
  const isOpen = active ?? disclosureOpen;

  const accountId = account.account ?? "";
  const chain = (account.chain ?? null) as TimelineChain | null;
  const resolvedNames = useAccountDeviceNames(account, link);
  const names = givenNames ?? resolvedNames;
  const [showAll, setShowAll] = useState(false);

  const summary = chain ? deriveKeyStateSummary(account, chain, statuses, agentKeyState) : null;
  const rawEntries = chain ? (chain.allEntries?.() ?? []) : [];
  const entries = [...rawEntries].reverse();
  const visible = showAll ? entries : entries.slice(0, TIMELINE_DEFAULT_LIMIT);

  // Only replay pause-resumption edges if at least one visible row is a completed renewal pause.
  const hasVisiblePauseComplete = visible.some(
    (e) => e.draft.action.type === "renewalPause" && e.draft.action.phase === PAUSE_COMPLETED,
  );
  const resumedPauseRemovals = hasVisiblePauseComplete ? computePauseResumedMap(rawEntries) : null;

  // Track visible `rotateHostKey` rows ONLY while the disclosure is open, keyed by account + seq + full keys.
  const visibleRotations = isOpen
    ? visible.flatMap((e) =>
        e.draft.action.type === "rotateHostKey"
          ? [
              {
                cacheKey: fingerprintCacheKey(
                  accountId,
                  e.draft.seq,
                  e.draft.action.rotation.signKey,
                  e.draft.action.rotation.dhKey,
                ),
                signKey: e.draft.action.rotation.signKey,
                dhKey: e.draft.action.rotation.dhKey,
              },
            ]
          : [],
      )
    : [];
  const [prints, setPrints] = useState<ReadonlyMap<string, string>>(new Map());
  const pendingRotations = visibleRotations.filter((r) => !prints.has(r.cacheKey));
  const pendingKey = pendingRotations.map((r) => r.cacheKey).join("|");
  useEffect(() => {
    setPrints(new Map());
  }, [accountId]);
  useEffect(() => {
    if (!isOpen || !pendingRotations.length) return;
    let live = true;
    void Promise.allSettled(
      pendingRotations.map(async (r) => [r.cacheKey, await computeFingerprint(r.signKey, r.dhKey)] as const),
    ).then((settled) => {
      if (!live) return;
      const updates: (readonly [string, string])[] = [];
      for (const item of settled) {
        if (item.status === "fulfilled" && item.value[1]) updates.push(item.value);
      }
      if (!updates.length) return;
      setPrints((prev) => {
        const next = new Map(prev);
        for (const [k, fp] of updates) next.set(k, fp);
        return next;
      });
    });
    return () => {
      live = false;
    };
  }, [isOpen, pendingKey, computeFingerprint]);

  if (!chain || !summary) return null;

  const { chain: chainInfo, accountKey, contentKeys, recovery } = summary;
  const contentHasWarn =
    contentKeys.lagging > 0 ||
    contentKeys.missing > 0 ||
    contentKeys.uncommitted > 0 ||
    contentKeys.needsRotation > 0 ||
    contentKeys.rotationDue;
  const contentAllConfirmedCurrent = !contentHasWarn && contentKeys.unknown === 0;
  const contentGenLine =
    contentKeys.minEpoch === null || contentKeys.maxEpoch === null
      ? t("all current")
      : contentKeys.minEpoch === contentKeys.maxEpoch
        ? t("all current · gen {{n}}", { n: contentKeys.minEpoch })
        : t("all current · gen {{min}}–{{max}}", { min: contentKeys.minEpoch, max: contentKeys.maxEpoch });

  return (
    <div data-testid="key-state-timeline" className="@container/keys flex flex-col gap-5 px-6 pt-3 pb-4 max-md:px-4">
      <div className="flex flex-col gap-2">
        <CapsLabel>{t("key state")}</CapsLabel>
        <div
          data-testid="key-state-summary"
          className="grid grid-cols-1 gap-px overflow-hidden rounded-md border border-border bg-border @min-[28rem]/keys:grid-cols-2 @min-[52rem]/keys:grid-cols-4"
        >
          <SummaryCell testId="key-state-chain" label={t("device chain")}>
            <span className="font-mono text-xs font-medium text-fg tabular-nums">
              {chainInfo.version ?? "—"}
              <span className="text-faint"> · </span>
              {chainInfo.entryCount === 1 ? t("1 entry") : t("{{n}} entries", { n: chainInfo.entryCount })}
            </span>
            <span className="break-words font-mono text-2xs text-muted tabular-nums">
              {chainInfo.lastSeq !== null ? `#0..#${chainInfo.lastSeq}` : "—"}
              {chainInfo.headShort ? ` · ${t("head {{hash}}", { hash: chainInfo.headShort })}` : ""}
            </span>
            {chainInfo.rotationDue && (
              <span data-testid="key-state-rotation-due" data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                {t("key rotation due")}
              </span>
            )}
            {chainInfo.heldBackSeq !== null && (
              <span data-testid="key-state-held-back" data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                {t("delayed entry waiting (#{{seq}})", { seq: chainInfo.heldBackSeq })}
              </span>
            )}
          </SummaryCell>

          <SummaryCell testId="key-state-account" label={t("account key")}>
            <span className="font-mono text-xs font-medium text-fg tabular-nums">
              {accountKey.epoch !== null ? t("generation {{n}}", { n: accountKey.epoch }) : "—"}
            </span>
            <span className="flex flex-col gap-0.5">
              {!accountKey.isAdmin && (
                <span className="text-2xs leading-4 text-muted">{t("limited device (not held)")}</span>
              )}
              {accountKey.notCreated && (
                <span className="text-2xs leading-4 text-muted">{t("not created yet")}</span>
              )}
              {accountKey.missing && (
                <span data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                  {t("missing on this device")}
                </span>
              )}
              {accountKey.stale && (
                <span data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                  {t("stale — rotation due")}
                </span>
              )}
              {accountKey.isAdmin && !accountKey.notCreated && !accountKey.missing && !accountKey.stale && (
                <span className="text-2xs leading-4 text-muted">{t("normal")}</span>
              )}
            </span>
          </SummaryCell>

          <SummaryCell testId="key-state-content" label={t("content keys")}>
            {contentKeys.activeHosts === 0 ? (
              <>
                <span className="font-mono text-xs font-medium text-fg">{t("none yet")}</span>
                <span className="text-2xs leading-4 text-muted">{t("no devices that can run AI")}</span>
              </>
            ) : (
              <>
                <span className="font-mono text-xs font-medium text-fg tabular-nums">
                  {t("{{n}} active", { n: contentKeys.activeHosts })}
                </span>
                {contentAllConfirmedCurrent ? (
                  <span className="font-mono text-2xs leading-4 text-muted tabular-nums">{contentGenLine}</span>
                ) : (
                  <span className="flex flex-col gap-0.5">
                    {contentKeys.needsRotation > 0 ? (
                      <span data-signal="warn" className="text-2xs leading-4 text-warn-fg tabular-nums">
                        {contentKeys.needsRotation === 1
                          ? t("1 needs key rotation")
                          : t("{{n}} need key rotation", { n: contentKeys.needsRotation })}
                      </span>
                    ) : contentKeys.rotationDue ? (
                      <span data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                        {t("rotation due")}
                      </span>
                    ) : null}
                    {contentKeys.lagging > 0 && (
                      <span data-signal="warn" className="text-2xs leading-4 text-warn-fg tabular-nums">
                        {t("{{n}} behind on content key", { n: contentKeys.lagging })}
                      </span>
                    )}
                    {contentKeys.missing > 0 && (
                      <span data-signal="warn" className="text-2xs leading-4 text-warn-fg tabular-nums">
                        {t("{{n}} missing on this device", { n: contentKeys.missing })}
                      </span>
                    )}
                    {contentKeys.uncommitted > 0 && (
                      <span data-signal="warn" className="text-2xs leading-4 text-warn-fg tabular-nums">
                        {t("{{n}} awaiting key", { n: contentKeys.uncommitted })}
                      </span>
                    )}
                    {contentKeys.unknown > 0 && (
                      <span className="font-mono text-2xs leading-4 text-muted tabular-nums">
                        {contentKeys.current > 0
                          ? t("{{current}} current · {{unknown}} not reported", {
                              current: contentKeys.current,
                              unknown: contentKeys.unknown,
                            })
                          : t("{{n}} not reported yet", { n: contentKeys.unknown })}
                      </span>
                    )}
                  </span>
                )}
              </>
            )}
          </SummaryCell>

          <SummaryCell testId="key-state-recovery" label={t("recovery & unlock")}>
            <span
              data-signal={recovery.hasRecoveryKey ? undefined : "warn"}
              className={cn("text-xs font-medium leading-4", recovery.hasRecoveryKey ? "text-fg" : "text-warn-fg")}
            >
              {recovery.hasRecoveryKey ? t("recovery words: set") : t("recovery words: not set")}
            </span>
            <span className="font-mono text-2xs text-muted tabular-nums">
              {t("passkey slots: {{n}}", { n: recovery.activePasskeySlots })}
            </span>
            {recovery.openPauses > 0 && (
              <span data-testid="key-state-open-pauses" data-signal="warn" className="font-mono text-2xs leading-4 text-warn-fg tabular-nums">
                {t("renewal pauses: {{n}} open", { n: recovery.openPauses })}
              </span>
            )}
          </SummaryCell>
        </div>
      </div>

      <div className="flex flex-col gap-2">
        <div className="flex items-baseline justify-between gap-2">
          <CapsLabel>{t("device chain timeline")}</CapsLabel>
          <span className="font-mono text-2xs text-faint tabular-nums">{entries.length}</span>
        </div>
        {entries.length === 0 ? (
          <p data-testid="chain-timeline-empty" className="text-xs leading-5 text-muted">
            {t("No chain entries available.")}
          </p>
        ) : (
          <>
            <ol data-testid="chain-timeline-list" className="divide-y divide-border overflow-hidden rounded-md border border-border">
              {visible.map((entry) => {
                const seq = entry.draft.seq;
                const iso = entryTimestampIso(entry.draft.createdMs);
                const fp =
                  entry.draft.action.type === "rotateHostKey"
                    ? prints.get(
                        fingerprintCacheKey(
                          accountId,
                          seq,
                          entry.draft.action.rotation.signKey,
                          entry.draft.action.rotation.dhKey,
                        ),
                      )
                    : undefined;
                const text = formatChainEntry(entry, {
                  chain,
                  resumedPauseRemovals,
                  names,
                  fingerprint: fp,
                  t,
                });
                return (
                  <li
                    key={seq}
                    data-testid={`chain-entry-${seq}`}
                    className="flex flex-col gap-0.5 px-3 py-2 sm:flex-row sm:items-baseline sm:justify-between sm:gap-3"
                  >
                    <span className="flex min-w-0 flex-1 items-baseline gap-2.5">
                      <span className="min-w-[2rem] shrink-0 font-mono text-2xs text-faint tabular-nums">#{seq}</span>
                      <span className="min-w-0 flex-1 break-words text-xs leading-5 text-fg">{text}</span>
                    </span>
                    {iso && (
                      <time
                        dateTime={iso}
                        title={formatExactTime(iso)}
                        className="shrink-0 pl-[2.625rem] font-mono text-2xs text-faint tabular-nums sm:pl-0"
                      >
                        {formatRelative(iso)}
                      </time>
                    )}
                  </li>
                );
              })}
            </ol>
            {entries.length > TIMELINE_DEFAULT_LIMIT && (
              <div>
                <button
                  type="button"
                  data-testid="chain-timeline-toggle"
                  onClick={() => setShowAll((prev) => !prev)}
                  className="inline-flex h-7 items-center rounded-sm border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:bg-hover"
                >
                  {showAll ? t("show less") : t("show all ({{n}} entries)", { n: entries.length })}
                </button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}

/**
 * Folded "security & keys" disclosure on `/devices`: key state summary and
 * device chain timeline on top (visible whenever `account.chain != null`),
 * followed by admin-only write controls (`alwaysConfirm`, `rotateKeys`).
 */
export function SecuritySettingsSection({
  account,
  link,
  statuses,
  names,
  computeFingerprint,
  alwaysConfirm,
  rotateKeys,
}: Omit<KeyStateAndTimelineProps, "active"> & {
  alwaysConfirm: ReactNode;
  rotateKeys: ReactNode;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <details
      data-testid="security-settings"
      open={open}
      onToggle={(e) => setOpen(e.currentTarget.open)}
      className="group/sec"
    >
      <summary className="flex h-10 cursor-pointer list-none items-center gap-2 px-6 text-muted select-none hover:text-fg max-md:px-4 [&::-webkit-details-marker]:hidden">
        <CaretRightIcon aria-hidden="true" className="size-3 transition-transform group-open/sec:rotate-90" />
        <span className="text-ui font-medium">{t("security & keys")}</span>
        <span className="min-w-0 truncate text-xs">{t("key state, device chain and rotation")}</span>
      </summary>
      <DisclosureOpenContext.Provider value={open}>
        {account.chain != null && (
          <KeyStateAndTimeline
            account={account}
            link={link}
            statuses={statuses}
            names={names}
            computeFingerprint={computeFingerprint}
          />
        )}
      </DisclosureOpenContext.Provider>
      {alwaysConfirm}
      {rotateKeys && <div className="flex max-w-xl flex-col gap-3 px-6 pt-3 pb-4 max-md:px-4">{rotateKeys}</div>}
    </details>
  );
}
