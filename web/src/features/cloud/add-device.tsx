/*
 * Adding a browser or phone to the account: pairing by pasted text, QR code
 * or the code it shows, approving the candidate's fingerprint, and retiring
 * the device a new one says it replaces. The panel (`devices.tsx`) draws it.
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon, ClipboardIcon, HashIcon, WarningIcon } from "@phosphor-icons/react";
import { type ChainState, offerFromText, PairingError } from "@/lib/e2e";
import { formatAsOf, formatRelative } from "@/lib/format";
import { type CloudAccount, deviceFingerprint, hasRunAi, type RotationReport } from "@/lib/hub/account";
import { type PairingSummary, type RegisteredDevice } from "@/lib/hub/api";
import type { HubLink } from "@/lib/hub/link";
import { abandonCandidate, type Candidate, candidateFromOffer, CodeRun } from "@/lib/hub/pairing";
import { uaLabelOf } from "@/lib/hub/ua-label";
import { cn } from "@/lib/cn";
import { atLimit, DEVICES_KEY, type LimitHit, limitOf } from "@/lib/hub/plan";
import { shellCourier } from "./hub-shell";
import { freshLimit } from "@/lib/hub/me";
import { LimitNote, useMe } from "./plan";
import { isPhone } from "./is-phone";
import { QrScanner } from "./qr";
import { ConfirmAlert, ErrorLine, errorText, field, Fingerprint, Note, primary, quiet, Tabs } from "./ui";
import { ReportLines } from "./rotation-report";
import { useAccountVersion } from "./context";

export type AddMode = "paste" | "scan" | "code";

/** How recently a device signed in for it to count as in use: never offered for removal ({@link retireOffer}). */
export const IN_USE_MS = 10 * 60_000;

/** The device a new one says it replaces, as offered for removal: what a person needs to recognise it. */
export interface RetireOffer {
  id: string;
  /** Its browser by name, as the hub has it (`uaLabelOf`): the same as the new device's, or it is not offered. */
  label: string;
  /** When it registered, and when it last signed in (`null`: not known). */
  addedMs: number | null;
  lastSeenMs: number | null;
}

/**
 * The device `added` says it takes the place of — its browser lost that
 * one's keys and said so when it registered (`/v1/me` `devices[].replaces`,
 * the new device's claim, nothing more) — when it is worth offering to
 * remove:
 * - a browser or phone the chain still lists as active: never this device,
 *   the new one, or one that runs or ran AI;
 * - not one whose removal voids the account's recovery words (it set them,
 *   or came back with them): that one is left to the list's own removal,
 *   which says so;
 * - the same browser as the new one, by the hub's name for each
 *   (`ua_label`): a browser that lost its keys is still the same browser,
 *   so a different (or unknown) one is not offered;
 * - not signed in now (`online`), nor within {@link IN_USE_MS}.
 * Else `null`. Only ever an offer: the removal is the person's to confirm.
 */
export function retireOffer({
  chain,
  devices,
  added,
  self,
  nowMs,
}: {
  chain: ChainState | null;
  devices: readonly RegisteredDevice[] | null | undefined;
  added: string;
  self: string;
  nowMs: number;
}): RetireOffer | null {
  const fresh = devices?.find((d) => d.id === added);
  const old = fresh?.replaces ?? null;
  if (!old || old === self || old === added || !chain) return null;
  const record = chain.device(old);
  if (!record || record.host || hasRunAi(chain, record)) return null;
  if (chain.voidsRecoveryWords(old, "removal")) return null;
  const row = devices?.find((d) => d.id === old);
  const label = uaLabelOf(row?.uaLabel);
  if (!label || label !== uaLabelOf(fresh?.uaLabel)) return null;
  if (row?.online === true) return null;
  if (row?.lastSeenMs != null && nowMs - row.lastSeenMs < IN_USE_MS) return null;
  return { id: old, label, addedMs: row?.createdMs ?? null, lastSeenMs: row?.lastSeenMs ?? null };
}

/**
 * After adding device `added`, which says it took the place of `offer` (its
 * browser lost that one's keys): the claim, put as the new device's, with
 * what tells the old device apart — its browser, when it was added and last
 * seen, its fingerprint — and one question: is that one no longer usable,
 * and may it go? Removing is the ordinary removal (`onRemove`), only on the
 * person's tap, and says what it rotated as the list's removal does, alarms
 * included; "not now" leaves it listed, to remove from the list later.
 * Exported for the render tests.
 */
