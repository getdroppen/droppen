import { type ReactNode, useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useTimeout } from "usehooks-ts";
import { formatCountdown } from "@/lib/format";
import { useTicker } from "@/lib/ticker";
import { ArrowSquareOutIcon, ArrowsClockwiseIcon, CheckIcon, CircleNotchIcon, ColumnsIcon, DownloadSimpleIcon, TerminalWindowIcon } from "@phosphor-icons/react";
import { hostRefusalText } from "@/api/errors";
import { cn } from "@/lib/cn";
import { type EnrollCode, formatEnrollCode } from "@/lib/e2e";
import { AccountError, type CloudAccount, v3NotWritableError } from "@/lib/hub/account";
import { type AccountView, chainV3Writable, HubApiError, isNetworkError } from "@/lib/hub/api";
import { type DeliveryResult, linkCourier } from "@/lib/hub/deliver";
import type { HubLink } from "@/lib/hub/link";
import { atLimit, HOSTS_KEY, type LimitHit, limitOf } from "@/lib/hub/plan";
import { CapsLabel } from "@/components/ui/caps-label";
import type { MachineKey } from "@/lib/machines/key";
import type { MachineInfo } from "@/lib/machines/runtime";
import { type Availability, AVAILABILITY, codeInstallCommand, downloadHref, INSTALL_COMMAND, MANUAL_JOIN_GUIDE_URL, otherHub, RELEASES_URL } from "@/features/landing/get-droppen";
import { freshLimit } from "@/lib/hub/me";
import { fileLink, useLatestRelease } from "@/features/landing/release-files";
import { publicHref } from "@/features/landing/route";
import { agentHub, appHost } from "@/lib/hub/hosts";
import { hubShell, useShellMachines } from "@/features/machines/shells";
import { addHostByCode } from "@/features/link/add-host";
import { clearCachedEnrollCode, getCachedEnrollCode, getEnrollCommit, rememberEnrollCode, trackEnrollCommit } from "./enroll-code-cache";
import { isPhone } from "./is-phone";
import { type NewHost, partnerFor, watchNewHost } from "./onboarding";
import { FirstMachineNote, LimitNote, useMe } from "./plan";
import { makeSideBySide, shellScreenMaker, SideBySideError } from "./side-by-side";
import { canShare, ShareButton } from "./share";
import { CopyButton, ErrorLine, errorText, InstallLocalPasswordNote, Note, OfflineCopyNote, primary, quiet, secondary } from "./ui";

/*
 * Adding a computer that runs AI (docs/local-aggregator.md §3.7 「添加可运行 AI
 * 的设备」): the first way is the guide (`AddComputer`) — install Droppen
 * there, sign it in from its own page (Settings → Access → Droppen → Sign in to
 * Droppen, `features/link`), watch it come online; the other is an
 * enrollment code for the command line (`AddMachine`). It runs
 * AI because it says so, and does not manage the account: a computer that
 * runs AI cannot, yet (review D1 — its agent neither vouches for the chain
 * nor signs). On an account upgraded to chain v3 a new computer waits until
 * the hub takes v3 entries (it gates new hosts).
 */

type DiscardedReason = "none" | "rejected" | "replaced";

type AddState =
  | { kind: "starting" }
  /** The plan's devices that run AI are all in use, or unused one-time codes hold the remaining slots. */
  | { kind: "limit"; hit: LimitHit }
  /** `deadline`: when the code runs out, by this page's clock ({@link codeDeadline}). */
  | { kind: "waiting"; code: EnrollCode; deadline: number }
  /** A reused code was already proved while this page was away: ask before signing the device into the account. */
  | { kind: "confirmAway"; machine: string; busy: boolean; onConfirm: () => void; onReject: () => void }
  /** The person declined an away-proved device, and syncing the chain showed it had already joined. */
  | { kind: "alreadyAdded"; machine: string }
  /** The person declined an away-proved device, and syncing the chain failed so membership could not be checked. */
  | { kind: "syncUncertain"; machine: string }
  | { kind: "adding"; code: EnrollCode }
  | { kind: "key"; code: EnrollCode }
  | { kind: "done"; machine: string; via: DeliveryResult; first: boolean }
  /** The hub says the code ran out before a device proved it. */
  | { kind: "expired" }
  | { kind: "error"; message: string };

/**
 * How long a one-time code is good for at most: the hub's `ENROLLMENT_TTL_MS`,
 * 10 minutes (`POST /v1/enrollments`, docs/hub-api/http.md).
 */
export const ENROLL_CODE_MS = 10 * 60_000;

/**
 * When a code issued at `now` (this page's clock, as the hub answered) runs
 * out, by this page's clock: what the hub's `expires_ms` leaves of it, never
 * more than {@link ENROLL_CODE_MS} — a page clock behind the hub's does not
 * lengthen it. With no word from the hub, or one no clock could square with
 * (already past: a page clock far ahead), the full {@link ENROLL_CODE_MS}.
 */
export function codeDeadline(now: number, expiresMs: number | null | undefined): number {
  const hubLeft = typeof expiresMs === "number" && Number.isFinite(expiresMs) ? expiresMs - now : Number.NaN;
  return now + (hubLeft > 0 ? Math.min(ENROLL_CODE_MS, hubLeft) : ENROLL_CODE_MS);
}

/** The time left until `deadline`, never below 0. */
export function codeTimeLeft(deadline: number, now: number): number {
  return Math.max(0, deadline - now);
}

/** How long the page waits for an earlier in-flight chain write or chain sync before offering an exit. */
export const ENROLL_WAIT_MS = 20_000;

