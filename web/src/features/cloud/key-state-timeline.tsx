/*
 * Key state summary (4 cells) and verified device-chain timeline for `/devices`.
 *
 * Mounted inside the folded `security-settings` disclosure (and inside
 * `MoreSettings` during the first-run `noHostYet` state). Read-only for every
 * device with a verified `account.chain`, including limited non-admin devices
 * and `rotationDue` states; write controls remain admin-only in the caller.
 */
import { type ReactNode, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { CaretRightIcon } from "@phosphor-icons/react";
import { CapsLabel } from "@/components/ui/caps-label";
import { cn } from "@/lib/cn";
import { hex } from "@/lib/e2e";
import { formatExactTime, formatRelative } from "@/lib/format";
import { type CloudAccount, deviceFingerprint } from "@/lib/hub/account";
import type { HubLink } from "@/lib/hub/link";
import type { StatusState } from "@/lib/hub/streams";
import {
  deriveKeyStateSummary,
  entryTimestampIso,
  formatChainEntry,
  type TimelineChain,
} from "./chain-timeline-format";
import { useAccountVersion } from "./context";
import { useAccountDeviceNames } from "./device-names";

/** Default number of newest chain entries rendered before expanding the full log. */
export const TIMELINE_DEFAULT_LIMIT = 10;

interface KeyStateAndTimelineProps {
  account: CloudAccount;
  link: HubLink;
  statuses?: ReadonlyMap<string, StatusState | null> | null;
  /** Optional override for trusted device names (tests). */
  names?: ReadonlyMap<string, string> | null;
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
export function KeyStateAndTimeline({ account, link, statuses, names: givenNames }: KeyStateAndTimelineProps) {
  const { t } = useTranslation();
  useAccountVersion(typeof account?.onChange === "function" ? account : null);
  const chain = (account.chain ?? null) as TimelineChain | null;
  const resolvedNames = useAccountDeviceNames(account, link);
  const names = givenNames ?? resolvedNames;
  const [showAll, setShowAll] = useState(false);

  const summary = chain ? deriveKeyStateSummary(account, chain, statuses) : null;
  const entries = chain ? [...(chain.allEntries?.() ?? [])].reverse() : [];
  const visible = showAll ? entries : entries.slice(0, TIMELINE_DEFAULT_LIMIT);

  // Compute new identity-key fingerprints asynchronously only for currently visible `rotateHostKey` rows.
  const visibleRotations = visible.flatMap((e) =>
    e.draft.action.type === "rotateHostKey"
      ? [{ seq: e.draft.seq, signKey: e.draft.action.rotation.signKey, dhKey: e.draft.action.rotation.dhKey }]
      : [],
  );
  const rotateKey = `${account.account ?? ""}:${visibleRotations.map((r) => `${r.seq}:${hex(r.signKey.slice(0, 4))}`).join(",")}`;
  const [prints, setPrints] = useState<ReadonlyMap<number, string>>(new Map());
  useEffect(() => {
    setPrints(new Map());
  }, [account.account]);
  useEffect(() => {
    if (!visibleRotations.length) return;
    let live = true;
    void Promise.all(
      visibleRotations.map(async (r) => [r.seq, await deviceFingerprint(r.signKey, r.dhKey)] as const),
    ).then((list) => {
      if (!live) return;
      setPrints((prev) => {
        const next = new Map(prev);
        for (const [seq, fp] of list) next.set(seq, fp);
        return next;
      });
    });
    return () => {
      live = false;
    };
  }, [rotateKey]);

  if (!chain || !summary) return null;

  const { chain: chainInfo, accountKey, contentKeys, recovery } = summary;
  const contentOk = contentKeys.lagging === 0 && contentKeys.missing === 0 && contentKeys.uncommitted === 0;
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
          className="grid grid-cols-1 gap-px border border-border bg-border @min-[28rem]/keys:grid-cols-2 @min-[52rem]/keys:grid-cols-4"
        >
          <SummaryCell testId="key-state-chain" label={t("device chain")}>
            <span className="font-mono text-xs font-medium text-fg tabular-nums">
              {chainInfo.version ?? "—"}
              <span className="text-faint"> · </span>
              {t("{{n}} entries", { n: chainInfo.entryCount })}
            </span>
            <span className="break-words font-mono text-2xs text-muted tabular-nums">
              {chainInfo.lastSeq !== null ? `#0..#${chainInfo.lastSeq}` : "—"}
              {chainInfo.headShort ? ` · ${t("head {{hash}}", { hash: chainInfo.headShort })}` : ""}
            </span>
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
            {!accountKey.isAdmin ? (
              <span className="text-2xs leading-4 text-muted">{t("limited device (not held)")}</span>
            ) : !accountKey.missing && !accountKey.rotationDue ? (
              <span className="text-2xs leading-4 text-muted">{t("normal")}</span>
            ) : (
              <span className="flex flex-col gap-0.5">
                {accountKey.missing && (
                  <span data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                    {t("missing on this device")}
                  </span>
                )}
                {accountKey.rotationDue && (
                  <span data-signal="warn" className="text-2xs leading-4 text-warn-fg">
                    {t("rotation due")}
                  </span>
                )}
              </span>
            )}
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
                {contentOk ? (
                  <span className="font-mono text-2xs leading-4 text-muted tabular-nums">{contentGenLine}</span>
                ) : (
                  <span className="flex flex-col gap-0.5">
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
            <ol data-testid="chain-timeline-list" className="divide-y divide-border border border-border">
              {visible.map((entry) => {
                const seq = entry.draft.seq;
                const iso = entryTimestampIso(entry.draft.createdMs);
                const text = formatChainEntry(entry, {
                  chain,
                  names,
                  fingerprint: prints.get(seq),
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
                  className="inline-flex h-7 items-center border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:bg-hover"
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
  alwaysConfirm,
  rotateKeys,
}: KeyStateAndTimelineProps & {
  alwaysConfirm: ReactNode;
  rotateKeys: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <details data-testid="security-settings" className="group/sec">
      <summary className="flex h-10 cursor-pointer list-none items-center gap-2 px-6 text-muted select-none hover:text-fg max-md:px-4 [&::-webkit-details-marker]:hidden">
        <CaretRightIcon aria-hidden="true" className="size-3 transition-transform group-open/sec:rotate-90" />
        <span className="text-ui font-medium">{t("security & keys")}</span>
        <span className="min-w-0 truncate text-xs">{t("key state, device chain and rotation")}</span>
      </summary>
      {account.chain != null && <KeyStateAndTimeline account={account} link={link} statuses={statuses} />}
      {alwaysConfirm}
      {rotateKeys && <div className="flex max-w-xl flex-col gap-3 px-6 pt-3 pb-4 max-md:px-4">{rotateKeys}</div>}
    </details>
  );
}