export function RetireReplacedPrompt({
  added,
  offer,
  fingerprint,
  onRemove,
}: {
  added: string;
  offer: RetireOffer;
  fingerprint: string | null;
  onRemove: () => Promise<RotationReport>;
}) {
  const { t } = useTranslation();
  const [state, setState] = useState<"ask" | "busy" | "kept">("ask");
  const [report, setReport] = useState<RotationReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const device = offer.id;
  if (state === "kept") return null;
  if (report) {
    return (
      <div data-testid="retire-replaced-done" className="flex flex-col gap-1">
        <span className="font-mono text-xs text-ok">{t("removed {{id}}", { id: device })}</span>
        <ReportLines report={report} t={t} />
      </div>
    );
  }
  const facts = [
    offer.label,
    offer.addedMs !== null ? t("added on {{when}}", { when: formatAsOf(offer.addedMs) }) : null,
    offer.lastSeenMs !== null ? t("seen {{when}}", { when: formatRelative(new Date(offer.lastSeenMs).toISOString()) }) : null,
  ].filter((x): x is string => !!x);
  return (
    <ConfirmAlert
      testId="retire-replaced"
      confirmTestId="retire-replaced-remove"
      confirmLabel={state === "busy" ? t("removing and rotating keys…") : t("remove {{id}}", { id: device })}
      cancelLabel={t("not now")}
      busy={state === "busy"}
      error={error}
      onConfirm={async () => {
        setState("busy");
        setError(null);
        try {
          setReport(await onRemove());
        } catch (err) {
          setError(errorText(err));
          setState("ask");
        }
      }}
      onCancel={() => setState("kept")}
    >
      <span className="text-xs leading-5 text-fg">
        {t("The new device {{new}} says it replaces {{old}}. Confirm that {{old}} can no longer be used, and remove it?", { new: added, old: device })}
      </span>
      <span data-testid="retire-replaced-facts" className="font-mono text-2xs text-muted">
        {facts.join(" · ")}
      </span>
      {fingerprint && <Fingerprint value={fingerprint} />}
    </ConfirmAlert>
  );
}

/**
 * After device `added` joined: {@link RetireReplacedPrompt} for the one it
 * says it replaces, if that is worth offering (`retireOffer`) — never one in
 * use, nor one an activation held back keeps; else nothing.
 */
export function RetireReplaced({ account, link, added }: { account: CloudAccount; link: HubLink; added: string }) {
  const me = useMe(account, link);
  const offer = retireOffer({ chain: account.chain, devices: me?.view?.devices, added, self: account.deviceId, nowMs: Date.now() });
  const old = offer && !blockedByHold(account, offer.id) ? offer : null;
  const [print, setPrint] = useState<{ id: string; print: string } | null>(null);
  useEffect(() => {
    const record = old ? account.chain?.device(old.id) : undefined;
    if (!record) return;
    let live = true;
    void deviceFingerprint(record.info.signKey, record.info.dhKey).then((print) => {
      if (live) setPrint({ id: record.info.id, print });
    });
    return () => {
      live = false;
    };
  }, [account, old?.id]);
  if (!old) return null;
  return (
    <RetireReplacedPrompt
      key={old.id}
      added={added}
      offer={old}
      fingerprint={print?.id === old.id ? print.print : null}
      onRemove={() => account.removeDevice(old.id, shellCourier(link, account))}
    />
  );
}

/**
 * What pairing opens on here: a phone holds a camera up to the new device's
 * QR code; any other device — few have a camera to hold — types the code it
 * shows. The other ways are a tab away.
 */
export const defaultAddMode = (): AddMode => (isPhone() ? "scan" : "code");

/**
 * Pairing a browser or phone from this device — and approving one that
 * joined with a passkey and waits, the same way. `initialMode`: the tab it
 * opens on ({@link defaultAddMode} unless said); `device`: the new device it
 * is about, whose code is the one picked; `focusCode`: the code's field takes
 * the focus. Exported for the 「添加可运行 AI 的设备」 guide, whose sign-in
 * window may need it, and for the passkey join's notice.
 */