function bounded(promise: Promise<unknown> | undefined, ms: number, signal?: AbortSignal): Promise<boolean> {
  if (!promise) return Promise.resolve(true);
  if (signal?.aborted) return Promise.resolve(false);
  return new Promise<boolean>((resolve) => {
    let settled = false;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      signal?.removeEventListener("abort", onAbort);
      resolve(ok);
    };
    const onAbort = () => finish(false);
    const timer = setTimeout(() => finish(false), ms);
    (timer as { unref?: () => void }).unref?.();
    signal?.addEventListener("abort", onAbort, { once: true });
    void promise.then(() => finish(true), () => finish(false));
  });
}

function DiscardedNotice({ reason }: { reason: DiscardedReason }) {
  const { t } = useTranslation();
  if (reason === "none") return null;
  return (
    <Note tone="warn" className="max-w-xl">
      <span data-testid="enroll-discarded-note" data-signal="warn" className="text-xs leading-5 text-fg">
        {reason === "rejected"
          ? t("The previous command was discarded and that device was not added.")
          : t("The previous command was discarded.")}
      </span>
    </Note>
  );
}

/**
 * The enrollment-code way: a code for `agent enroll`, the agent's proof
 * checked, the computer added (v2's `addMachine` — or, on a chain upgraded to
 * v3, `addDevice3{host}`), and its first key handed over. The code is good
 * for {@link ENROLL_CODE_MS}, counted down on screen; once it runs out, a new
 * one is a click away (a new round: everything starts again).
 */
export function AddMachine(props: { account: CloudAccount; link: HubLink; origin: string; onDone: () => void; waitMs?: number }) {
  const [round, setRound] = useState(0);
  const [discardedReason, setDiscardedReason] = useState<DiscardedReason>("none");
  const onNewCode = useCallback((reason: DiscardedReason = "none") => {
    clearCachedEnrollCode();
    setDiscardedReason(reason);
    setRound((n) => n + 1);
  }, []);
  return <AddMachineRound key={round} {...props} discardedReason={discardedReason} onNewCode={onNewCode} />;
}

