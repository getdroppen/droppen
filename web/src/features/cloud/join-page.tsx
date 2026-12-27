/*
 * `/join`: what a phone's camera opens from the QR code a device of the
 * account shows (`phone-join.tsx`). The code's secret came after the `#`, is
 * off the address already and lives in this page's memory (`join-boot.ts`);
 * `lib/hub/join-phone.ts` does the joining. Here are the words:
 *
 * - whose account it is, before anything is used, and one button;
 * - the check code, for the person to find on the other device;
 * - and then the sessions, by itself. Every other end says why, and what to
 *   do on the other device.
 *
 * Opened again (a reload, a tab brought back), or opened from another app's
 * page in the system browser, the address has no secret: the page says to
 * scan the code again, which it cannot do by itself.
 */
import { type ReactElement, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { SECURITY_EMAIL } from "@/features/landing/contacts";
import { cn } from "@/lib/cn";
import { type JoinCode, type KeyStore, parseJoinCode } from "@/lib/e2e";
import type { CloudAccount } from "@/lib/hub/account";
import { defaultLifeHints } from "@/lib/hub/account/life";
import { defaultStorage } from "@/lib/hub/account-storage";
import { clearSession, type HubApi, type HubSession, loadSession } from "@/lib/hub/api";
import { lookAtJoinCode } from "@/lib/hub/join-codes";
import { type Here, JoinPhone, type JoinPhoneState, type JoinTrouble, type OpenForJoin, whoIsHere } from "@/lib/hub/join-phone";
import { joinToken } from "@/lib/e2e";
import { forgetJoin, onJoin, pendingJoin } from "@/lib/join-boot";
import { inAppBrowser } from "./browser-support";
import { isPhone } from "./is-phone";
import { ownsKeptSession, wipeAccountHere } from "./sign-out";
import { SignOutChoice } from "./sign-out-dialog";
import { Centered, CheckCode, errorText, Panel, primary, quiet, secondary } from "./ui";

export interface JoinPageProps {
  api: HubApi;
  store: KeyStore;
  /** Opens this browser's account, as the page that hosts this does. */
  open: OpenForJoin;
  /** On into the app, signed in as `session`. */
  onApp: (session: HubSession) => void;
  /** …as the device the code has just added. */
  onJoined: (session: HubSession) => void;
  /** To the sign-in form: the way in with an 8-digit code. */
  onSignIn: () => void;
  /** This browser's User-Agent (tests). */
  userAgent?: string;
}

/** The page, for the code the address brought — and, open, for the next one it brings. */
export function JoinPage(props: JoinPageProps) {
  const [brought, setBrought] = useState(() => ({ text: pendingJoin(), n: 0 }));
  useEffect(() => onJoin(() => setBrought((b) => ({ text: pendingJoin(), n: b.n + 1 }))), []);
  const code = useMemo(() => (brought.text === null ? null : parseJoinCode(brought.text)), [brought]);
  if (!code) return <ScanAgain {...props} />;
  return <Join key={brought.n} {...props} code={code} />;
}

const big = "h-12 w-full text-sm";

/**
 * One step of the page: its heading read out and focused as it comes, then
 * what can be done about it. {@link Join} draws this one and nothing round it
 * at every step, so it stays while the steps change: the focus is moved, and
 * the two live regions are there before they have something to say.
 */
function Step({ id, title, alert = false, busy = false, children }: { id: string; title: string; alert?: boolean; busy?: boolean; children?: ReactNode }) {
  const said = useRef<HTMLDivElement>(null);
  const first = useRef(true);
  useEffect(() => {
    // The page's own first heading is read as the page is; a later one takes the focus from what went away.
    if (first.current) first.current = false;
    else said.current?.focus({ preventScroll: true });
  }, [id]);
  return (
    <Centered>
      <div ref={said} tabIndex={-1} data-testid="join-page" data-step={id} className="flex w-full justify-center outline-none">
        <Panel title={title}>
          <div role="status" className="sr-only">{alert ? "" : title}</div>
          <div role="alert" className="sr-only">{alert ? title : ""}</div>
          {busy && <CircleNotchIcon aria-hidden="true" className="size-4 animate-spin text-faint" />}
          {children}
        </Panel>
      </div>
    </Centered>
  );
}

const Text = ({ children, testId }: { children: ReactNode; testId?: string }) => (
  <p data-testid={testId} className="text-sm leading-6 [overflow-wrap:anywhere] text-muted">
    {children}
  </p>
);

function CodeInstead({ onSignIn }: { onSignIn: () => void }) {
  const { t } = useTranslation();
  return (
    <button type="button" data-testid="join-use-code" className={cn(quiet, big)} onClick={onSignIn}>
      {t("Use an 8-digit code instead")}
    </button>
  );
}

/** The page has no code: opened again, or its link cut short. */
function ScanAgain({ onApp, onSignIn }: JoinPageProps) {
  const { t } = useTranslation();
  const [kept] = useState(() => loadSession());
  return (
    <Step id="noCode" title={t("Scan the code again")}>
      <Text>{t("This page no longer has the code. Scan it again with this phone's camera. If it no longer works, show a new one on your other device.")}</Text>
      {kept ? (
        <button type="button" data-testid="join-open-app" className={cn(secondary, big)} onClick={() => onApp(kept)}>
          {t("Open Droppen")}
        </button>
      ) : (
        <CodeInstead onSignIn={onSignIn} />
      )}
    </Step>
  );
}

/** What the page knows of who is signed in here, before the code is looked at. */
type Before =
  | { kind: "asking" }
  | { kind: "stuck"; error: unknown }
  /** `spent`: the code is used up, by a join another tab's sign-in ended. */
  | { kind: "other"; account: CloudAccount; email: string | null; codeOf: string | null; spent: boolean }
  | { kind: "joining"; phone: JoinPhone };

/** One run of the page over its code. */
interface Run {
  phone: JoinPhone | null;
  account: CloudAccount | null;
  /** A phone that waits to be added already. */
  waiting: boolean;
  gone: boolean;
  /** Whose the code is, once the hub said. */
  codeOf: string | null;
  /** The join that used the code, ended by a sign-in in another tab. */
  ended: Extract<JoinPhoneState, { kind: "stopped" }> | null;
  /** The session the browser kept as {@link ended} was said. */
  kept: string | null;
}
const newRun = (): Run => ({ phone: null, account: null, waiting: false, gone: false, codeOf: null, ended: null, kept: null });
const keptToken = () => loadSession()?.token ?? null;

function Join({ api, store, open, onApp, onJoined, onSignIn, userAgent, code }: JoinPageProps & { code: JoinCode }) {
  const { t } = useTranslation();
  const [before, setBefore] = useState<Before>({ kind: "asking" });
  const [state, setState] = useState<JoinPhoneState>({ kind: "looking", trouble: null });
  // In another app's own browser, which many people never come back to: their phone's own is where to join.
  const [here, setHere] = useState(() => inAppBrowser(userAgent) === null);
  const [declined, setDeclined] = useState(false);
  const deps = useRef({ open, onApp, onJoined });
  deps.current = { open, onApp, onJoined };

  const wipe = useCallback(
    async (account: CloudAccount) => {
      account.stopSession();
      await wipeAccountHere(account, store);
      if (await ownsKeptSession(store, account.wipedIn, account.session.token)) clearSession();
    },
    [store],
  );

  const live = useRef<Run>(newRun());
  const begin = useCallback(async () => {
    const run = live.current;
    setBefore({ kind: "asking" });
    let who: Here;
    try {
      who = await whoIsHere({ api, store, code, open: (...args) => deps.current.open(...args), wipe });
    } catch (error) {
      if (!run.gone) setBefore({ kind: "stuck", error });
      return;
    }
    if (run.gone) {
      if (who.kind === "other") who.account.stopSession();
      return;
    }
    if (who.kind === "app") {
      forgetJoin();
      return deps.current.onApp(who.session);
    }
    if (who.kind === "other") {
      // Whose the code is, if it still says: looking does not use it up.
      run.codeOf ??= await joinToken(code)
        .then((token) => lookAtJoinCode(api, token))
        .then((of) => of.email, () => null);
      if (run.gone) return who.account.stopSession();
      run.account = who.account;
      return setBefore({ kind: "other", account: who.account, email: who.email, codeOf: run.codeOf, spent: run.ended !== null });
    }
    run.waiting = who.waiting !== null;
    // The other tab is in no account after all, or not yet: there is the join's own end to say.
    if (run.ended && run.phone) {
      run.kept = keptToken();
      setState(run.ended);
      return setBefore({ kind: "joining", phone: run.phone });
    }
    const phone = new JoinPhone({ api, code, store, open: (...args) => deps.current.open(...args) });
    run.phone = phone;
    phone.onState((next) => {
      if (next.kind === "ask") run.codeOf = next.email;
      // Another tab signed in, and stays: who that is. A code not used yet is still good.
      if (next.kind === "stopped" && next.why === "elsewhere") {
        if (phone.spent) {
          run.ended = next;
          forgetJoin();
        }
        return void begin();
      }
      if (next.kind === "stopped" || next.kind === "joined") forgetJoin();
      if (next.kind === "joined") return deps.current.onJoined(next.session);
      setState(next);
    });
    setBefore({ kind: "joining", phone });
    await phone.look();
  }, [api, store, code, wipe]);

  useEffect(() => {
    if (!here) return;
    const run = newRun();
    live.current = run;
    // Not in the effect itself: one undone at once (a strict render) asks nothing — and forgets nothing.
    const timer = setTimeout(() => void begin(), 0);
    return () => {
      clearTimeout(timer);
      run.gone = true;
      run.phone?.stop();
      run.account?.stopSession();
    };
  }, [here, begin]);

  // The other tab's sign-in is made before the hub gives it a session. Once it has one, this page says whose it is.
  const elsewhere = state.kind === "stopped" && state.why === "elsewhere" && before.kind === "joining";
  useEffect(() => {
    if (!elsewhere) return;
    const run = live.current;
    const look = () => {
      if (!run.gone && keptToken() !== run.kept) void begin();
    };
    look();
    return defaultLifeHints(defaultStorage())?.subscribe(look);
  }, [elsewhere, begin]);

  // Another way in than the code. A phone that waits to be added already goes back to that: the app shows its 8-digit code.
  const instead = () => {
    const kept = live.current.waiting ? loadSession() : null;
    if (kept) onApp(kept);
    else onSignIn();
  };
  const phoneHere = isPhone();
  if (!here) {
    return (
      <Step id="inApp" title={t("Open this in your browser")}>
        <Text>{t("This page opened inside another app. Scan the code again with your phone's camera app, so Droppen opens in your own browser. The code has not been used.")}</Text>
        <button type="button" data-testid="join-here-anyway" className={cn(secondary, big)} onClick={() => setHere(true)}>
          {t("Continue here")}
        </button>
      </Step>
    );
  }
  if (declined) {
    return (
      <Step id="declined" title={t("Nothing was joined.")}>
        <Text>{t("You can close this page.")}</Text>
      </Step>
    );
  }
  if (before.kind === "asking") return <Step id="checking" title={t("Checking the code…")} busy />;
  if (before.kind === "stuck") {
    return (
      <Step id="stuck" title={t("The code could not be checked yet.")} alert>
        <Text>{errorText(before.error)}</Text>
        <button type="button" data-testid="join-again" data-variant="primary" className={cn(primary, big)} onClick={() => void begin()}>
          {t("try again")}
        </button>
      </Step>
    );
  }
  if (before.kind === "other") {
    const { account, email, codeOf, spent } = before;
    return (
      <Step id="other" title={email ? t("This phone is signed in to {{email}}", { email }) : t("This phone is signed in to another account")} alert>
        <Text testId="join-other">
          {codeOf && spent
            ? t("This code was for {{email}} and is used up. To join that account here, sign out first. Then show a new code on your other device and scan it.", { email: codeOf })
            : codeOf ? t("This code is for {{email}}. To join that account here, sign out first, then scan the code again.", { email: codeOf }) : t("This code is for another account. To join that one here, sign out first, then scan the code again.")}
        </Text>
        <button type="button" data-testid="join-open-app" data-variant="primary" className={cn(primary, big)} onClick={() => (forgetJoin(), onApp({ ...account.session }))}>
          {t("Open Droppen")}
        </button>
        <SignOutChoice account={account}>
          {(ask) => (
            <button type="button" data-testid="join-sign-out" className={cn(quiet, big)} onClick={ask}>
              {t("sign out")}
            </button>
          )}
        </SignOutChoice>
      </Step>
    );
  }
  const { phone } = before;
  switch (state.kind) {
    case "looking":
      return state.trouble ? (
        <Step id="stuck" title={t("The code could not be checked yet.")} alert>
          <Trouble trouble={state.trouble} />
          <Again onAgain={() => void phone.again()} />
        </Step>
      ) : (
        <Step id="checking" title={t("Checking the code…")} busy />
      );
    case "ask":
      return (
        <Step
          id="ask"
          title={phoneHere ? t("Add this phone to {{email}}'s Droppen account?", { email: state.email }) : t("Add this device to {{email}}'s Droppen account?", { email: state.email })}
        >
          <Text>{t("Only join if you just showed this code yourself, on a device of your own.")}</Text>
          <button type="button" data-testid="join-go" data-variant="primary" className={cn(primary, big)} onClick={() => void phone.join()}>
            {t("Join")}
          </button>
          <button
            type="button"
            data-testid="join-not-now"
            className={cn(quiet, big)}
            onClick={() => {
              phone.stop();
              forgetJoin();
              setDeclined(true);
            }}
          >
            {t("Not now")}
          </button>
        </Step>
      );
    case "joining":
      return state.trouble ? (
        <Step id="joining" title={t("Not finished yet. Keep this page open.")} alert>
          <Trouble trouble={state.trouble} />
          <Again onAgain={() => void phone.again()} />
        </Step>
      ) : (
        <Step id="joining" title={t("Joining…")} busy />
      );
    case "check":
      return state.confirmed ? (
        <Step id="confirmed" title={t("Opening Droppen…")} busy>
          {state.trouble && <Away trouble={state.trouble} />}
        </Step>
      ) : (
        <Step id="check" title={t("Check your other device")}>
          <Text>{t("It should show this code:")}</Text>
          <CheckCode value={state.fingerprint} />
          <Text>{t("If it does, choose “They match: add it” there. If it shows a different code, choose “Not mine”.")}</Text>
          {state.trouble ? (
            <Away trouble={state.trouble} />
          ) : (
            <p className="flex items-center gap-2 text-xs leading-5 text-faint">
              <CircleNotchIcon aria-hidden="true" className="size-3.5 shrink-0 animate-spin" />
              {t("Keep this page open. It goes on by itself.")}
            </p>
          )}
          <p data-testid="join-nothing-there" className="text-xs leading-5 [overflow-wrap:anywhere] text-faint">
            {t("Nothing there any more? Show a new code on that device and scan it.")}
          </p>
        </Step>
      );
    case "joined":
      return <Step id="confirmed" title={t("Opening Droppen…")} busy />;
    case "stopped":
      return stopped(state, t, instead);
  }
}

/** While it waits and the hub is not reached: nothing to do but to be back. */
function Away({ trouble }: { trouble: JoinTrouble["cause"] }) {
  const { t } = useTranslation();
  return (
    <p role="status" data-testid="join-away" data-signal="warn" className="text-xs leading-5 text-warn-fg">
      {trouble === "offline"
        ? t("This phone is offline. Keep this page open: it goes on as soon as it is back.")
        : t("Droppen is not answering right now. Keep this page open: it goes on by itself.")}
    </p>
  );
}

function Trouble({ trouble }: { trouble: JoinTrouble }) {
  const { t } = useTranslation();
  switch (trouble.cause) {
    case "offline":
      return <Text>{t("This phone is offline. Check its connection, then try again.")}</Text>;
    case "unavailable":
      return <Text>{t("Droppen is not answering properly right now: try again in a moment")}</Text>;
    case "rate": {
      const s = trouble.retryAfterMs === undefined ? null : Math.max(1, Math.ceil(trouble.retryAfterMs / 1000));
      return <Text>{s === null ? t("too many attempts: try again shortly") : t("too many attempts: try again in {{n}} s", { n: s })}</Text>;
    }
  }
}

function Again({ onAgain }: { onAgain: () => void }) {
  const { t } = useTranslation();
  return (
    <button type="button" data-testid="join-again" data-variant="primary" className={cn(primary, big)} onClick={onAgain}>
      {t("try again")}
    </button>
  );
}

/** The join ended with this phone outside: why, and what to do on the other device. Not a component: {@link Step} is to be the one that was there. */
function stopped(state: Extract<JoinPhoneState, { kind: "stopped" }>, t: TFunction, onInstead: () => void): ReactElement {
  const instead = <CodeInstead onSignIn={onInstead} />;
  switch (state.why) {
    case "invalid":
      return (
        <Step id="invalid" title={t("This code does not work any more.")} alert>
          <Text>{t("It ran out, was already used, or was replaced. Show a new code on your other device and scan it.")}</Text>
          <Text>{t("If you did not use it yourself, choose “Not mine” on your other device.")}</Text>
          {instead}
        </Step>
      );
    case "cancelled":
      return (
        <Step id="cancelled" title={t("Stopped on your other device.")} alert>
          <Text>{t("This phone was not added. To try again, show a new code there and scan it.")}</Text>
          {instead}
        </Step>
      );
    case "mismatch":
      return (
        <Step id="mismatch" title={t("Do not continue.")} alert>
          <Text>{t("The code and the account Droppen's server showed do not match. Nothing was joined, and nothing on this phone was shared.")}</Text>
          <Text>
            {t("Show a new code on your other device and scan it. If this happens again, do not try further and write to us:")} <a href={`mailto:${SECURITY_EMAIL}`} data-testid="join-tell-us" className="text-fg underline underline-offset-4">{SECURITY_EMAIL}</a>
          </Text>
        </Step>
      );
    case "off":
      return (
        <Step id="off" title={t("Joining by QR code is not available right now.")} alert>
          <Text>{t("Nothing was joined. Sign in here instead: this phone then shows an 8-digit code to type on your other device.")}</Text>
          <button type="button" data-testid="join-use-code" data-variant="primary" className={cn(primary, big)} onClick={onInstead}>
            {t("sign in")}
          </button>
        </Step>
      );
    case "lapsed":
      return (
        <Step id="lapsed" title={t("Nobody confirmed this phone in time.")} alert>
          <Text>{t("This phone was not added. To try again, show a new code there and scan it.")}</Text>
          {instead}
        </Step>
      );
    case "elsewhere":
    case "unfinished":
      return (
        <Step id="unfinished" title={t("The join did not finish.")} alert>
          <Text>{t("The code works only once. Show a new code on your other device and scan it.")}</Text>
          {instead}
        </Step>
      );
    case "refused":
      return (
        <Step id="refused" title={t("This phone could not join.")} alert>
          <Text>{errorText(state.error)}</Text>
          {instead}
        </Step>
      );
  }
}