export function AddDevice({
  account,
  link,
  onDone,
  initialMode,
  device,
  focusCode = false,
}: {
  account: CloudAccount;
  link: HubLink;
  onDone: () => void;
  initialMode?: AddMode;
  device?: string;
  focusCode?: boolean;
}) {
  const { t } = useTranslation();
  const [mode, setMode] = useState<AddMode>(() => initialMode ?? defaultAddMode());
  const [candidate, setCandidate] = useState<Candidate | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [added, setAdded] = useState<string | null>(null);
  const me = useMe(account, link);
  // The plan's device limit (§4.3), as last read: said before anything is
  // scanned or typed. A device pairing again is not added, so it may go on.
  const full = atLimit(me?.plan, DEVICES_KEY);
  // The code run under way, held here across the code and confirm screens:
  // ended when another starts, it fails, its candidate is added or given up,
  // the code tab is left, or this goes away (`CodeRun`).
  const run = useRef<CodeRun | null>(null);
  const endRun = () => {
    run.current?.end();
    run.current = null;
  };
  useEffect(() => () => run.current?.end(), []);

  const fromText = async (text: string) => {
    setError(null);
    try {
      const read = await candidateFromOffer(text, account.chain!);
      endRun();
      setCandidate(read);
    } catch (err) {
      setError(errorText(err));
    }
  };

  if (added) {
    return (
      <div data-signal="ok" className="flex flex-col gap-2 rounded-md border border-border p-3 shadow-[inset_2px_0_0_var(--color-ok)]">
        <span className="font-mono text-xs text-ok">{t("added {{id}}", { id: added })}</span>
        <p className="text-xs leading-5 text-muted">{t("Its keys are on their way: the new device says “paired” once it has checked them.")}</p>
        <RetireReplaced account={account} link={link} added={added} />
        <button type="button" className={quiet} onClick={onDone}>
          {t("done")}
        </button>
      </div>
    );
  }
  if (candidate) {
    return (
      <ConfirmCandidate
        account={account}
        me={me}
        candidate={candidate}
        take={(c) => run.current?.take(c) ?? c}
        onAdded={() => setAdded(candidate.device)}
        onCancel={() => {
          endRun();
          abandonCandidate(candidate);
          setCandidate(null);
        }}
      />
    );
  }
  const choose = (m: AddMode) => {
    // Away from the code: a run still waiting for its answer ends here (the code is spent).
    if (m !== "code") endRun();
    setMode(m);
    setError(null);
  };
  return (
    <div data-testid="add-device-pairing" data-mode={mode} className="flex flex-col gap-2 rounded-md border border-border p-3">
      {full && <LimitNote hit={full} />}
      <Tabs
        value={mode}
        onChange={choose}
        options={[
          { id: "code", label: t("enter a code") },
          { id: "scan", label: t("scan its QR code") },
          { id: "paste", label: t("paste its text") },
        ]}
      />
      {mode === "paste" && <PasteOffer onText={(text) => void fromText(text)} />}
      {mode === "scan" && <QrScanner accept={scannedOffer} onText={(text) => void fromText(text)} onAgain={() => setError(null)} onEnterCode={() => choose("code")} />}
      {mode === "code" && (
        <EnterCode
          account={account}
          device={device}
          focus={focusCode}
          newRun={() => {
            endRun();
            run.current = new CodeRun({ api: account.api, token: account.session.token, account: account.account });
            return run.current;
          }}
          onCandidate={setCandidate}
        />
      )}
      <ErrorLine message={error} />
      <button type="button" className={quiet} onClick={onDone}>
        {t("cancel")}
      </button>
    </div>
  );
}

/**
 * Whether a QR code the camera read is one to stop at: a pairing code this
 * page reads, or one of a newer Droppen — said so (`errorText`), not scanned
 * past as if it were no pairing code at all. Exported for the tests.
 */
export function scannedOffer(text: string): boolean {
  try {
    offerFromText(text);
    return true;
  } catch (error) {
    return error instanceof PairingError && error.kind === "newerOffer";
  }
}

function PasteOffer({ onText }: { onText: (text: string) => void }) {
  const { t } = useTranslation();
  const [text, setText] = useState("");
  return (
    <form
      className="flex flex-col gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (text.trim()) onText(text);
      }}
    >
      <p className="text-xs leading-5 text-muted">{t("On the new browser, sign in to this account and copy the text under its QR code.")}</p>
      <textarea
        value={text}
        onChange={(e) => setText(e.target.value)}
        rows={3}
        spellCheck={false}
        autoComplete="off"
        placeholder={t("the text under its QR code")}
        className={cn(field, "h-auto py-1.5 break-all")}
      />
      <div className="flex gap-2">
        <button type="submit" data-variant="primary" className={primary} disabled={!text.trim()}>
          <ClipboardIcon className="size-3.5" />
          {t("read it")}
        </button>
        {navigator.clipboard?.readText && (
          <button
            type="button"
            className={quiet}
            onClick={() => {
              void navigator.clipboard.readText().then((v) => {
                setText(v);
                if (v.trim()) onText(v);
              });
            }}
          >
            {t("paste from clipboard")}
          </button>
        )}
      </div>
    </form>
  );
}