function AddMachineRound({
  account,
  link,
  origin,
  onDone,
  onNewCode,
  discardedReason,
  waitMs = ENROLL_WAIT_MS,
}: {
  account: CloudAccount;
  link: HubLink;
  origin: string;
  onDone: () => void;
  onNewCode: (reason?: DiscardedReason) => void;
  discardedReason: DiscardedReason;
  waitMs?: number;
}) {
  const { t } = useTranslation();
  const [state, setState] = useState<AddState>({ kind: "starting" });
  const me = useMe(account, link);
  // The hub's own address, which the device dials (not the app host this page may be on).
  const hubUrl = agentHub(origin);
  useEffect(() => {
    const abort = new AbortController();
    const mount = new AbortController();
    const cacheKey = { account: account.account, deviceId: account.deviceId, origin };
    void (async () => {
      const store = me;
      let before = (account.chain?.hosts() ?? []).filter((m) => m.status.type === "active").length;
      let reused = false;
      try {
        // The plan's limit of devices that run AI first (§3.8): at it, nothing is started.
        // The hub checks too (enrollments in progress count), answered below.
        const hit = await freshLimit(store, HOSTS_KEY, (error) => console.warn("cloud: /v1/me before adding a machine:", error));
        if (abort.signal.aborted) return;
        if (hit) {
          clearCachedEnrollCode();
          return setState({ kind: "limit", hit });
        }
        before = (account.chain?.hosts() ?? []).filter((m) => m.status.type === "active").length;
        // On a v3 chain the hub must take v3 entries (it gates a new host): said before a code is issued.
        const notWritable = v3NotWritableError(account.chain?.isV3, store?.view);
        if (notWritable) throw notWritable;
        // Reuse an unexpired code already issued in this tab so leaving and coming back does not consume another slot.
        const cached = getCachedEnrollCode(cacheKey, Date.now());
        reused = cached !== null;
        // If a previous visit for this exact code is still committing to the chain, wait for its outcome first instead of asking.
        const inflight = cached ? getEnrollCommit(cacheKey) : null;
        if (cached && inflight) {
          setState({ kind: "adding", code: cached.code });
          let late = false;
          const remaining = Math.min(waitMs, Math.max(0, cached.deadline - Date.now()));
          await new Promise<void>((resolve) => {
            if (abort.signal.aborted) return resolve();
            let settled = false;
            let offClear: () => void = () => undefined;
            const done = () => {
              if (settled) return;
              settled = true;
              clearTimeout(timer);
              offClear();
              abort.signal.removeEventListener("abort", done);
              resolve();
            };
            const expire = () => {
              late = true;
              done();
            };
            const timer = setTimeout(expire, remaining);
            (timer as { unref?: () => void }).unref?.();
            offClear = inflight.onClear(expire);
            abort.signal.addEventListener("abort", done, { once: true });
            void inflight.promise.then(done, done);
          });
          if (abort.signal.aborted) return;
          if (late) return setState({ kind: "syncUncertain", machine: inflight.machine });
        }
        // Sync the chain before reusing a code so a device whose earlier append reply was lost is recognized and handed its key.
        if (cached && !inflight) setState({ kind: "waiting", code: cached.code, deadline: cached.deadline });
        if (cached) await bounded(account.sync?.(), waitMs, abort.signal);
        let mine = cached?.code ?? null;
        if (abort.signal.aborted) return;
        const added = await addHostByCode(account, {
          // Read again as it is signed: on a v3 chain the hub must take v3 entries (it gates a new host).
          writable: () => chainV3Writable(store?.view),
          courier: linkCourier(link, account, undefined, hubShell()?.relays),
          existing: cached ? { code: cached.code, expiresMs: cached.deadline } : undefined,
          onCommit: (machine, work) => {
            trackEnrollCommit(cacheKey, machine.id, work);
            if (!abort.signal.aborted) {
              setState((s) => (s.kind === "waiting" ? { kind: "adding", code: s.code } : s));
            }
          },
          confirmProved: cached
            ? (machine, firstPoll) => {
                if (!firstPoll) return Promise.resolve(true);
                return new Promise<boolean>((resolve) => {
                  if (abort.signal.aborted) return resolve(false);
                  let settled = false;
                  let rejecting = false;
                  const finish = (ok: boolean) => {
                    if (settled) return;
                    settled = true;
                    abort.signal.removeEventListener("abort", onAbort);
                    resolve(ok);
                  };
                  const onAbort = () => finish(false);
                  abort.signal.addEventListener("abort", onAbort, { once: true });
                  const handleConfirm = () => {
                    if (rejecting || settled) return;
                    setState({ kind: "adding", code: cached.code });
                    finish(true);
                  };
                  const handleReject = () => {
                    if (rejecting) return;
                    rejecting = true;
                    // Abort this round first so an immediately prior click on confirm cannot commit.
                    abort.abort();
                    finish(false);
                    clearCachedEnrollCode();
                    setState({
                      kind: "confirmAway",
                      machine: machine.id,
                      busy: true,
                      onConfirm: handleConfirm,
                      onReject: handleReject,
                    });
                    void (async () => {
                      const synced = await bounded(account.sync?.(), waitMs, mount.signal);
                      if (mount.signal.aborted) return;
                      if (account.chain?.machine(machine.id)) {
                        return setState({ kind: "alreadyAdded", machine: machine.id });
                      }
                      if (!synced) {
                        return setState({ kind: "syncUncertain", machine: machine.id });
                      }
                      onNewCode("rejected");
                    })();
                  };
                  setState({
                    kind: "confirmAway",
                    machine: machine.id,
                    busy: false,
                    onConfirm: handleConfirm,
                    onReject: handleReject,
                  });
                });
              }
            : undefined,
          onCode: (code, expiresMs) => {
            mine = code;
            const deadline = cached ? cached.deadline : codeDeadline(Date.now(), expiresMs);
            if (!cached && (!abort.signal.aborted || getCachedEnrollCode(cacheKey, Date.now()) === null)) {
              rememberEnrollCode(cacheKey, code, deadline, account.life?.signal);
            }
            if (!abort.signal.aborted) setState({ kind: "waiting", code, deadline });
          },
          onStep: (step) => {
            if (step === "key" && !abort.signal.aborted) clearCachedEnrollCode();
            if (!abort.signal.aborted && step === "key") {
              setState((state) => (state.kind === "waiting" || state.kind === "adding" ? { kind: "key", code: state.code } : state));
            }
          },
          signal: abort.signal,
        });
        if (abort.signal.aborted) {
          const held = getCachedEnrollCode(cacheKey);
          const secret = mine?.secret;
          if (held && secret && held.code.secret.every((b, i) => b === secret[i])) clearCachedEnrollCode();
          return;
        }
        clearCachedEnrollCode();
        setState({ kind: "done", machine: added.machine, via: added.result, first: before === 0 });
        // Its usage and copy from now on.
        me?.soon();
      } catch (err) {
        if (abort.signal.aborted) return;
        const hit = limitOf(err);
        if (hit) {
          clearCachedEnrollCode();
          return setState({ kind: "limit", hit });
        }
        if (err instanceof AccountError && err.kind === "expired") {
          clearCachedEnrollCode();
          return setState({ kind: "expired" });
        }
        if (reused && err instanceof HubApiError && err.status === 404) {
          clearCachedEnrollCode();
          return setState({ kind: "expired" });
        }
        if (!isNetworkError(err)) clearCachedEnrollCode();
        setState({ kind: "error", message: errorText(err) });
      }
    })();
    return () => {
      mount.abort();
      abort.abort();
    };
  }, [account, link, me, onNewCode, origin, waitMs]);

  const pad = "px-6 py-5 max-md:px-4";
  if (state.kind === "starting") return <div className={pad}><CircleNotchIcon className="size-4 animate-spin text-faint" /></div>;
  if (state.kind === "confirmAway") {
    return (
      <div data-testid="enroll-confirm-away-panel" className={pad}>
        <Note tone="warn" className="max-w-xl">
          <span data-signal="warn" className="font-mono text-xs text-warn-fg">
            {t("A device used this one-time code while you were away. Is it yours?")}
          </span>
          <p className="font-mono text-xs text-fg">{t("Device: {{id}}", { id: state.machine })}</p>
          <p data-testid="enroll-confirm-away-hint" className="text-xs leading-5 text-muted">
            {t("Check the command output on your device — it is yours only if the device ID shown there matches this one.")}
          </p>
          <div className="flex flex-wrap gap-2">
            <button type="button" autoFocus disabled={state.busy} data-variant="primary" data-testid="enroll-reject-away" className={primary} onClick={state.onReject}>
              {t("Not mine — get a new code")}
            </button>
            <button type="button" disabled={state.busy} data-testid="enroll-confirm-away" className={secondary} onClick={state.onConfirm}>
              {t("Yes, add it")}
            </button>
          </div>
        </Note>
      </div>
    );
  }
  if (state.kind === "alreadyAdded") {
    return (
      <div data-testid="enroll-already-added" className={pad}>
        <Note tone="danger" className="max-w-xl">
          <span data-signal="failed" className="text-xs leading-5 text-danger">
            {t("{{id}} is already in your account. Remove it in My devices if it is not yours.", { id: state.machine })}
          </span>
          <div className="flex flex-wrap gap-2">
            <button type="button" data-variant="primary" data-testid="enroll-open-devices" className={primary} onClick={onDone}>
              {t("my devices")}
            </button>
            <button type="button" data-testid="enroll-new-code" className={quiet} onClick={() => onNewCode("none")}>
              <ArrowsClockwiseIcon className="size-3.5" />
              {t("new code")}
            </button>
          </div>
        </Note>
      </div>
    );
  }
  if (state.kind === "syncUncertain") {
    return (
      <div data-testid="enroll-sync-uncertain" className={pad}>
        <Note tone="warn" className="max-w-xl">
          <span data-signal="warn" className="text-xs leading-5 text-fg">
            {t("Could not verify whether {{id}} joined your account. Check My devices before getting a new one-time code.", { id: state.machine })}
          </span>
          <div className="flex flex-wrap gap-2">
            <button type="button" data-variant="primary" data-testid="enroll-open-devices" className={primary} onClick={onDone}>
              {t("my devices")}
            </button>
            <button type="button" data-testid="enroll-new-code" className={secondary} onClick={() => onNewCode("none")}>
              <ArrowsClockwiseIcon className="size-3.5" />
              {t("new code")}
            </button>
          </div>
        </Note>
      </div>
    );
  }
  if (state.kind === "error") {
    return (
      <div className={cn(pad, "flex flex-col gap-3")}>
        <DiscardedNotice reason={discardedReason} />
        <ErrorLine message={state.message} />
        <div className="flex flex-wrap gap-2">
          <button type="button" data-variant="primary" data-testid="enroll-new-code" className={primary} onClick={() => onNewCode("none")}>
            <ArrowsClockwiseIcon className="size-3.5" />
            {t("new code")}
          </button>
          <button type="button" className={quiet} onClick={onDone}>
            {t("cancel")}
          </button>
        </div>
      </div>
    );
  }
  if (state.kind === "limit") {
    return (
      <div className={cn(pad, "flex flex-col gap-3")}>
        <DiscardedNotice reason={discardedReason} />
        <LimitNote hit={state.hit} action={{ label: t("devices"), onClick: onDone }} />
      </div>
    );
  }
  if (state.kind === "done") {
    return (
      <div className={pad}>
        <Note tone="ok">
          <span data-signal="ok" className="font-mono text-xs text-ok">{t("device added: {{id}}", { id: state.machine })}</span>
          <p className="text-xs leading-5 text-muted">
            {state.via.via === "channel"
              ? t("Its key was handed over end to end.")
              : state.via.via === "mailbox"
                ? state.via.reason === "unconfirmed"
                  ? t("A fresh channel could not open yet (waiting for another device to confirm the change): its key waits for it, sealed, in its mailbox.")
                  : t("Its key waits for it, sealed, in its mailbox.")
                : t("It refused its key: {{message}}", { message: hostRefusalText(state.via.code) ?? state.via.message })}
          </p>
          {state.first && <FirstMachineNote plan={me?.plan ?? null} />}
          <p className="text-xs text-muted">{t("The install command starts Droppen there by itself; a server started some other way connects once it restarts.")}</p>
          <button type="button" className={cn(quiet, "self-start")} onClick={onDone}>
            {t("done")}
          </button>
        </Note>
      </div>
    );
  }
  return (
    <CodeRoundView
      state={state}
      hubUrl={hubUrl}
      discardedReason={discardedReason}
      onNewCode={() => onNewCode(state.kind === "waiting" ? "replaced" : "none")}
      onCancel={onDone}
    />
  );
}

