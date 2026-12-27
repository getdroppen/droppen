import { type ReactNode, useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { PrefsControls } from "@/components/prefs-controls";
import type { CloudAccount, SignInPlace } from "@/lib/hub/account";
import { defaultLifeHints } from "@/lib/hub/account/life";
import { defaultStorage } from "@/lib/hub/account-storage";
import { type HubApi, type HubSession, loadSession, type SignedIn } from "@/lib/hub/api";
import { giveBack, type LinkTrouble, linkTrouble, lookAtLink, redeemLink, sameAddress, type SignedInHere, signedInHere } from "@/lib/hub/email-sign-in";
import { uaLabel } from "@/lib/hub/ua-label";
import { isStandalone } from "@/lib/install";
import { forgetSignInLink, markSignInLink } from "@/lib/sign-in-link-boot";
import { ClearFailures } from "./auth-screen";
import { AddressLine, mainButton, plainButton, RATE_WAIT_MS, sideButton, troubleText, useHold, useStepTitle } from "./email-sign-in-parts";
import { isPhone } from "./is-phone";
import { signOut } from "./sign-out";
import { Centered, ErrorLine, Note, Panel } from "./ui";

/*
 * `/signin#t=…`, the link in the mail a person asked for to sign in with. The
 * token is off the address before this page is drawn
 * (`lib/sign-in-link-boot.ts`), and in this page's memory alone.
 *
 * Opening the page spends nothing: it asks the hub whose account the link is
 * for, says so, and says which window signs in — mail apps open links in a
 * window of their own, which is seldom the browser the person uses. Only
 * their click uses the link, once. A mail program that fetches links, or
 * anyone sent someone else's, so signs in to nothing by opening one.
 *
 * A browser signed in already keeps what it has: in the same account the link
 * is not used, and in another's the person first says which of the two.
 *
 * After the click the browser is signed in as after a password: its keys may
 * still be here from before, or it waits to be let in (`pairing-screen.tsx`).
 */

type Step =
  | { kind: "looking" }
  /** Whose account it is; a click from here signs in. */
  | { kind: "confirm"; email: string }
  /** This browser is in that account already, or waits to be let in to it. */
  | { kind: "same"; email: string; waiting: boolean }
  /** This browser is in another account. */
  | { kind: "other"; email: string; here: string; account: CloudAccount }
  /** This browser is signed in, and to which account could not be told. */
  | { kind: "unsure" }
  /** The page was loaded again and holds the link no more. */
  | { kind: "lost" }
  | { kind: "trouble"; trouble: LinkTrouble };

/**
 * Whether the page is in an app's own window rather than a browser, as far as
 * its User-Agent says: an Android web view, an iPhone's without Safari's
 * name, or an app that names itself. One that looks like Safari is not known;
 * the page names the window to everyone for that.
 */
export function inAppWindow(ua: string, homeScreen: boolean): boolean {
  if (homeScreen) return false;
  if (/; wv\)/.test(ua)) return true;
  if (/\b(?:FBAN|FBAV|FB_IAB|Instagram|Line\/|MicroMessenger|GSA\/|LinkedInApp|Snapchat|Twitter|KAKAOTALK|QQ\/|DingTalk|Lark\/|Feishu)/.test(ua)) return true;
  return /iPhone|iPad|iPod/.test(ua) && /AppleWebKit/.test(ua) && !/Safari\//.test(ua);
}

const onSignInChange = (fn: () => void) => defaultLifeHints(defaultStorage())?.subscribe(fn) ?? (() => undefined);
const isSignedIn = () => loadSession() !== null;

export interface SignInLinkProps {
  api: HubApi;
  /** The link's token; `null`: this page held one before it was loaded again, or `trouble` is what came of it. */
  token: string | null;
  /** What became of the link after it was used: registering this browser with it did not go through. */
  trouble?: LinkTrouble;
  /** Opens the sign-in this browser kept, as the app would. */
  open: (session: HubSession) => Promise<CloudAccount>;
  /** What this browser is signed in as now, read as the person says yes and before the link is used: all its sign-in may take the place of. */
  place: () => Promise<SignInPlace>;
  onSignedIn: (session: SignedIn, place: SignInPlace) => void;
  /** On into the app, as whoever this browser is signed in as. */
  onOpenApp: () => void;
  /** Ask for another link. */
  onAsk: () => void;
  /** The sign-in page. */
  onSignIn: () => void;
  /** The hub turned links off: the sign-in page, which says so. */
  onOff: () => void;
}