function EnterCode({
  account,
  device,
  focus,
  newRun,
  onCandidate,
}: {
  account: CloudAccount;
  /** The device this is about (`AddDevice`): its code is picked over a newer one of another's. */
  device?: string;
  focus: boolean;
  newRun: () => CodeRun;
  onCandidate: (c: Candidate) => void;
}) {
  const { t } = useTranslation();
  const [pairings, setPairings] = useState<PairingSummary[] | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  // The person picked one themselves: theirs stays.
  const byHand = useRef(false);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [wrong, setWrong] = useState(false);
  useEffect(() => {
    let live = true;
    const load = async () => {
      try {
        const list = await account.api.pairings(account.session.token);
        if (!live) return;
        setPairings(list);
        const about = device && !byHand.current ? list.filter((x) => x.device === device).at(-1) : undefined;
        setPicked((p) => about?.id ?? (p && list.some((x) => x.id === p) ? p : (list.at(-1)?.id ?? null)));
      } catch (err) {
        if (live) setError(errorText(err));
      }
    };
    void load();
    const timer = setInterval(() => void load(), 3000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [account, device]);
  const digits = code.replace(/\D/g, "");
  const pairing = pairings?.find((p) => p.id === picked) ?? null;
  return (
    <form
      className="flex flex-col gap-2"
      onSubmit={async (e) => {
        e.preventDefault();
        if (busy || !pairing || digits.length !== 8) return;
        setBusy(true);
        setError(null);
        setWrong(false);
        const run = newRun();
        try {
          const c = await run.start(pairing, digits);
          // Ended meanwhile (the code tab left, the screen gone): nothing to confirm.
          if (run.ended) {
            abandonCandidate(c);
            return;
          }
          onCandidate(c);
        } catch (err) {
          // One guess per code: whatever went wrong, this code is spent.
          setWrong(true);
          setError(errorText(err));
          setCode("");
          setBusy(false);
        }
      }}
    >
      <p className="text-xs leading-5 text-muted">{t("Type the 8 digits the new device shows. If it shows a QR code, choose “8-digit code” there.")}</p>
      {pairings === null ? (
        <CircleNotchIcon className="size-4 animate-spin text-faint" />
      ) : pairings.length === 0 ? (
        <p className="flex items-center gap-2 text-2xs text-faint">
          <CircleNotchIcon className="size-3 animate-spin" />
          {t("no device is showing a code yet…")}
        </p>
      ) : (
        <ul className="flex flex-col gap-1">
          {pairings.map((p) => (
            <li key={p.id}>
              <label className="flex items-center gap-2 font-mono text-2xs text-muted">
                <input type="radio" name="pairing" checked={picked === p.id} onChange={() => { byHand.current = true; setPicked(p.id); }} />
                <span className="text-fg">{p.device}</span>
                <span className="text-faint">{formatRelative(new Date(p.createdMs).toISOString())}</span>
                {/* Any full device may close one it does not recognise (M2 re-review). */}
                <button
                  type="button"
                  className={cn(quiet, "ml-auto h-5 px-1.5 text-2xs")}
                  title={t("close this pairing (not a device of yours?)")}
                  onClick={() => {
                    void account.api
                      .closePairing(account.session.token, p.id)
                      .then(() => setPairings((list) => (list ?? []).filter((x) => x.id !== p.id)))
                      .catch((err: unknown) => setError(errorText(err)));
                  }}
                >
                  {t("close")}
                </button>
              </label>
            </li>
          ))}
        </ul>
      )}
      <input
        value={code}
        onChange={(e) => setCode(e.target.value)}
        inputMode="numeric"
        autoComplete="one-time-code"
        aria-label={t("the 8 digits the new device shows")}
        autoFocus={focus}
        placeholder="0000 0000"
        maxLength={9}
        className={cn(field, "text-center text-base tracking-[0.3em]")}
      />
      {wrong && (
        <p className="flex items-start gap-1.5 text-2xs text-danger">
          <WarningIcon className="mt-0.5 size-3 shrink-0" />
          {t("That did not work, and the code is spent. On the new device, start again for a new code.")}
        </p>
      )}
      <ErrorLine message={wrong ? null : error} />
      <button type="submit" data-variant="primary" className={primary} disabled={busy || !pairing || digits.length !== 8}>
        {busy ? <CircleNotchIcon className="size-3.5 animate-spin" /> : <HashIcon className="size-3.5" />}
        {t("check the code")}
      </button>
    </form>
  );
}

/**
 * The candidate's fingerprint, compared, and the pairing: a browser or phone
 * is added as a full device, always — there is no choice to make (chain v2's
 * full device, v3's admin). One that pairs again keeps what it is.
 * Exported for the render tests.
 */
export function ConfirmCandidate({
  account,
  me,
  candidate,
  take = (c) => c,
  onAdded,
  onCancel,
}: {
  account: Pick<CloudAccount, "chain" | "pairDevice"> & Partial<Pick<CloudAccount, "onChange" | "heldBack">>;
  me: ReturnType<typeof useMe>;
  candidate: Candidate;
  /** The candidate as it goes to be added: a code run's, with the claim that came meanwhile (`CodeRun.take`). */
  take?: (c: Candidate) => Candidate;
  onAdded: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  // The chain as it moves on while this is open (a join replaced meanwhile is said at once).
  useAccountVersion(account.onChange ? (account as CloudAccount) : null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [limit, setLimit] = useState<LimitHit | null>(null);
  const record = account.chain?.deviceRecord(candidate.device);
  // While this device holds an activation back it pairs no device, not even one already listed (`CloudAccount.pairDevice`): said before the click.
  const held = account.heldBack ?? null;
  // Waiting after a passkey join when this was read: approving it is what this does.
  const [joining] = useState(() => record?.viaPasskey != null && record.status.type === "pending");
  // …and a newer join (or a removal) took its place meanwhile: nothing to approve any more.
  const replaced = joining && !busy && record?.status.type !== "pending";
  if (replaced) {
    return (
      <div data-testid="join-replaced" className="flex flex-col gap-2 rounded-md border border-fg p-3">
        <Note tone="danger">
          <p className="text-xs leading-5 text-muted">
            {t("{{id}} no longer waits to join: a newer join with the same passkey replaced it, or a device removed it. Nothing was approved.", { id: candidate.device })}
          </p>
        </Note>
        <button type="button" className={quiet} onClick={onCancel}>
          {t("close")}
        </button>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-2 rounded-md border border-fg p-3">
      <span className="font-mono text-xs text-fg">
        {joining
          ? t("approve {{id}}, which asked to join with a passkey?", { id: candidate.device })
          : record
            ? t("{{id}} is in this account already: send it its keys again?", { id: candidate.device })
            : t("add {{id}} to this account?", { id: candidate.device })}
      </span>
      <p className="text-xs leading-5 text-muted">{t("Check that the new device shows the same fingerprint:")}</p>
      <div className="rounded-sm border border-border bg-raised p-2.5 text-center">
        <Fingerprint value={candidate.fingerprint} />
      </div>
      {limit && <LimitNote hit={limit} action={{ label: t("devices"), onClick: onCancel }} />}
      {held && (
        <Note tone="danger">
          <p data-testid="pairing-held" className="text-xs leading-5 text-muted">
            {t("approve or remove the device whose activation is held back first")}
          </p>
        </Note>
      )}
      <ErrorLine message={error} />
      <div className="flex gap-2">
        <button
          type="button"
          data-variant="primary" className={primary}
          disabled={busy || !!held}
          onClick={async () => {
            setBusy(true);
            setError(null);
            setLimit(null);
            try {
              // An addition (not a device pairing again): the plan's device
              // limit, freshly read, before anything is signed (§4.3).
              if (me && !account.chain?.deviceRecord(candidate.device)) {
                const hit = await freshLimit(me, DEVICES_KEY, (err) => console.warn("cloud: /v1/me before adding a device:", err));
                if (hit) {
                  setLimit(hit);
                  setBusy(false);
                  return;
                }
              }
              // Every browser or phone is a full device (a decision of 2026-10-20).
              await account.pairDevice(take(candidate), { admin: true });
              onAdded();
              me?.soon();
            } catch (err) {
              const hit = limitOf(err);
              if (hit) setLimit(hit);
              else setError(errorText(err));
              setBusy(false);
            }
          }}
        >
          {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
          {joining ? t("the fingerprints match: approve it") : t("the fingerprints match: add it")}
        </button>
        <button type="button" className={quiet} disabled={busy} onClick={onCancel}>
          {t("cancel")}
        </button>
      </div>
    </div>
  );
}

/**
 * While an activation is held back, removing anyone but the device it
 * activates would go on the hub's chain past it (M2 re-review N1): only the
 * veto of that device is offered, and it takes out what the device brought in.
 */
export function blockedByHold(account: Pick<CloudAccount, "heldBack">, device: string): boolean {
  const held = account.heldBack;
  return !!held && held.device !== device;
}