/**
 * A round of the one-time code, once it is issued: the command to run there
 * with the time it has left, counted down, and that this page has to stay
 * open (it is what adds the device); the progress once the device proved it;
 * and, once it ran out — by this page's count, or the hub's word — a new
 * code. `now` stands in for the clock (tests).
 */
export function CodeRoundView({
  state,
  hubUrl,
  onNewCode,
  onCancel,
  discardedReason = "none",
  now: fixedNow,
}: {
  state: Extract<AddState, { kind: "waiting" | "adding" | "key" | "expired" }>;
  hubUrl: string;
  onNewCode: () => void;
  onCancel: () => void;
  discardedReason?: DiscardedReason;
  now?: number;
}) {
  const { t } = useTranslation();
  // On a phone the command has to reach another device: the system's share sheet, where there is one.
  const [share, setShare] = useState(() => isPhone() && canShare());
  const ticking = state.kind === "waiting" && fixedNow === undefined;
  const clock = useTicker(1000, ticking);
  const now = fixedNow ?? clock;
  const pad = "px-6 py-5 max-md:px-4";
  const left = state.kind === "waiting" ? codeTimeLeft(state.deadline, now) : null;
  // Run out: the hub said so, or this page's count did (the hub's ran out a moment before). A device that proved it in time is still added.
  if (state.kind === "expired" || left === 0) {
    return (
      <div data-testid="enroll-expired" className={pad}>
        <Note tone="warn" className="max-w-xl">
          <span data-signal="warn" className="font-mono text-xs text-warn-fg">
            {t("This code has expired.")}
          </span>
          <p className="text-xs leading-5 text-muted">{t("No device used it in time. Get a new code, and run the new command on that device.")}</p>
          <div className="flex flex-wrap gap-2">
            <button type="button" data-variant="primary" data-testid="enroll-new-code" className={primary} onClick={onNewCode}>
              <ArrowsClockwiseIcon className="size-3.5" />
              {t("new code")}
            </button>
            <button type="button" className={quiet} onClick={onCancel}>
              {t("cancel")}
            </button>
          </div>
        </Note>
      </div>
    );
  }
  const code = formatEnrollCode(state.code);
  // The code in the installer's environment, never on a command line another
  // user of that device could read (`ps`); the installer hands it to the
  // server on standard input.
  const command = codeInstallCommand(code, hubUrl);
  const manualGuideParts = t("Set up by hand there? Follow the steps in the {{guide}}.", { guide: "\0" }).split("\0");
  return (
    <div data-testid="enroll-code" data-state={state.kind} className="grid md:grid-cols-2">
      <div className={cn(pad, "flex flex-col gap-3 md:border-r md:border-border")}>
        {state.kind === "waiting" && <DiscardedNotice reason={discardedReason} />}
        <p className="text-xs leading-5 text-muted">{t("For Linux, a server, or any device whose browser you would rather not sign in on: it joins your account from its command line.")}</p>
        <CapsLabel>{t("01 · on that device, run")}</CapsLabel>
        <code data-testid="enroll-command" className="rounded-sm border border-border bg-raised px-2.5 py-2 font-mono text-2xs break-all text-fg select-all">
          {command}
        </code>
        {share ? (
          <>
            <div className="flex flex-wrap gap-2">
              <ShareButton text={command} title={t("Set up Droppen")} label={t("share command")} testId="enroll-share" onFailed={() => setShare(false)} />
              <CopyButton text={command} label={t("copy command")} />
            </div>
            <p data-testid="enroll-share-note" className="text-2xs leading-4 text-muted">
              {t("Send it only to yourself: until it is used, whoever runs it adds their device to your account.")}
            </p>
          </>
        ) : (
          <div className="flex">
            <CopyButton text={command} label={t("copy command")} />
          </div>
        )}
        <InstallLocalPasswordNote />
        <p className="text-2xs leading-4 text-muted">
          {t("Already installed there with our install script? Run this command: it updates Droppen, joins your account, keeps your data, and restarts the service.")}
        </p>
        <p className="text-2xs leading-4 text-muted">
          {t("Using the Droppen app there? Sign in from its Settings → Access → Droppen → Sign in to Droppen instead.")}
        </p>
        <p className="text-2xs leading-4 text-muted">
          {manualGuideParts[0]}
          <a
            href={MANUAL_JOIN_GUIDE_URL}
            target="_blank"
            rel="noopener noreferrer"
            data-testid="enroll-manual-guide"
            className="inline-flex min-h-[44px] items-center -my-3.5 text-fg underline underline-offset-2 hover:no-underline md:inline md:min-h-0 md:m-0"
          >
            {t("install guide")}
          </a>
          {manualGuideParts[1]}
        </p>
      </div>
      <div className={cn(pad, "flex flex-col gap-3")}>
        <CapsLabel>{t("02 · waiting for it")}</CapsLabel>
        <p className="flex items-center gap-2 text-xs text-faint">
          <CircleNotchIcon className="size-3 shrink-0 animate-spin" />
          {state.kind === "key"
            ? t("added; handing the device its key (end to end if it comes online, else by mailbox)…")
            : state.kind === "adding"
              ? t("proof checked; adding the device…")
              : t("waiting for the device to prove it holds this code (valid for 10 minutes)…")}
        </p>
        {left !== null && (
          <p data-testid="enroll-countdown" className="font-mono text-xs text-fg tabular-nums" aria-live="off">
            {t("The code expires in {{time}}.", { time: formatCountdown(left) })}
          </p>
        )}
        <p data-testid="enroll-keep-open" className="text-xs leading-5 font-medium text-fg">
          {t("Keep this page open: it is what adds the device once the command runs there.")}
        </p>
        {state.kind === "waiting" && (
          <button type="button" data-testid="enroll-new-code" className={cn(quiet, "self-start")} onClick={onNewCode}>
            <ArrowsClockwiseIcon className="size-3.5" />
            {t("new code")}
          </button>
        )}
      </div>
    </div>
  );
}

