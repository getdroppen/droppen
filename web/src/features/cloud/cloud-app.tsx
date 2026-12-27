import { type ReactNode, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { lazyView, ScreenErrorBoundary } from "@/components/lazy-boundary";
import { checkE2eSupport, compatCovers, E2eUnsupportedError, type E2eSupport, indexedDbKeyStore, keepStorage, type KeyStore, type UnreadableReason } from "@/lib/e2e";
import { compatAgreedFor, compatModeActive, consentToCompat, e2eReadiness } from "@/lib/e2e/compat";
import { AccountError, CloudAccount, KeysUnreadableError, SignInPlace } from "@/lib/hub/account";
import { gatedStore } from "@/lib/hub/account/gate";
import { tellOtherPages } from "@/lib/hub/account/life";
import { clearSession, HubApi, HubApiError, type HubSession, hubErrorKind, loadSession, saveSession } from "@/lib/hub/api";
import { giveBack, type LinkTrouble } from "@/lib/hub/email-sign-in";
import { isClockSkewError } from "@/lib/hub/clock-skew";
import { hubOrigin } from "@/lib/hub/config";
import { HubLink } from "@/lib/hub/link";
import { startConnectionLog } from "@/lib/connection-log";
import { cacheUnseal } from "@/lib/local-cache";
import { isJoinPath } from "@/lib/join-boot";
import { forgetSignInLink, lostSignInLink, onSignInLink, pendingSignInLink } from "@/lib/sign-in-link-boot";
import { ChainFollower } from "@/lib/hub/follow";
import { RelayPool } from "@/lib/hub/relays";
import { meStore } from "@/lib/hub/me";
import { accountTransact } from "@/lib/hub/mirror";
import { RenewalRunner, setRenewalRunner } from "@/lib/hub/renewal";
import { followPushRenewals } from "@/lib/push";
import { useStore } from "@/lib/machines/store";
import { endHubShell, HubShell, shellCourier } from "./hub-shell";
import { setHubShell } from "@/features/machines/shells";
import { AuthScreen, ClearFailures } from "./auth-screen";
import { AccountDeletedScreen, RefusedScreen, RemovedScreen, StatusScreen } from "./ended-screens";
import { isAccountPath } from "./devices-route";
import { deletingAccount, type HeldSession, ownsKeptSession, signInAgainToPair, wipeAccountHere } from "./sign-out";
import { SignOutChoice, SignOutDialog } from "./sign-out-dialog";
import { Centered, ConfirmAlert, ErrorLine, errorText, Note, OfflineCopyNote, Panel, primary, quiet } from "./ui";
import { APP_PATH, bootRoute, frontPage, goPublic, isAuthPath, isFrontPath, publicPage, SIGN_IN_PATH, usePathname } from "@/features/landing/route";
import { isLinkPath, LinkFlow, NoOpenerScreen, startHandshake, useNoOpener } from "@/features/link/link-popup";
import { provideCloudParts } from "@/app/cloud-parts";
import { prefetchViews } from "@/app/view-prefetch";
import { CloudBar } from "./cloud-bar";
import { ClockSkewScreen } from "./clock-skew-screen";
import { AddDeviceHint, SideBySideTip } from "./onboarding-hints";
import { CopyWindowNotice } from "./plan";

const LAZY_FALLBACK = (
  <Centered>
    <CircleNotchIcon className="size-4 animate-spin text-faint" />
  </Centered>
);

// Phase- and route-gated screens loaded on demand so the initial `hub-pages`
// chunk stays lean for the common signed-in boot path. URL-addressable screens
// allow clean auto-navigation when stale; phase-only screens hold in-memory
// setup/pairing state so they always show the update card instead.
const AccountScreen = lazyView(() => import("./account-settings"), "AccountScreen", { fallback: LAZY_FALLBACK });
const MyDevicesScreen = lazyView(() => import("./my-devices"), "MyDevicesScreen", { fallback: LAZY_FALLBACK });
const NoKeysScreen = lazyView(() => import("./pairing-screen"), "NoKeysScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const PairingScreen = lazyView(() => import("./pairing-screen"), "PairingScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const PasskeyPendingScreen = lazyView(() => import("./pairing-screen"), "PasskeyPendingScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const PendingScreen = lazyView(() => import("./recovery"), "PendingScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const RecoveryWords = lazyView(() => import("./recovery"), "RecoveryWords", { fallback: LAZY_FALLBACK, autoReload: false });
const VerifyEmailPage = lazyView(() => import("./email-verify"), "VerifyEmailPage", { fallback: LAZY_FALLBACK, autoReload: false });
const JoinPage = lazyView(() => import("./join-page"), "JoinPage", { fallback: LAZY_FALLBACK, autoReload: false });
const SignInLinkScreen = lazyView(() => import("./sign-in-link"), "SignInLinkScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const UnsupportedBrowserScreen = lazyView(() => import("./browser-support"), "UnsupportedBrowserScreen", { fallback: LAZY_FALLBACK, autoReload: false });
const FrontPageView = lazyView(() => import("@/features/landing/front-pages"), "FrontPageView", { fallback: LAZY_FALLBACK });
const ConnectionLogHost = lazyView(() => import("./connection-log"), "ConnectionLogHost", { autoReload: false });

// The sign-in screen and how it asks, for the tests that preview it.
export { AuthScreen, authMethod } from "./auth-screen";
export { ClockSkewScreen };
export { ClearFailures };
export { AccountDeletedScreen, RefusedScreen, RemovedScreen };
export type { AuthMethod } from "./auth-screen";

// What of cloud mode the app's own views draw (`app/cloud-parts.ts`): there
// before this module's app renders the router.
provideCloudParts({ CloudBar, SideBySideTip, AddDeviceHint, CopyWindowNotice });

/*
 * The page in cloud mode, before (and around) the app: sign in or sign up at
 * the hub, set this browser up as a device of the account (its keys, and on a
 * new account the genesis with optional recovery words; on an existing one,
 * pairing from another device or coming back with the words), pick a machine
 * or add one — and once one is picked, the ordinary app, every request of
 * which goes to that machine over an end-to-end channel through the hub.
 * Every machine of the account is on the page at once (`hub-shell.ts`), so
 * moving between them — the machine list, the bar's switch — reloads nothing.
 * Throughout, the account's chain is followed live (`lib/hub/follow.ts`): a
 * device that finds itself removed wipes its keys and copies and says so. A
 * device the hub refuses without the chain showing it removed stops, but
 * keeps its keys, and asks to sign in again (which reads the chain).
 *
 * Only the device session is kept in this browser (renewed with the device
 * key's signature, never the password); a password sign-in is used once, to
 * register this browser and get it a device session.
 */

type Phase =
  | { kind: "boot" }
  /** Signed out. `link`: straight to asking for a sign-in link, or back from one the hub takes no more. */
  | { kind: "auth"; error?: string; link?: "ask" | "off" }
  /**
   * Opened from the link in a sign-in mail (`sign-in-link.tsx`), signed in or not: `token` is what it signs in with,
   * once the person says so. Without one, the page held it before a reload; `trouble`, what came of one that was used.
   */
  | { kind: "signInLink"; token: string | null; trouble?: LinkTrouble }
  /** Signed in, on the landing page at `/` or the download page: nothing started until "Open app" leaves it. */
  | { kind: "front"; session: HubSession }
  /** At `/join`, a join code's link: the page of its own that joins this device, signed in or not. */
  | { kind: "join" }
  /** Signed in, at `/verify` (the link in the verification mail): nothing started until "open the app". */
  | { kind: "verify"; session: HubSession }
  | { kind: "genesis"; account: CloudAccount }
  | { kind: "recovery"; account: CloudAccount; words: string[] }
  | { kind: "pairing"; account: CloudAccount }
  | { kind: "pending"; account: CloudAccount }
  | { kind: "noKeys"; account: CloudAccount }
  | { kind: "removed"; failures?: string[] }
  /** The hub says the account itself was deleted (from another device, or by its operator): keys and copies wiped. */
  | { kind: "deleted"; failures?: string[] }
  /** The hub refuses this device, but the chain this browser can check does not show it removed: keys kept. `account`: whose sign-in the screen's sign-out ends. */
  | { kind: "refused"; reason: "removed" | "denied"; account: CloudAccount }
  /** Past sign-in and setup: the account's machines (`hub-shell.ts`), the list or the app on one of them. */
  | { kind: "shell"; account: CloudAccount; link: HubLink; shell: HubShell }
  /** The account's chain as served conflicts with what this browser verified (`CloudAccount.forked`): everything stopped. */
  | { kind: "fork"; message: string; held?: HeldSession }
  /**
   * This browser cannot run the end-to-end encryption (`missing`): nothing read
   * or made. `compat`: compatibility mode could stand in, once the person
   * agrees; `session` goes on then.
   */
  | { kind: "unsupported"; missing: string[]; compat: boolean; session: HubSession; held: HeldSession }
  /** This browser's device keys did not come (`reason`): nothing replaced; try again, or (chosen) a new device. */
  | { kind: "keysUnreadable"; session: HubSession; reason: UnreadableReason; message: string }
  /** The hub refused the device-session sign-in for `clock_skew`: keys and kept session stay intact. */
  | { kind: "clockSkew"; session: HubSession; serverTimeMs: number | null; detectedAtMs: number; held: HeldSession }
  /**
   * `held`: the hub session the page was using, ended by this screen's sign-out (no account is open to end it).
   * `again`: a sign-in to go on with on this page, which a reload would lose (a link's: the link is spent).
   */
  | { kind: "error"; message: string; held?: HeldSession; again?: HubSession };

function startLink(account: CloudAccount, origin: string): HubLink {
  // The connection log (`lib/connection-log.ts`) from the first connection on: the page before's read back, the network and the page's state followed.
  startConnectionLog();
  const link = new HubLink({
    url: `${origin}/v1/client`,
    origin,
    account: account.account,
    deviceId: account.deviceId,
    // The device session as it stands at each sign-in (it is renewed as it goes).
    token: () => account.session.token,
    signKey: account.keys.sign.privateKey,
    renew: () => account.renewSession(),
    signal: account.life.signal,
  });
  link.start();
  return link;
}

/**
 * `store` and `keyReadRetryMs` stand in for this browser's IndexedDB and the
 * waits between reads of it (tests); the page uses its own.
 */
export function CloudApp({ children, store: givenStore, keyReadRetryMs }: { children: ReactNode; store?: KeyStore; keyReadRetryMs?: readonly number[] }) {
  const origin = hubOrigin()!;
  const api = useMemo(() => new HubApi(), []);
  const store = useMemo<KeyStore>(() => givenStore ?? indexedDbKeyStore(), [givenStore]);
  const [phase, setPhase] = useState<Phase>({ kind: "boot" });
  // The sign-out question a screen before the shell asked (pairing, waiting, no keys): for its account.
  const [askSignOut, setAskSignOut] = useState<CloudAccount | null>(null);
  const withSignOut = (screen: ReactNode) => (
    <>
      {screen}
      {askSignOut && <SignOutDialog account={askSignOut} onOpenChange={(open) => void (open || setAskSignOut(null))} />}
    </>
  );
  // Whether this browser can run the end-to-end encryption: checked once, as
  // the page starts, before any key is read or made (`lib/e2e/support.ts`).
  const supportCheck = useRef<Promise<E2eSupport> | null>(null);
  const checkSupport = useCallback(() => (supportCheck.current ??= checkE2eSupport()), []);
  const [support, setSupport] = useState<E2eSupport | null>(null);
  // Bumped when the person agrees to compatibility mode (`lib/e2e/compat.ts`), which is read from storage.
  const [, setConsents] = useState(0);
  useEffect(() => {
    let live = true;
    void checkSupport().then((s) => live && setSupport(s));
    return () => {
      live = false;
    };
  }, [checkSupport]);
  const booted = useRef(false);
  const mounted = useRef(true);
  const proceedRun = useRef(0);
  const opened = useRef<CloudAccount | null>(null);
  const activeCleanups = useRef<(() => void)[]>([]);
  const teardownActive = useCallback(() => {
    for (const off of activeCleanups.current.splice(0)) off();
  }, []);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      proceedRun.current += 1;
      teardownActive();
      opened.current?.stopSession();
      endHubShell();
      delete (globalThis as { __rhCloud?: unknown }).__rhCloud;
    };
  }, [teardownActive]);
  const queryClient = useQueryClient();
  const pathname = usePathname();
  // droppen.app/link, opened by a computer's local settings: the handshake
  // with that page starts at once, whatever the sign-in still has to do.
  const onLink = isLinkPath(pathname);
  useEffect(() => {
    if (onLink) startHandshake();
  }, [onLink]);
  const noOpener = useNoOpener();

  /**
   * The hub will not have this device: wipe it only if the chain this
   * browser verified shows the removal, or the hub says the account itself
   * was deleted (nothing is left for the keys to open); else stop and keep
   * the keys — a suspended account's included.
   */
  const refused = useCallback(
    async (account: CloudAccount, link: HubLink | null) => {
      // This page is deleting the account: the hub ending its sessions is that, and the page leaves on its own.
      if (deletingAccount()) return;
      teardownActive();
      account.stopSession();
      link?.stop();
      const refusal = account.refusal;
      if (refusal === "deleted") {
        const failures = await wipeRemoved(account, link, store);
        return setPhase({ kind: "deleted", failures });
      }
      if (account.standing === "removed") {
        const failures = await wipeRemoved(account, link, store);
        return setPhase({ kind: "removed", failures });
      }
      // Its sign-in ends with its session, the keys kept: the browser's other pages in it stop too (`life/v1`). A
      // sign-in made in this browser since keeps the session it saved (`ownsKeptSession`).
      const ended = await account.life.end().catch(() => null);
      if (await ownsKeptSession(store, ended, account.session.token)) clearSession();
      endHubShell();
      setPhase({ kind: "refused", reason: refusal ?? "denied", account });
    },
    [store, teardownActive],
  );

  /** The chain as served conflicts with what this browser verified: stop everything (the keys stay) and say so. */
  const forked = useCallback((account: CloudAccount, link: HubLink | null, message: string) => {
    teardownActive();
    account.stopSession();
    link?.stop();
    endHubShell();
    setPhase({ kind: "fork", message, held: { api: account.api, token: account.session.token, account: account.account, store } });
  }, [store, teardownActive]);

  /** The sign-in `session` keeps, opened as {@link proceed} opens it, to look at: it registers nothing, and whoever asked stops it. */
  const openKept = useCallback(
    (session: HubSession) => CloudAccount.open(new HubApi(), session, store, { origin, onSession: saveSession, keyReadRetryMs }),
    [store, origin, keyReadRetryMs],
  );

  /**
   * The sign-in a link in a mail gave this page ({@link proceed} has a word of its own for what the hub refuses it), and
   * what the person saw this browser in as they used it: all it may take the place of, however long the way there.
   */
  const linkSignIn = useRef<{ session: HubSession; place: SignInPlace } | null>(null);

  /** Where a signed-in session (a kept device session, a password's or a sign-in link's) goes next. */
  const proceed = useCallback(
    async (session: HubSession, { replaceUnreadableKeys = false, joined = false }: { replaceUnreadableKeys?: boolean; joined?: boolean } = {}) => {
      const run = ++proceedRun.current;
      const stale = () => !mounted.current || proceedRun.current !== run;
      const byLink = linkSignIn.current?.session === session ? linkSignIn.current : null;
      try {
        teardownActive();
        // Before any key is read or made: a browser that cannot run the
        // encryption says so (or, agreed to before, goes on in compatibility
        // mode), instead of failing at its keys as if its storage had.
        const ready = await e2eReadiness(await checkSupport());
        if (stale()) return;
        if (ready.kind === "unsupported") {
          return setPhase({ kind: "unsupported", missing: ready.missing, compat: ready.compat, session, held: { api, token: session.token, account: session.account, store } });
        }
        const account = await CloudAccount.open(api, session, store, { origin, onSession: saveSession, replaceUnreadableKeys, keyReadRetryMs, place: byLink?.place });
        if (stale()) {
          account.stopSession();
          return;
        }
        // The page's account from before (a screen moving on) renews nothing any more: this one does.
        if (opened.current && opened.current !== account) opened.current.stopSession();
        opened.current = account;
        // Another page ended its sign-in (signed out, wiped, signed in again): this one stops and goes to the sign-in
        // page, clearing nothing the browser shares — a sign-in there since takes this page on as it loads.
        activeCleanups.current.push(account.life.onLeft(() => void (stale() || (teardownActive(), endHubShell(), location.replace(SIGN_IN_PATH)))));
        if (account.refusal) return await refused(account, null);
        let link: HubLink | null = null;
        let stopped = false;
        const offAccount = account.onChange(() => {
          if (stopped || stale()) return;
          if (account.forked !== null) {
            stopped = true;
            return forked(account, link, account.forked);
          }
          if (!account.refusal) return;
          stopped = true;
          void refused(account, link);
        });
        activeCleanups.current.push(offAccount);
        // Listened for first: a fork the seen record's watch finds as it starts (in here) is heard.
        account.keepSessionFresh();
        if (stopped || stale()) return;
        if (account.forked !== null) {
          stopped = true;
          return forked(account, null, account.forked);
        }
        if (!account.chain) return setPhase({ kind: "genesis", account });
        if (account.standing === "removed") {
          const failures = await wipeRemoved(account, null, store);
          if (stale()) return;
          return setPhase({ kind: "removed", failures });
        }
        if (account.standing === "pending") return setPhase({ kind: "pending", account });
        if (account.standing !== "active") return setPhase({ kind: "pairing", account });
        // A device of the account: ask the browser to keep its keys out of storage eviction.
        keepDeviceStorage();
        // In the account, but nothing here can be read: its keys never
        // arrived, or this browser never confirmed the account. It pairs again.
        if (await account.lacksKeys()) {
          if (stale()) return;
          return setPhase({ kind: "noKeys", account });
        }
        // A fork latched while that was read stops here, before any link or shell starts.
        if (stopped || stale()) return;
        if (account.forked !== null) {
          stopped = true;
          return forked(account, null, account.forked);
        }
        link = startLink(account, origin);
        const live = link;
        activeCleanups.current.push(() => live.stop());
        // Follow the chain (attesting each new head), take keys mailed to
        // this device, and notice it being removed (or refused).
        const follower = new ChainFollower({
          link,
          account,
          onRemoved: () => {
            if (stale()) return;
            stopped = true;
            teardownActive();
            void wipeRemoved(account, live, store).then((failures) => {
              if (!stale()) setPhase({ kind: "removed", failures });
            });
          },
          onRefused: () => {
            if (stopped || stale()) return;
            stopped = true;
            void refused(account, live);
          },
          onAlarm: (message) => {
            console.error(`ALARM: ${message}`);
            if (stopped || stale()) return;
            stopped = true;
            forked(account, live, message);
          },
        });
        follower.start();
        activeCleanups.current.push(() => follower.stop());
        // The relays channels go through (relay-and-plans §2.6); the hub carries one only when none can.
        const relays = new RelayPool({ api: account.api, account, signal: account.life.signal });
        relays.start();
        activeCleanups.current.push(() => relays.stop());
        // Every machine of the account, each on its copy until it is wanted
        // live, and the one this browser last had in view brought back.
        endHubShell();
        const shell = new HubShell({ api: account.api, account, link, relays, store: gatedStore(store, account.life), transact: accountTransact(account), queryClient });
        setHubShell(shell);
        // Every admin page renews the identity keys of the devices that run AI a removed device could control
        // (docs/host-identity-rotation.md §4.2); every page shows where they stand.
        const renewals = new RenewalRunner({ account, link: live, courier: () => shellCourier(live, account), me: meStore(account, live) });
        setRenewalRunner(renewals);
        renewals.start();
        // This browser's push subscription follows its device's renewed key (§2.2 推送).
        activeCleanups.current.push(followPushRenewals(account));
        // The sign-in popup (`/link`) opens no machine: it adds one.
        if (!isLinkPath(location.pathname)) shell.start({ joined });
        // For diagnostics (and the acceptance harness's latency probe): the
        // page's own way to the machine in view. Exposes nothing a script in
        // this page could not already reach.
        Object.defineProperty(globalThis, "__rhCloud", { configurable: true, get: () => shell.diagnostics() });
        setPhase({ kind: "shell", account, link, shell });
      } catch (error) {
        // Whatever stopped a link's sign-in: with another tab signed in meanwhile there is nothing to go on with here.
        const elsewhere = byLink !== null && (await byLink.place.taken(store).catch(() => false));
        if (stale()) return;
        if (elsewhere) {
          // (Not by this page's own `api`, which may renew for an account half open.)
          giveBack(new HubApi(), session);
          linkSignIn.current = null;
          return setPhase({ kind: "signInLink", token: null, trouble: { kind: "invalid" } });
        }
        const held: HeldSession = { api, token: (opened.current?.account === session.account && opened.current.session.token) || session.token, account: session.account, store };
        if (isClockSkewError(error)) {
          return setPhase({ kind: "clockSkew", session, serverTimeMs: error.serverTimeMs ?? null, detectedAtMs: Date.now(), held });
        }
        if ((error instanceof HubApiError && error.status === 401) || (error instanceof AccountError && error.kind === "refused")) {
          // The sign-in this page opened (if it is still the browser's) ends with the session it clears; one made in
          // this browser since keeps its own (`ownsKeptSession`).
          const ended = await opened.current?.life.end().catch(() => null);
          if (await ownsKeptSession(store, ended, held.token)) clearSession();
          // Someone who was signed in here: the sign-in form, not the landing page.
          if (publicPage(location.pathname) === "landing") goPublic(SIGN_IN_PATH, { replace: true });
          // What a link signed in with is over (how the account signs in changed meanwhile): said, with a way to a new one.
          if (byLink) return setPhase({ kind: "signInLink", token: null, trouble: { kind: "invalid" } });
          return setPhase({ kind: "auth", error: undefined });
        }
        if (byLink) {
          const kind = hubErrorKind(error);
          if (kind === "emailSignInOff") return setPhase({ kind: "auth", link: "off" });
          if (kind === "signInLinkUsed") return setPhase({ kind: "signInLink", token: null, trouble: { kind: "used" } });
        }
        if (error instanceof AccountError && error.kind === "fork") return setPhase({ kind: "fork", message: error.message, held });
        // An algorithm the browser turned out not to know, past the check: the same screen, never "storage did not answer".
        if (error instanceof E2eUnsupportedError) {
          const compat = !compatModeActive() && compatCovers({ ok: false, missing: error.missing });
          return setPhase({ kind: "unsupported", missing: error.missing, compat, session, held });
        }
        if (error instanceof KeysUnreadableError) return setPhase({ kind: "keysUnreadable", session, reason: error.reason, message: error.message });
        setPhase({ kind: "error", message: errorText(error), held, again: byLink ? session : undefined });
      }
    },
    [api, store, origin, queryClient, refused, forked, checkSupport, keyReadRetryMs, teardownActive],
  );

  // Another sign-in link opened in this very tab: only what follows the `#` changed, so nothing loads.
  useEffect(
    () =>
      onSignInLink(() => {
        proceedRun.current += 1;
        setPhase({ kind: "signInLink", token: pendingSignInLink() });
      }),
    [],
  );

  /** From the sign-in pages on into the app with `session`. */
  const goOnAs = (session: HubSession) => {
    // What it reads may be kept here again, if this page signed out of another account first (a sign-in link's does).
    cacheUnseal();
    // The app's router knows no `/signin`: it starts at its start (a deep link keeps its path).
    if (isAuthPath(location.pathname)) goPublic(APP_PATH, { replace: true });
    setPhase({ kind: "boot" });
    void proceed(session);
  };
  /** On as whoever this browser is signed in as now: the sign-in it kept, or the sign-in page when it kept none. */
  const goOnAsKept = () => {
    forgetSignInLink();
    const session = loadSession();
    if (session) goOnAs(session);
    else setPhase({ kind: "auth" });
  };
  useEffect(() => {
    if (booted.current) return;
    booted.current = true;
    const session = loadSession();
    // A sign-in link is asked about first, whoever is signed in. One this page lost to a reload is only worth a word to someone who is not.
    if (pendingSignInLink() !== null || (lostSignInLink() && !session)) return setPhase({ kind: "signInLink", token: pendingSignInLink() });
    forgetSignInLink();
    const route = bootRoute(location.pathname, session !== null);
    // `/`, `/download`, `/pricing`, `/privacy`, `/security` and `/terms` are pages of their own, signed in or not; signed in, they start nothing until "Open app".
    if (route.show === "landing" || route.show === "download" || route.show === "pricing" || route.show === "privacy" || route.show === "security" || route.show === "terms") setPhase(session ? { kind: "front", session } : { kind: "auth" });
    // A join code's link: whoever is signed in here, its page sees to it first.
    else if (route.show === "join") setPhase({ kind: "join" });
    // The verification link: the same page signed in or not (signed out, it is one of the public pages).
    else if (route.show === "verify") setPhase(session ? { kind: "verify", session } : { kind: "auth" });
    else if (route.show === "auth" || !session) setPhase({ kind: "auth" });
    else {
      // Signed in already: no sign-in page, straight on to the app's start (or a deep link's page).
      if (route.replace) goPublic(route.replace, { replace: true });
      void proceed(session);
    }
  }, [proceed]);

  // "Open app" on the landing page (or the download page): on into the app.
  useEffect(() => {
    if (phase.kind !== "front" || isFrontPath(pathname)) return;
    if (isAuthPath(location.pathname)) goPublic(APP_PATH, { replace: true });
    setPhase({ kind: "boot" });
    void proceed(phase.session);
  }, [phase, pathname, proceed]);

  // Back (or forward) to `/` once signed in: the landing page, from a clean
  // load. The app's router would send `/` on to the sessions (and back would
  // never get past it); a navigation started here outlives that redirect.
  // The download, pricing, privacy, security and terms pages likewise.
  // A join page this tab left for another code (a second scan) has none any
  // more, and the app has no such page: its start, in that one's place.
  const signedIn = phase.kind !== "auth" && phase.kind !== "front";
  const joining = phase.kind === "join";
  useEffect(() => {
    if (!signedIn) return;
    const back = () => {
      if (isFrontPath(location.pathname)) location.replace(location.pathname);
      else if (isJoinPath(location.pathname) && !joining) goPublic(APP_PATH, { replace: true });
    };
    addEventListener("popstate", back);
    return () => removeEventListener("popstate", back);
  }, [signedIn, joining]);

  const wrapScreen = (node: ReactNode) => (
    <ScreenErrorBoundary resetKey={`${phase.kind}:${pathname}`}>{node}</ScreenErrorBoundary>
  );

  /** This browser is in the account now: on into it, and its tabs that wait for that follow (`sign-in-elsewhere.ts`). */
  const letIn = (account: CloudAccount) => {
    tellOtherPages();
    void proceed(account.session);
  };
  // A browser that cannot run the encryption is told so first, before an
  // account is signed in to (or made, or joined) that it could not open here.
  const runs = (screen: () => ReactNode): ReactNode => {
    if (!support) return LAZY_FALLBACK;
    if (support.ok || (compatCovers(support) && compatAgreedFor(support.missing))) return screen();
    const trust = () => {
      consentToCompat(support.missing);
      setConsents((n) => n + 1);
    };
    const compat = compatCovers(support);
    return wrapScreen(<UnsupportedBrowserScreen missing={support.missing} compat={compat} onTrust={compat ? trust : undefined} />);
  };

  /** From a page of its own on to the app, in its place: Back does not come to it again. */
  const toApp = (session: HubSession, opts?: { joined: boolean }) => {
    goPublic(APP_PATH, { replace: true });
    setPhase({ kind: "boot" });
    void proceed(session, opts);
  };

  if (onLink && noOpener) return <NoOpenerScreen />;
  switch (phase.kind) {
    case "boot":
      return LAZY_FALLBACK;
    case "front":
      return wrapScreen(<FrontPageView page={frontPage(pathname) ?? "landing"} signedIn api={api} />);
    case "verify":
      return wrapScreen(
        <VerifyEmailPage
          api={api}
          onContinue={() => toApp(phase.session)}
        />,
      );
    case "auth": {
      // Signed out: the landing, download, pricing, privacy, security and terms pages at their
      // paths, sign-in and sign-up at their own, the verification link's page
      // at `/verify`, and any other path (a deep link into the app) the
      // sign-in form in place, so the link still opens once the visitor is in.
      const page = publicPage(pathname);
      const front = frontPage(pathname);
      if (front) return wrapScreen(<FrontPageView page={front} signedIn={false} api={api} />);
      if (page === "verify") return wrapScreen(<VerifyEmailPage api={api} />);
      const link = phase.link;
      return runs(() => wrapScreen(
        <AuthScreen
          api={api}
          initialMode={page === "signup" ? "signup" : "signin"}
          // A login token is not kept: it gets this browser its device session, which is.
          onSignedIn={goOnAs}
          links={{
            open: openKept,
            onLink: (token) => setPhase({ kind: "signInLink", token }),
            onHere: goOnAsKept,
            asking: link === "ask",
            off: link === "off",
            popup: onLink,
          }}
        />,
      ));
    }
    case "signInLink": {
      const leave = (link?: "ask" | "off") => {
        forgetSignInLink();
        setPhase({ kind: "auth", link });
      };
      return runs(() => wrapScreen(
        <SignInLinkScreen
          api={api}
          token={phase.token}
          trouble={phase.trouble}
          open={openKept}
          place={() => SignInPlace.read(store)}
          onSignedIn={(session, place) => {
            forgetSignInLink();
            linkSignIn.current = { session, place };
            goOnAs(session);
          }}
          onOpenApp={goOnAsKept}
          onAsk={() => leave("ask")}
          onSignIn={() => leave()}
          onOff={() => leave("off")}
        />,
      ));
    }
    case "join":
      return runs(() => wrapScreen(
        <JoinPage
          api={api}
          store={store}
          open={async (session, opts) => {
            // Compatibility mode, agreed to before, is entered before any key is read or made (as in `proceed`).
            await e2eReadiness(await checkSupport());
            return CloudAccount.open(api, session, store, { origin, onSession: saveSession, keyReadRetryMs, ...opts });
          }}
          onApp={(session) => toApp(session)}
          onJoined={(session) => {
            // In the account now: a tab of this browser that waits to be let in follows (`sign-in-elsewhere.ts`).
            tellOtherPages();
            toApp(session, { joined: true });
          }}
          onSignIn={() => {
            goPublic(SIGN_IN_PATH, { replace: true });
            setPhase({ kind: "auth" });
          }}
        />,
      ));
    case "genesis":
      return (
        <GenesisScreen
          account={phase.account}
          onDone={(words) => (words ? setPhase({ kind: "recovery", account: phase.account, words }) : letIn(phase.account))}
        />
      );
    case "recovery":
      return wrapScreen(<RecoveryWords words={phase.words} onDone={() => letIn(phase.account)} />);
    case "pairing":
      return wrapScreen(
        withSignOut(
          <PairingScreen
            account={phase.account}
            onPaired={() => void proceed(phase.account.session)}
            onPending={() => setPhase({ kind: "pending", account: phase.account })}
            onSignOut={() => setAskSignOut(phase.account)}
            onSignInAgain={(mode) => void signInAgainToPair(phase.account, mode)}
          />,
        ),
      );
    case "pending": {
      // Joined with a passkey: the pairing offer another device approves it by; with the recovery words: their own waiting screen.
      const Waiting = phase.account.chain?.deviceRecord(phase.account.deviceId)?.viaPasskey ? PasskeyPendingScreen : PendingScreen;
      return wrapScreen(
        withSignOut(
          <Waiting
            account={phase.account}
            onActive={() => letIn(phase.account)}
            onRemoved={() => void wipeRemoved(phase.account, null, store).then((failures) => setPhase({ kind: "removed", failures }))}
            onSignOut={() => setAskSignOut(phase.account)}
          />,
        ),
      );
    }
    case "noKeys":
      return wrapScreen(
        withSignOut(
          <NoKeysScreen
            account={phase.account}
            onKeys={() => void proceed(phase.account.session)}
            onRemoved={() => void wipeRemoved(phase.account, null, store).then((failures) => setPhase({ kind: "removed", failures }))}
            onSignOut={() => setAskSignOut(phase.account)}
          />,
        ),
      );
    case "removed":
      return <RemovedScreen failures={phase.failures} />;
    case "deleted":
      return <AccountDeletedScreen failures={phase.failures} />;
    case "refused":
      return <RefusedScreen reason={phase.reason} account={phase.account} />;
    case "shell":
      if (onLink) return wrapScreen(<LinkFlow account={phase.account} link={phase.link} />);
      return (
        <>
          <ShellView shell={phase.shell}>
            {children}
          </ShellView>
          {/* The page's one connection log, whichever of the shell's views is shown. */}
          <ScreenErrorBoundary resetKey={phase.kind}>
            <ConnectionLogHost />
          </ScreenErrorBoundary>
        </>
      );
    case "fork":
      return <ForkScreen message={phase.message} held={phase.held} />;
    case "unsupported": {
      const { session } = phase;
      return wrapScreen(
        <UnsupportedBrowserScreen
          missing={phase.missing}
          compat={phase.compat}
          held={phase.held}
          onTrust={
            phase.compat
              ? () => {
                  consentToCompat(phase.missing);
                  setConsents((n) => n + 1);
                  setPhase({ kind: "boot" });
                  void proceed(session);
                }
              : undefined
          }
        />,
      );
    }
    case "keysUnreadable": {
      const { session } = phase;
      return (
        <KeysUnreadableScreen
          reason={phase.reason}
          message={phase.message}
          held={{ api, token: session.token, account: session.account, store }}
          // A kept device session outlives a reload, which reads the store on a fresh page; a sign-in's login token does not.
          onRetry={() => (session.device ? location.reload() : (setPhase({ kind: "boot" }), void proceed(session)))}
          onNewDevice={() => {
            setPhase({ kind: "boot" });
            void proceed(session, { replaceUnreadableKeys: true });
          }}
        />
      );
    }
    case "clockSkew": {
      const { session } = phase;
      return (
        <ClockSkewScreen
          serverTimeMs={phase.serverTimeMs}
          detectedAtMs={phase.detectedAtMs}
          held={phase.held}
          onRetry={() => {
            setPhase({ kind: "boot" });
            void proceed(session);
          }}
        />
      );
    }
    case "error":
      return <ErrorScreen message={phase.message} held={phase.held} onRetry={phase.again && (() => goOnAs(phase.again!))} />;
  }
}

/**
 * The account's chain, as the hub serves it, conflicts with one this browser
 * verified (a fork): the page stopped using the account. Exported so the
 * screen can be previewed on its own.
 */
export function ForkScreen({ message, held }: { message: string; held?: HeldSession }) {
  const { t } = useTranslation();
  return (
    <StatusScreen
      title={t("the account does not match what this browser verified")}
      primaryLabel={t("check again")}
      onPrimary={() => location.reload()}
      secondary={
        <SignOutChoice held={held}>
          {(ask) => (
            <button type="button" className={quiet} onClick={ask}>
              {t("sign out")}
            </button>
          )}
        </SignOutChoice>
      }
    >
      <Note tone="danger">
        <p className="text-xs leading-5 text-danger">
          {t(
            "Droppen stopped using the account in this browser: the hub served a history of the account's devices that conflicts with the one this browser verified before. It may be holding a change back, or showing your devices different histories. Look at the account's devices from another device you trust before you use it here again.",
          )}
        </p>
        <div data-signal="fork" className="font-mono text-2xs break-words text-danger">{message}</div>
      </Note>
    </StatusScreen>
  );
}

/**
 * This browser's device keys did not come (`reason`), even read again:
 * nothing was replaced, and nothing signs in as a new device unless the
 * person asks — after a question of its own, with a confirm button of its
 * own (a double tap on "use this browser as a new device" cannot reach it)
 * and a way back. When the keys will never open again (`gone`) that is the
 * thing to do, and says so; otherwise trying again is. Exported so the
 * screen can be previewed on its own.
 */
export function KeysUnreadableScreen({
  reason,
  message,
  held,
  onRetry,
  onNewDevice,
}: {
  reason: UnreadableReason;
  message: string;
  held?: HeldSession;
  onRetry: () => void;
  onNewDevice: () => void;
}) {
  const { t } = useTranslation();
  const [confirming, setConfirming] = useState(false);
  const question = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const opened = useRef(false);
  const warning = useId();
  // The question takes the focus (and a screen reader's attention) when it
  // opens; closed again, the focus goes back to the button that opened it.
  useEffect(() => {
    if (confirming) question.current?.focus();
    else if (opened.current) trigger.current?.focus();
    opened.current = confirming;
  }, [confirming]);
  const gone = reason === "gone";
  const ask = (
    <button
      ref={trigger}
      type="button"
      data-testid="keys-new-device"
      data-variant={gone ? "primary" : undefined}
      className={gone ? primary : quiet}
      disabled={confirming}
      aria-expanded={confirming}
      onClick={() => setConfirming(true)}
    >
      {t("use this browser as a new device")}
    </button>
  );
  const retry = (
    <button type="button" data-testid="keys-retry" data-variant={gone ? undefined : "primary"} className={gone ? quiet : primary} onClick={onRetry}>
      {t("try again")}
    </button>
  );
  return (
    <Centered>
      <Panel title={t("this browser could not open its device keys")}>
        <Note tone={gone ? "danger" : "warn"}>
          <p data-testid="keys-unreadable-why" className="text-xs leading-5">
            {reason === "gone"
              ? t(
                  "This browser can no longer open the keys it stored for this device: the key it protects stored keys with has changed, so they will not come back. Use this browser as a new device; the old one then has to be removed in my devices on another device.",
                )
              : reason === "stored"
                ? t(
                    "The keys are still stored in this browser, but it would not hand them back just now. Nothing was replaced: this is often temporary, for example right after the page was reloaded in the background. Try again.",
                  )
                : t("This browser's storage did not answer when its device keys were read. Nothing was replaced: try again in a moment.")}
          </p>
          <div data-signal="keys-unreadable" className="font-mono text-2xs break-words text-faint">{message}</div>
        </Note>
        <div className="flex flex-wrap gap-2">
          {gone ? ask : retry}
          {gone ? retry : ask}
          <SignOutChoice held={held}>
            {(ask) => (
              <button type="button" className={quiet} onClick={ask}>
                {t("sign out")}
              </button>
            )}
          </SignOutChoice>
        </div>
        {confirming && (
          <ConfirmAlert
            ref={question}
            ariaLabel={t("use this browser as a new device")}
            ariaDescribedBy={warning}
            tabIndex={-1}
            testId="keys-new-device-confirm"
            tone="danger"
            className="outline-none"
            confirmTestId="keys-new-device-confirm-button"
            confirmLabel={t("replace the keys and sign in as a new device")}
            onConfirm={onNewDevice}
            onCancel={() => setConfirming(false)}
          >
            <p id={warning} className="text-xs leading-5 text-danger">
              {t(
                "Signing in as a new device replaces these keys for good: this browser then has to be paired again, and its old device must be removed in my devices on another device.",
              )}
            </p>
          </ConfirmAlert>
        )}
      </Panel>
    </Centered>
  );
}

let storageAsked = false;

/** Ask once per page that the browser keep this site's storage (the device keys) out of eviction; what it answered goes to the console. */
function keepDeviceStorage(): void {
  if (storageAsked) return;
  storageAsked = true;
  void keepStorage().then((kept) => {
    if (kept === false) console.info("cloud: the browser did not grant persistent storage; it may still clear this site's storage under pressure");
  });
}

/** Exported so the screen can be previewed on its own. */
export function ErrorScreen({ message, held, onRetry = () => location.reload() }: { message: string; held?: HeldSession; onRetry?: () => void }) {
  const { t } = useTranslation();
  return (
    <StatusScreen
      title={t("something went wrong")}
      primaryLabel={t("retry")}
      onPrimary={onRetry}
      secondary={
        <SignOutChoice held={held}>
          {(ask) => (
            <button type="button" className={quiet} onClick={ask}>
              {t("sign out")}
            </button>
          )}
        </SignOutChoice>
      }
    >
      <Note tone="danger">
        <div data-signal="failed" className="font-mono text-2xs break-words text-danger">{message}</div>
      </Note>
    </StatusScreen>
  );
}

/**
 * This device was removed from the account (the chain says so): forget its keys (user keys, the cached keyring,
 * its device keys) and every offline copy and the key that sealed them, and stop talking to the hub as it. Every
 * clear is waited for; what failed comes back, to be shown. The kept session goes too when it is this sign-in's
 * (`ownsKeptSession`). Found in a later sign-in of the account, the page goes to the sign-in page, as when another
 * page ends its sign-in, and nothing comes back: it shows nothing before it goes. Exported for tests.
 */
export async function wipeRemoved(account: CloudAccount, link: HubLink | null, store: KeyStore): Promise<string[]> {
  account.stopSession();
  link?.stop();
  endHubShell();
  const failures = await wipeAccountHere(account, store);
  if (failures.length) console.warn("cloud: the removed device could not clear:", failures);
  if (await ownsKeptSession(store, account.wipedIn, account.session.token)) clearSession();
  if (account.wipedIn !== "again") return failures;
  location.replace(SIGN_IN_PATH);
  return new Promise<never>(() => undefined);
}

/** Exported so the screen can be previewed on its own. */
export function GenesisScreen({ account, onDone }: { account: CloudAccount; onDone: (words: string[] | null) => void }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState<"with" | "without" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const create = async (withRecovery: boolean) => {
    setBusy(withRecovery ? "with" : "without");
    setError(null);
    try {
      onDone(await account.createGenesis(withRecovery));
    } catch (err) {
      setError(errorText(err));
      setBusy(null);
    }
  };
  return (
    <Centered>
      <Panel title={t("set up this device")}>
        <p className="text-xs leading-5 text-muted">
          {t("This browser now holds this account's device keys. They stay on this device and are never sent to our servers: everything you see here is decrypted on this device.")}
        </p>
        <OfflineCopyNote />
        <p className="text-xs leading-5 text-muted">
          {t("You can add 12 recovery words now or any time later from your account settings to get back in if you lose every device.")}
        </p>
        <ErrorLine message={error} />
        <button type="button" data-variant="primary" disabled={busy !== null} onClick={() => void create(false)} className={primary}>
          {busy === "without" && <CircleNotchIcon className="size-3.5 animate-spin" />}
          {t("start using Droppen")}
        </button>
        <button type="button" disabled={busy !== null} onClick={() => void create(true)} className={quiet}>
          {busy === "with" && <CircleNotchIcon className="size-3.5 animate-spin" />}
          {t("set up recovery words now")}
        </button>
      </Panel>
    </Centered>
  );
}

/**
 * 「我的设备」, or the app on the machine in view: which is the shell's
 * focus, and changing it changes this in place. Opening a machine from
 * 「我的设备」 goes back to the app's address — the same section of it for a
 * machine other than the one the app last showed (`HubShell.select`) — and
 * a session or a terminal picked on the dashboard opens on its own machine
 * (`HubShell.openAt`).
 */
function ShellView({ shell, children }: { shell: HubShell; children: ReactNode }) {
  const focus = useStore(shell.focus);
  const pathname = usePathname();
  // The machine's views, fetched while 「我的设备」 is read: the router that
  // would start this renders only with a machine in view.
  useEffect(prefetchViews, []);
  if (focus !== null) return <>{children}</>;
  // The account's settings: the other page with no device in view (`devices-route.ts`).
  if (isAccountPath(pathname)) {
    return (
      <ScreenErrorBoundary resetKey={pathname}>
        <AccountScreen account={shell.account} link={shell.link} />
      </ScreenErrorBoundary>
    );
  }
  return (
    <ScreenErrorBoundary resetKey={pathname}>
      <MyDevicesScreen account={shell.account} link={shell.link} />
    </ScreenErrorBoundary>
  );
}