export function SignInLinkScreen({ api, token, trouble, open, place, onSignedIn, onOpenApp, onAsk, onSignIn, onOff }: SignInLinkProps) {
  const { t } = useTranslation();
  const [step, setStep] = useState<Step>(() => (trouble ? { kind: "trouble", trouble } : token === null ? { kind: "lost" } : { kind: "looking" }));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** What signing out of the other account could not clear. */
  const [failures, setFailures] = useState<string[] | null>(null);
  const { left, hold } = useHold();
  const working = useRef(false);
  const run = useRef(0);
  /** The sign-in this browser kept as the page looked: another tab may make one since. */
  const seen = useRef<string | null>(null);
  const expiresAt = useRef(Number.POSITIVE_INFINITY);
  const latest = useRef({ open, onOff });
  useEffect(() => {
    latest.current = { open, onOff };
  });
  const title = useStepTitle(step.kind);
  /** Whether this browser is signed in, another tab's sign-in included as it comes. */
  const signedIn = useSyncExternalStore(onSignInChange, isSignedIn, () => false);

  /** The link is of no more use, or cannot be used here now. */
  const refused = useCallback(
    (why: LinkTrouble) => {
      // Whatever the hub found wrong with it, a token it does not take is no link.
      const trouble: LinkTrouble = why.kind === "address" ? { kind: "invalid" } : why;
      if (trouble.kind === "invalid" || trouble.kind === "used") forgetSignInLink();
      if (trouble.kind === "rate") hold(trouble.retryAfterMs ?? RATE_WAIT_MS);
      if (trouble.kind === "off" && !loadSession()) return latest.current.onOff();
      setStep({ kind: "trouble", trouble });
    },
    [hold],
  );

  const look = useCallback(async () => {
    if (token === null) return;
    const mine = ++run.current;
    const over = () => run.current !== mine;
    // Whatever a click before this was at is not this look's: its answer is dropped as it comes.
    working.current = false;
    setBusy(false);
    setStep({ kind: "looking" });
    setError(null);
    let email: string;
    try {
      const link = await lookAtLink(api, token);
      if (over()) return;
      email = link.email;
      // Answered: whatever the link before this one had to wait for is over.
      hold(0);
      expiresAt.current = Date.now() + link.expiresInMs;
    } catch (err) {
      if (!over()) refused(linkTrouble(err));
      return;
    }
    const kept = loadSession();
    let opened: CloudAccount | undefined;
    let here: SignedInHere | null = null;
    try {
      here = await signedInHere(kept, async (session) => (opened = await latest.current.open(session)));
    } catch (err) {
      console.warn("sign-in link: could not check who this browser is signed in as:", err);
    }
    if (over()) return;
    // Opening the kept sign-in may renew its session, which is then the one seen here. Any other is another tab's
    // doing meanwhile, and what was found is not of it.
    const now = loadSession()?.token ?? null;
    if (now !== (kept?.token ?? null) && now !== opened?.session.token) return void look();
    seen.current = now;
    if (!here || here.kind === "app") setStep({ kind: "unsure" });
    else if (here.kind === "nobody") setStep({ kind: "confirm", email });
    else if (sameAddress(here.email, email)) setStep({ kind: "same", email, waiting: here.waiting });
    else setStep({ kind: "other", email, here: here.email, account: here.account });
  }, [api, token, hold, refused]);

  useEffect(() => {
    if (token === null) return;
    markSignInLink(true);
    setFailures(null);
    void look();
    return () => {
      run.current++;
    };
  }, [token, look]);

  // Left open past its time: said here, rather than at a click.
  const usable = step.kind === "confirm" || step.kind === "other";
  useEffect(() => {
    if (!usable || busy) return;
    const timer = setTimeout(() => refused({ kind: "invalid" }), Math.min(Math.max(0, expiresAt.current - Date.now()), 2 ** 31 - 1));
    return () => clearTimeout(timer);
  }, [usable, busy, refused]);

  /** Whether another tab signed this browser in, or out, since the page looked. */
  const changedSince = () => (loadSession()?.token ?? null) !== seen.current;

  const signIn = async () => {
    if (working.current || token === null) return;
    // Look again before anything is used.
    if (changedSince()) return look();
    const mine = run.current;
    working.current = true;
    setBusy(true);
    setError(null);
    try {
      const here = await place();
      // Another link opened here meanwhile: the page is about that one now, and this one is not used.
      if (run.current !== mine) return;
      const session = await redeemLink(api, token);
      // Another link opened here meanwhile, which the page is about now; or another tab signed in, whose place this
      // sign-in would take unasked: it is given back.
      if (run.current !== mine || changedSince()) {
        giveBack(api, session);
        return run.current === mine ? look() : undefined;
      }
      // Used: nothing here may use it again, and the page goes on.
      return onSignedIn(session, here);
    } catch (err) {
      if (run.current !== mine) return;
      const why = linkTrouble(err);
      if (why.kind === "rate") hold(why.retryAfterMs ?? RATE_WAIT_MS);
      if (why.kind === "invalid" || why.kind === "used" || why.kind === "off" || why.kind === "address" || why.kind === "human") refused(why);
      else setError(troubleText(why));
    }
    working.current = false;
    setBusy(false);
  };

  /** Out of the account this browser is in, its keys kept as any sign-out keeps them; then the link's own question. */
  const leave = async (account: CloudAccount, email: string) => {
    if (working.current) return;
    const mine = run.current;
    working.current = true;
    setBusy(true);
    await signOut(account, undefined, {
      finish: (result) => {
        // Another link opened here meanwhile: the page is about that one now.
        if (run.current !== mine) return;
        setFailures(result.failures.length ? result.failures : null);
        // Another tab signed in meanwhile, which this sign-out leaves alone: who that is comes first.
        if (loadSession()) return void look();
        seen.current = null;
        setStep({ kind: "confirm", email });
      },
    });
    if (run.current !== mine) return;
    working.current = false;
    setBusy(false);
  };

  const page = (heading: string, children: ReactNode, actions?: ReactNode) => (
    <Centered aside={<PrefsControls />}>
      <Panel title={heading} titleRef={title}>
        {children}
        {actions && <div className="flex flex-wrap gap-2">{actions}</div>}
      </Panel>
    </Centered>
  );
  const button = (kind: "main" | "side" | "plain", id: string, label: string, onClick: () => void, disabled = false) => (
    <button
      type="button"
      data-testid={id}
      data-variant={kind === "main" ? "primary" : undefined}
      disabled={disabled}
      className={kind === "main" ? mainButton : kind === "side" ? sideButton : plainButton}
      onClick={onClick}
    >
      {label}
    </button>
  );
  const text = "text-xs leading-5 text-muted";
  const openApp = (kind: "main" | "side") => button(kind, "link-open-app", t("open Droppen"), onOpenApp);

  switch (step.kind) {
    case "looking":
      return (
        <Centered aside={<PrefsControls />}>
          <Panel title={t("your sign-in link")}>
            <p role="status" className="flex items-center gap-2 text-xs text-faint">
              <CircleNotchIcon className="size-3 shrink-0 animate-spin" />
              {t("checking the link…")}
            </p>
          </Panel>
        </Centered>
      );

    case "confirm": {
      const ua = typeof navigator === "undefined" ? "" : (navigator.userAgent ?? "");
      const label = uaLabel(ua, typeof navigator !== "undefined" && (navigator.maxTouchPoints ?? 0) > 1);
      const inApp = inAppWindow(ua, isStandalone());
      const elsewhere = t("Want another browser? Do not sign in here. Go back to the e-mail, press and hold the link, and open it in the browser you use: it works until it is used.");
      return page(
        t("sign in to this account?"),
        <>
          <AddressLine address={step.email} testId="link-address" />
          <ClearFailures failures={failures} />
          {inApp && (
            <Note tone="warn">
              <p data-testid="link-in-app" className="text-xs leading-5 font-medium text-fg">
                {t("You are in an app's own window, not in your browser.")}
              </p>
              <p className={text}>{elsewhere}</p>
            </Note>
          )}
          <p data-testid="link-window" className={text}>
            {label ? t("This signs in the browser you are looking at: {{browser}}.", { browser: label }) : t("This signs in the browser you are looking at.")}{" "}
            {t(
              "Unless it was in your account before, it cannot show your sessions yet: next, a browser or phone already in your account lets it in, or you enter your recovery words and wait 24 hours.",
            )}
          </p>
          {!inApp && isPhone() && <p className={text}>{elsewhere}</p>}
          <ErrorLine message={error} />
          <button type="button" data-testid="link-sign-in" data-variant="primary" disabled={busy || left > 0} className={mainButton} onClick={() => void signIn()}>
            {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
            {inApp ? t("sign in here anyway") : t("sign in")}
          </button>
          <div className="flex flex-col gap-1 border-t border-border pt-3">
            <p className={text}>{t("Not your request? Close this page. Nothing has happened, and the link may be someone else's.")}</p>
            <button type="button" data-testid="link-other-way" className={`${plainButton} -ml-3 self-start`} disabled={busy} onClick={onSignIn}>
              {t("sign in another way")}
            </button>
          </div>
        </>,
      );
    }

    case "same":
      return page(
        step.waiting ? t("this browser already waits to be let in") : t("you are already signed in"),
        <>
          <AddressLine address={step.email} testId="link-address" />
          <p data-testid="link-unused" className={text}>
            {t("The link was not used.")}
          </p>
        </>,
        button("main", "link-open-app", step.waiting ? t("go on") : t("open Droppen"), onOpenApp),
      );

    case "other": {
      const { account, email } = step;
      return page(
        t("this browser is signed in to another account"),
        <>
          <dl className="flex flex-col gap-3">
            <div className="flex flex-col gap-1.5">
              <dt className={text}>{t("Signed in as")}</dt>
              <dd>
                <AddressLine address={step.here} testId="link-here" />
              </dd>
            </div>
            <div className="flex flex-col gap-1.5">
              <dt className={text}>{t("The link is for")}</dt>
              <dd>
                <AddressLine address={email} testId="link-address" />
              </dd>
            </div>
          </dl>
          <p className={text}>{t("A browser is in one account at a time. Signing out clears its offline copies and stops its notifications; signing in to that account again later opens it as before.")}</p>
        </>,
        <>
          <button type="button" data-testid="link-leave" data-variant="primary" disabled={busy} className={mainButton} onClick={() => void leave(account, email)}>
            {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
            {t("sign out, then continue")}
          </button>
          {button("side", "link-open-app", t("open Droppen"), onOpenApp, busy)}
        </>,
      );
    }

    case "unsure":
      return page(
        t("this browser is signed in already"),
        <p data-testid="link-unsure" className={text}>
          {t("Droppen could not check to which account, so the link was not used.")}
        </p>,
        <>
          {button("main", "link-retry", t("try again"), () => void look())}
          {openApp("side")}
        </>,
      );

    case "lost":
      return page(
        t("open the link in the e-mail again"),
        <p data-testid="link-lost" className={text}>
          {t("This page no longer has it. If you had not signed in with it yet, it still works.")}
        </p>,
        <>
          {button("side", "link-ask-again", t("send a new link"), onAsk)}
          {button("plain", "link-back", t("back to sign in"), onSignIn)}
        </>,
      );

    case "trouble": {
      const { trouble } = step;
      const wayOut = signedIn ? openApp("main") : null;
      const back = button("plain", "link-back", t("back to sign in"), onSignIn);
      if (trouble.kind === "invalid" || trouble.kind === "used") {
        return page(
          troubleText(trouble),
          <>
            <p data-testid={`link-${trouble.kind}`} className={text}>
              {trouble.kind === "invalid"
                ? t("It ran out, was used, or ended when the way you sign in changed.")
                : t("If that was just now, the connection dropped before it finished.")}
            </p>
            {signedIn && <p className={text}>{t("This browser is signed in already.")}</p>}
          </>,
          wayOut ?? (
            <>
              {button("main", "link-ask-again", t("send a new link"), onAsk)}
              {back}
            </>
          ),
        );
      }
      if (trouble.kind === "human" || trouble.kind === "off") {
        return page(
          t("this link cannot be used now"),
          <p data-testid={`link-${trouble.kind}`} className={text}>
            {troubleText(trouble)}
          </p>,
          wayOut ?? button("main", "link-back", t("back to sign in"), onSignIn),
        );
      }
      return page(
        t("the link could not be checked"),
        <ErrorLine message={troubleText(trouble)} />,
        <>
          {button("main", "link-retry", t("try again"), () => void look(), left > 0)}
          {signedIn ? openApp("side") : back}
        </>,
      );
    }
  }
}