/** Why chain v3 cannot be written for the account now: the hub itself, or computers that do not read it yet. */
export type V3Blocker = "hub" | "computers";

/**
 * Why chain v3 cannot be written now, by `/v1/me`'s `chain_v3`: `null` when
 * it can (`writable`); `hub` when the hub does not write it (`mode` `read` or
 * `off`, or a hub that predates it) — whatever the computers run; else
 * `computers` (the hub writes it once every computer reads it: `waiting`).
 * Not known yet (no view): `null`, so nothing is blamed.
 */
export function v3Blocker(view: Pick<AccountView, "chainV3"> | null | undefined): V3Blocker | null {
  if (!view || chainV3Writable(view)) return null;
  return view.chainV3?.mode === "write" ? "computers" : "hub";
}

/**
 * Why a chain v3 choice is not open yet (`blocker`): the hub does not take
 * v3 entries for the account — on Droppen's side, not the computers' — or a
 * computer runs an older Droppen (which ones, if the hub says). Nothing
 * while it is not known.
 */
export function V3Pending({ waiting, blocker = "computers" }: { waiting: string[]; blocker?: V3Blocker | null }) {
  const { t } = useTranslation();
  if (!blocker) return null;
  return (
    <p data-testid="v3-pending" data-blocker={blocker} className="text-2xs leading-4 text-muted">
      {blocker === "hub"
        ? waiting.length
          ? t("Not available yet: the hub does not take chain v3 changes for this account yet, and Droppen on {{hosts}} needs an update too.", { hosts: waiting.join(", ") })
          : t("Not available yet: the hub does not take chain v3 changes for this account yet — that is on Droppen's side, not your devices'.")
        : waiting.length
          ? t("Not available yet: update Droppen on {{hosts}} first.", { hosts: waiting.join(", ") })
          : t("Not available yet: Droppen turns this on once it is updated on every device of the account that runs AI.")}
    </p>
  );
}

/** Where the guide is: its three steps, or the one-time code instead. */
export type GuideMode = "guide" | "code";

/**
 * 「添加可运行 AI 的设备」 (docs/local-aggregator.md §3.7, §4): a guide that
 * needs nobody to walk the person through it, live from start to end.
 *
 * 1. Install Droppen on that device: the Droppen App, which signs itself in
 *    (`APP_AVAILABLE`, `APP_SIGN_IN_AVAILABLE`) — else the install line
 *    (`get-droppen.ts`), copied in a click, and the download page for the
 *    rest.
 * 2. In the App, or on the page the install opens, 「登录 Droppen」 (S1-3's `/link`): a droppen.app
 *    window opens on that device, signs in to this account — a browser new
 *    to the account is paired first, from here (`pairWith`) — shows the
 *    fingerprint that page shows, and adds the device.
 * 3. 「正在等新设备上线…」: the shell's machine list (the account's chain,
 *    followed live) gains it, and its presence says it is online
 *    (`watchNewHost`) — nothing is dialled for it. Then, with another device
 *    that runs AI in the account, 「放进同一个屏幕」 makes a screen with both
 *    on the main device and opens it (`side-by-side.ts`).
 *
 * The one-time code for its command line (`AddMachine`) stands beside them,
 * of the same weight and with who it is for: Linux, a server, or a device
 * whose browser the person would rather not sign in on. On a phone it comes
 * first: its command is what a phone can send to that device. A
 * device that runs AI is never a full device (review D1: the chain keeps it
 * so, and nothing here says so); on an account upgraded to chain v3, only
 * while the hub takes v3 entries (it gates new hosts).
 */
export function AddComputer({
  account,
  link,
  origin,
  onDone,
  pairWith,
  availability = AVAILABILITY,
  initialMode = "guide",
}: {
  account: CloudAccount;
  link: HubLink;
  origin: string;
  onDone: () => void;
  /** The pairing that adds a browser or phone (`devices.tsx`), for a sign-in window whose browser is new to the account. */
  pairWith?: (onDone: () => void) => ReactNode;
  /** Whether the Droppen App is out, and whether it signs in to Droppen (`get-droppen.ts`; tests pass others). */
  availability?: Availability;
  /** Open on the steps, or on the one-time code (the first-run card's way for a device with no browser). */
  initialMode?: GuideMode;
}) {
  const { t } = useTranslation();
  const me = useMe(account, link);
  const blocked = account.chain?.isV3 === true && !chainV3Writable(me?.view);
  const [mode, setMode] = useState<GuideMode>(initialMode);
  const [pairing, setPairing] = useState(false);
  const machines = useShellMachines();
  // The devices that run AI as the guide opened: a new one is any other.
  const [before] = useState<ReadonlySet<MachineKey>>(() => new Set(hubShell()?.machines().get().map((m) => m.key) ?? activeHosts(account)));
  const watch = useNewHost(before, machines);
  // The App's file, as the hub names it: asked only when the guide offers the App.
  const latest = useLatestRelease(availability.app && availability.appSignIn ? undefined : null);
  const full = atLimit(me?.plan, HOSTS_KEY);
  if (mode === "code") {
    return (
      <>
        <div className="border-b border-border px-6 py-3 max-md:px-4">
          <OfflineCopyNote className="max-w-[44rem]" />
        </div>
        <AddMachine account={account} link={link} origin={origin} onDone={onDone} />
      </>
    );
  }
  if (watch.kind === "ready") return <NewDeviceReady account={account} added={watch.info} machines={machines} onDone={onDone} />;
  const hub = otherHub(agentHub(origin)) ? agentHub(origin) : null;
  const step = "flex min-w-0 flex-col gap-3 px-6 py-4 max-md:px-4";
  // The App, as it signs itself in (`APP_SIGN_IN_AVAILABLE`; off, in a preview, the background install): this guide is how a device joins the account.
  const viaApp = availability.app && availability.appSignIn;
  // On a phone, the way that asks least of the device it is for comes first: one command to send there, nothing to sign in to.
  const codeFirst = isPhone();
  // The rule between the two is the second one's: at its left, or above it where they stand one over the other.
  const second = "border-border md:border-l max-md:border-t";
  const appWay = (
    <section key="app" data-testid="add-way-app" className={cn("flex min-w-0 flex-col", codeFirst && second)}>
      <WayHead
        title={viaApp ? t("With the Droppen App") : t("From its own page")}
        who={t("For a Mac or a Linux desktop. You sign in to Droppen in a browser on that device.")}
      />
      <ol className="flex flex-col">
        <li data-testid="add-step-install" data-app={viaApp} className={step}>
          {viaApp ? (
            <>
              <CapsLabel>{t("01 · install the Droppen App on that device")}</CapsLabel>
              <p className="text-xs leading-5 text-muted">
                {t("On the Mac or Linux desktop your AI runs on, download the Droppen App and open it: Droppen starts there by itself, with no login page.")}
              </p>
              <div className="flex flex-wrap items-center gap-2">
                {/* The latest release's .dmg itself when the hub names it, downloaded in place; else the release page. */}
                <a {...fileLink(latest?.files.macos)} data-testid="add-app-download" className={cn(secondary, "inline-flex items-center gap-1.5")}>
                  <DownloadSimpleIcon className="size-3.5" />
                  {t("Download Droppen App (macOS)")}
                </a>
                <a
                  href={latest?.releasesPage ?? RELEASES_URL}
                  target="_blank"
                  rel="noopener noreferrer"
                  data-testid="add-app-download-linux"
                  className={cn(secondary, "inline-flex items-center gap-1.5")}
                >
                  <DownloadSimpleIcon className="size-3.5" />
                  {t("Linux desktop (AppImage / .deb)")}
                </a>
                <a href={publicHref(downloadHref("macos-app"))} target="_blank" rel="noopener" data-testid="add-download-link" className={cn(quiet, "inline-flex items-center gap-1.5")}>
                  {t("download page")}
                  <ArrowSquareOutIcon className="size-3" />
                </a>
              </div>
            </>
          ) : (
            <>
              <CapsLabel>{t("01 · install Droppen on that device")}</CapsLabel>
              <p data-testid="add-app-soon" className="text-2xs leading-4 text-muted">
                {availability.app
                  ? t("The Droppen App cannot sign in to Droppen yet (that is coming in an update): to add a Mac now, run Droppen in the background.")
                  : t("The Droppen App for Mac is coming soon; until then, Droppen runs in the background.")}
              </p>
              <p className="text-xs leading-5 text-muted">{t("On the Mac or Linux device your AI runs on, open a terminal and run:")}</p>
              <code data-testid="install-command" className="rounded-sm border border-border bg-raised px-2.5 py-2 font-mono text-2xs whitespace-pre-wrap text-fg select-all [overflow-wrap:anywhere]">
                {INSTALL_COMMAND}
              </code>
              <div className="flex flex-wrap items-center gap-2">
                <CopyButton text={INSTALL_COMMAND} label={t("copy command")} />
                <a href={publicHref(downloadHref("macos-bg"))} target="_blank" rel="noopener" data-testid="add-download-link" className={cn(quiet, "inline-flex items-center gap-1.5")}>
                  {t("download page")}
                  <ArrowSquareOutIcon className="size-3" />
                </a>
              </div>
              <p className="text-2xs leading-4 text-muted">{t("It starts Droppen there, makes a local login for it, and opens its page.")}</p>
              <InstallLocalPasswordNote />
            </>
          )}
        </li>
        <li data-testid="add-step-sign-in" className={step}>
          <CapsLabel>{viaApp ? t("02 · in the App, click Sign in to Droppen") : t("02 · on its page, sign in to Droppen")}</CapsLabel>
          <p className="text-xs leading-5 text-muted">
            {viaApp
              ? t("In the Droppen App on that device, click Sign in to Droppen (it is also under Settings → Access → Droppen).")
              : t("On the page that opens on that device, sign in with its local login and click Sign in to Droppen (it is also under Settings → Access → Droppen).")}
          </p>
          <p className="text-xs leading-5 text-muted">
            {t("A {{app}} window opens there: sign in to this account, check that the fingerprint matches the one its page shows, and click add this device.", { app: appHost() })}
          </p>
          {hub && (
            <p data-testid="add-other-hub" className="text-xs leading-5 text-muted">
              {t("This account is on {{hub}}, not droppen.app: on that page, open advanced first and set the hub address to {{hub}}.", { hub })}
            </p>
          )}
          {pairWith &&
            (pairing ? (
              pairWith(() => setPairing(false))
            ) : (
              <p className="text-2xs leading-4 text-muted">
                {t("Is that window's browser new to your account? It shows a code first: add it from here.")}{" "}
                <button type="button" data-testid="add-pair-browser" className="text-fg underline underline-offset-2 hover:no-underline" onClick={() => setPairing(true)}>
                  {t("add a browser or phone")}
                </button>
              </p>
            ))}
        </li>
        <li data-testid="add-step-wait" className={step}>
          <CapsLabel>{t("03 · it comes online here")}</CapsLabel>
          <p data-testid="add-waiting" className="flex items-center gap-2 text-xs text-fg">
            <CircleNotchIcon className="size-3 shrink-0 animate-spin text-faint" />
            {watch.kind === "joined"
              ? t("{{name}} joined the account; waiting for it to come online…", { name: watch.info.name })
              : t("waiting for the new device to come online…")}
          </p>
          <p className="text-2xs leading-4 text-muted">{t("Keep this page open: it notices the new device by itself.")}</p>
        </li>
      </ol>
    </section>
  );
  const codeWay = (
    <section key="code" data-testid="add-way-code" className={cn("flex min-w-0 flex-col", !codeFirst && second)}>
      <WayHead
        title={t("With a one-time code")}
        who={t("For Linux, a server, or any device whose browser you would rather not sign in on.")}
      />
      <div className={step}>
        <p className="text-xs leading-5 text-muted">
          {t("You get one command to run in that device's terminal. It installs Droppen and joins your account: no browser and no sign-in there.")}
        </p>
        <button
          type="button"
          className={cn(secondary, "self-start max-md:min-h-11 max-md:w-full")}
          disabled={blocked}
          onClick={() => setMode("code")}
          data-testid="add-computer-code"
        >
          <TerminalWindowIcon className="size-3.5" />
          {t("show a one-time code")}
        </button>
        <p className="text-2xs leading-4 text-muted">{t("The code works once, within 10 minutes.")}</p>
      </div>
    </section>
  );
  return (
    <div data-testid="add-computer" data-step={watch.kind}>
      <div className="border-b border-border px-6 py-3 max-md:px-4">
        <OfflineCopyNote className="max-w-[44rem]" />
      </div>
      {(full || blocked) && (
        <div className="flex flex-col gap-2 border-b border-border px-6 py-3 max-md:px-4">
          {full && <LimitNote hit={full} />}
          {blocked && <V3Pending waiting={me?.view?.chainV3?.waiting ?? []} blocker={v3Blocker(me?.view)} />}
        </div>
      )}
      {/* Two ways of the same weight, side by side, the App's steps the wider; one above the other where it is narrow. The code's first on a phone or a tablet. */}
      <div data-testid="add-ways" className={cn("grid", codeFirst ? "md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]" : "md:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]")}>{codeFirst ? [codeWay, appWay] : [appWay, codeWay]}</div>
      <div data-testid="add-server" className="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-border px-6 py-3 max-md:px-4">
        <p className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1 text-2xs leading-4 text-muted">
          <span className="font-medium text-fg">{t("Server or running in the background?")}</span>
          <span>{t("Install it with one line:")}</span>
          <a href={publicHref(downloadHref("macos-bg"))} target="_blank" rel="noopener" data-testid="add-server-macos" className="text-fg underline underline-offset-2 hover:no-underline">
            {t("Mac in the background")}
          </a>
          <span aria-hidden="true">·</span>
          <a href={publicHref(downloadHref("linux"))} target="_blank" rel="noopener" data-testid="add-server-linux" className="text-fg underline underline-offset-2 hover:no-underline">
            {t("Linux server")}
          </a>
        </p>
        <button type="button" className={quiet} onClick={onDone}>
          {t("cancel")}
        </button>
      </div>
    </div>
  );
}

/** A way's head: what it is, and who it is for. */
function WayHead({ title, who }: { title: string; who: string }) {
  return (
    <div className="flex flex-col gap-0.5 px-6 pt-5 max-md:px-4">
      <h3 className="text-[13px] leading-5 font-semibold text-fg">{title}</h3>
      <p className="text-xs leading-5 text-muted">{who}</p>
    </div>
  );
}

/** The account's active devices that run AI, by the chain (before the shell has listed them). */
function activeHosts(account: CloudAccount): MachineKey[] {
  return (account.chain?.hosts() ?? []).filter((m) => m.status.type === "active").map((m) => m.info.id);
}

/** {@link watchNewHost} as the list changes, with the time a new device joined and a look again once patience runs out. */
function useNewHost(before: ReadonlySet<MachineKey>, machines: readonly MachineInfo[]): NewHost {
  const [joinedAt, setJoinedAt] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const watch = watchNewHost({ before, machines, joinedAt, now });
  const joined = watch.kind === "joined";
  useEffect(() => {
    if (joined) setJoinedAt((was) => was ?? Date.now());
  }, [joined]);
  // One look again once the patience runs out: its presence may never come.
  useTimeout(() => setNow(Date.now()), joined ? PATIENCE_MS + 50 : null);
  return watch;
}

const PATIENCE_MS = 20_000;

/**
 * The new device is in the account and up. With another device that runs AI,
 * 「现在可以把两台设备放进同一个屏幕」 and the button that does it; with none,
 * the way to open it — and to add the next one.
 */
export function NewDeviceReady({ added, machines, onDone }: { account: CloudAccount; added: MachineInfo; machines: readonly MachineInfo[]; onDone: () => void }) {
  const { t } = useTranslation();
  const shell = hubShell();
  const keys = machines.map((m) => m.key);
  const partner = partnerFor(added.key, { lastShown: shell?.lastShown ?? null, home: shell ? shell.home : null, machines: keys });
  const partnerInfo = machines.find((m) => m.key === partner) ?? null;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const online = added.state === "online";
  const sideBySide = async () => {
    if (!shell || !partner) return;
    setBusy(true);
    setError(null);
    try {
      // Each pane on something of its own device: its newest session, else a terminal of it (`side-by-side.ts`).
      await makeSideBySide(shellScreenMaker(shell), { title: `${partnerInfo?.name ?? partner} · ${added.name}`, left: partner, right: added.key });
    } catch (err) {
      const home = machines.find((m) => m.key === shell.home)?.name ?? shell.home;
      setError(
        err instanceof SideBySideError && err.kind === "unreachable"
          ? t("{{name}} keeps your screens and cannot be reached right now. Try again once it is online.", { name: home })
          : t("The screen could not be made: {{message}}", { message: errorText(err) }),
      );
      setBusy(false);
    }
  };
  return (
    <div data-testid="add-computer" data-step="ready" className="px-6 py-5 max-md:px-4">
      <Note tone="ok" className="max-w-xl">
        <span data-signal="ok" data-testid="add-ready" data-device={added.key} className="flex items-center gap-2 font-mono text-xs text-ok">
          <CheckIcon className="size-3 shrink-0" />
          {online ? t("{{name}} is online", { name: added.name }) : t("{{name}} is in your account", { name: added.name })}
        </span>
        {partner ? (
          <>
            <p data-testid="side-by-side-ready" className="text-[15px] leading-6 font-semibold text-fg">
              {t("Now you can put the two devices on one screen.")}
            </p>
            <p className="text-xs leading-5 text-muted">
              {t("{{a}} and {{b}}, side by side: each pane opens on its own device's latest session, or a terminal on it, and you can change what each one shows.", {
                a: partnerInfo?.name ?? partner,
                b: added.name,
              })}
            </p>
          </>
        ) : (
          <p className="text-xs leading-5 text-muted">{t("Open it to start a session there. Add another device the same way to see both on one screen.")}</p>
        )}
        <ErrorLine message={error} />
        <div className="flex flex-wrap gap-2">
          {partner ? (
            <button type="button" data-variant="primary" data-testid="side-by-side" className={primary} disabled={busy} onClick={() => void sideBySide()}>
              {busy ? <CircleNotchIcon className="size-3.5 animate-spin" /> : <ColumnsIcon className="size-3.5" />}
              {t("put them on one screen")}
            </button>
          ) : null}
          <button
            type="button"
            data-variant={partner ? undefined : "primary"}
            data-testid="open-new-device"
            className={partner ? quiet : primary}
            disabled={busy}
            onClick={() => shell?.select(added.key)}
          >
            {t("open {{name}}", { name: added.name })}
          </button>
          <button type="button" className={quiet} disabled={busy} onClick={onDone}>
            {t("done")}
          </button>
        </div>
      </Note>
    </div>
  );
}
