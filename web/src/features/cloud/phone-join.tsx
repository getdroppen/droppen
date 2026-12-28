/*
 * 「在手机上用 Droppen」: this device shows a QR code, the phone's camera
 * opens it and the phone is in the account, with nothing typed on it
 * (`lib/hub/join-offer.ts`; the phone's page is `join-page.tsx`). Offered on
 * 「我的设备」 ({@link PhoneJoinRow}), under 「添加浏览器或手机」
 * (`add-browser.tsx`) and in the sign-in window's next step
 * (`features/link/link-popup.tsx`) — and only by a hub that takes these codes
 * ({@link usePhoneJoin}); with another, each says what it did before.
 *
 * Whoever scans the code asks to join. The one thing between them and the
 * account is the person comparing the check code here with the one on their
 * own phone, so that step is made to be read: its two answers are at opposite
 * ends, neither chosen beforehand, and "they match" does nothing in its first
 * second — a click meant for what was there before lands on nothing.
 */
import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CheckIcon, CircleNotchIcon, DeviceMobileIcon, QrCodeIcon, XIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import { formatCountdown } from "@/lib/format";
import type { CloudAccount } from "@/lib/hub/account";
import { HubApiError, hubErrorKind, type Proof, type SignInMethods } from "@/lib/hub/api";
import { type JoinCodesOn, useJoinCodes } from "@/lib/hub/join-codes";
import { JoinOffer, type JoinOfferState } from "@/lib/hub/join-offer";
import type { HubLink } from "@/lib/hub/link";
import { pageCredentials, passkeyCancelled } from "@/lib/hub/passkey";
import { atLimit, DEVICES_KEY } from "@/lib/hub/plan";
import { useTicker } from "@/lib/ticker";
import { RetireReplaced } from "./add-device";
import { isPhone } from "./is-phone";
import { dismissHint, useHint } from "./onboarding";
import { useProof } from "./password-settings";
import { LimitNote, useMe } from "./plan";
import { QrCode } from "./qr";
import { CheckCode, ErrorLine, errorText, Note, primary, quiet, secondary } from "./ui";

/** Whether this device can show a phone a code (`null`: not known, the hub did not say; `undefined`: being asked). Not a device that cannot add one. */
export function usePhoneJoin(account: CloudAccount): JoinCodesOn | undefined {
  const may = account.standing === "active" && account.isAdmin;
  const on = useJoinCodes(account.api, account.account, account.session.token, may);
  return may ? on : false;
}

/** What it is, on every way in. */
function useWords(): { title: string; body: string } {
  const { t } = useTranslation();
  return isPhone()
    ? { title: t("Use Droppen on another phone"), body: t("Scan a QR code with the other phone's camera. No e-mail or password to type.") }
    : { title: t("Use Droppen on your phone"), body: t("Scan a QR code with your phone's camera. No e-mail or password to type.") };
}

/** The way in on 「我的设备」, until a phone joined by it or the person puts it away. */
export function PhoneJoinRow({ account, onOpen }: { account: CloudAccount; onOpen: () => void }) {
  const { t } = useTranslation();
  const open = useHint("phone-join", account.account);
  const on = usePhoneJoin(account);
  const { title, body } = useWords();
  if (!open || on === undefined || on === false) return null;
  return (
    <div data-testid="phone-join-row" className="flex items-start gap-3 px-6 max-md:px-4 md:items-center">
      <div className="flex min-w-0 flex-1 flex-col items-start gap-2.5 md:flex-row md:items-center md:gap-6">
        <p className="text-xs leading-5 text-muted md:max-w-3xl">
          <span className="font-medium text-fg">{title}</span>
          <br className="md:hidden" />
          <span className="max-md:hidden"> · </span>
          {body}
        </p>
        <button
          type="button"
          data-testid="phone-join-open"
          className={cn(secondary, "h-auto min-h-9 py-1.5 max-md:min-h-11 max-md:w-full md:ml-auto md:h-7 md:min-h-0 md:shrink-0 md:px-2.5 md:py-0")}
          onClick={onOpen}
        >
          <QrCodeIcon aria-hidden="true" className="size-3.5 shrink-0" />
          {t("show the QR code")}
        </button>
      </div>
      <button
        type="button"
        data-testid="phone-join-dismiss"
        aria-label={t("dismiss")}
        title={t("dismiss")}
        onClick={() => dismissHint("phone-join", account.account)}
        className="flex size-5 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg pointer-coarse:size-9"
      >
        <XIcon className="size-3" />
      </button>
    </div>
  );
}

/** What {@link PhoneJoin} needs of whoever shows it. */
export interface PhoneJoinProps {
  account: CloudAccount;
  link: HubLink;
  /** The person asked for the code already: it is made at once. */
  start?: boolean;
  /** To the other way, by an 8-digit code: chosen, or all there is (`off`: a code was asked for, or was out, and the hub said it takes none). */
  onCode: (why?: "off") => void;
  /** To the account's devices, where one can be removed. */
  onDevices: () => void;
  onDone: () => void;
}

/** The code, and everything up to the phone being in. */
export function PhoneJoin({ account, link, start = false, onCode, onDevices, onDone }: PhoneJoinProps) {
  const me = useMe(account, link);
  const [offer, setOffer] = useState<JoinOffer | null>(null);
  const [state, setState] = useState<JoinOfferState>({ kind: "idle" });
  // Known when the page opened, a full account or a held activation is said before a code is made: no phone could be added.
  const full = atLimit(me?.plan, DEVICES_KEY);
  const held = account.heldBack ?? null;
  /** A code was asked for: by whoever opened this, or since. */
  const asked = useRef(start && !full && !held);
  const off = useRef(onCode);
  off.current = onCode;
  useEffect(() => {
    const made = new JoinOffer({ account, link, me, guard: me?.joins });
    /** A phone came in by it: what offers this has done its work. */
    const joined = () => dismissHint("phone-join", account.account);
    setOffer(made);
    setState(made.state);
    const stop = made.onState((next) => {
      setState(next);
      if (next.kind === "making") asked.current = true;
      if (next.kind === "off") off.current("off");
      if (next.kind === "added" && next.phone === "in") joined();
    });
    // Not in the effect itself: one undone at once (a strict render) makes no code. One made anew (the account's answers came in) makes its own.
    const timer = asked.current ? setTimeout(() => void made.start(), 0) : null;
    return () => {
      if (timer) clearTimeout(timer);
      // Left just after "they match": as good as in, unless it was said that it is not.
      if (made.state.kind === "added" && made.state.phone === "coming") joined();
      stop();
      made.close();
    };
  }, [account, link, me]);
  const again = useCallback(() => void offer?.start(), [offer]);
  if (state.kind === "idle" && (!start || full || held)) return <Idle full={full ? <LimitNote hit={full} /> : null} held={!!held} onStart={again} onCode={() => onCode()} />;
  if (!offer || state.kind === "off") return null;
  return <PhoneJoinCard state={state} offer={offer} account={account} link={link} onCode={() => onCode()} onDevices={onDevices} onDone={onDone} />;
}

/** Before a code is made: what it does, and the two ways. */
function Idle({ full, held, onStart, onCode }: { full: ReactNode; held: boolean; onStart: () => void; onCode: () => void }) {
  const { t } = useTranslation();
  const { title, body } = useWords();
  return (
    <div data-testid="phone-join" data-state="idle" className="flex flex-col gap-3 rounded-md border border-border p-4">
      <div className="flex items-start gap-3">
        <DeviceMobileIcon aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-muted" />
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <h3 className="text-sm leading-5 font-semibold text-fg">{title}</h3>
          <p className="text-xs leading-5 text-muted">{body}</p>
        </div>
      </div>
      {full}
      {held && <HeldNote />}
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" data-testid="phone-join-start" data-variant="primary" className={cn(primary, "max-md:h-11 max-md:w-full")} disabled={!!full || held} onClick={onStart}>
          <QrCodeIcon aria-hidden="true" className="size-3.5" />
          {t("show the QR code")}
        </button>
        <CodeInstead onCode={onCode} />
      </div>
    </div>
  );
}

function HeldNote() {
  const { t } = useTranslation();
  return (
    <Note tone="danger">
      <p data-testid="pairing-held" className="text-xs leading-5 text-muted">
        {t("approve or remove the device whose activation is held back first")}
      </p>
    </Note>
  );
}

function CodeInstead({ onCode }: { onCode: () => void }) {
  const { t } = useTranslation();
  return (
    <button type="button" data-testid="phone-join-code" className={cn(quiet, "text-left max-md:h-auto max-md:min-h-11 max-md:w-full max-md:text-center")} onClick={onCode}>
      {t("No camera, or not a phone? Use an 8-digit code")}
    </button>
  );
}

/** How long "they match" does nothing for, once the check code is there. */
export const LOOK_FIRST_MS = 1_000;

type Say = { title: string; tone?: "ok" | "danger" | "warn"; alert?: boolean };

/** Whether the phone is said not to answer: not while this device is offline itself, and would not know. */
const silent = (state: JoinOfferState): boolean => state.kind === "scanned" && state.gone && !state.offline;

/** Each state as it reads: its heading, and whether it is one to interrupt for. */
function useSaid(state: JoinOfferState): Say {
  const { t } = useTranslation();
  switch (state.kind) {
    case "idle":
    case "making":
    case "off":
      return { title: t("Making a code…") };
    case "prove":
      return { title: t("Check it's you first") };
    case "waiting":
      return { title: isPhone() ? t("Scan this with the other phone's camera") : t("Scan this with your phone's camera") };
    case "scanned":
      return silent(state) ? { title: t("The phone is not answering."), tone: "warn" } : { title: t("A phone scanned the code") };
    case "confirm":
    case "adding":
      return state.kind === "confirm" && state.left
        ? { title: t("The phone may have stopped waiting."), tone: "warn", alert: true }
        : { title: t("A phone wants to join. Does it show this code?"), alert: true };
    case "added":
      return state.phone === "in"
        ? { title: t("Your phone is in."), tone: "ok" }
        : state.phone === "late"
          ? { title: t("Added, but your phone has not come in yet."), tone: "warn", alert: true }
          : { title: t("Added. Waiting for your phone.") };
    case "rejecting":
      return state.offline ? { title: t("Not finished yet. Don't close this page."), tone: "warn", alert: true } : { title: t("Turning it away…") };
    case "rejectFailed":
      return { title: t("It is not turned away yet."), tone: "danger", alert: true };
    case "rejected":
      return state.why === "unproved" ? { title: t("That device could not prove it scanned this code."), tone: "warn", alert: true } : { title: t("Turned away.") };
    case "inChain":
      return { title: t("It is already in your account."), tone: "danger", alert: true };
    case "over":
      return {
        title:
          state.why === "expired" ? t("This code ran out.") : state.why === "replaced" ? t("This code was replaced.") : state.why === "waited" ? t("The phone stopped waiting.") : t("The phone went away."),
      };
    case "failed":
      return { title: hubErrorKind(state.error) === "rate" ? t("Too many codes for now.") : t("The code could not be made."), tone: "danger", alert: true };
  }
}

/** Exported for the render tests. */
export function PhoneJoinCard({
  state,
  offer,
  account,
  link,
  onCode,
  onDevices,
  onDone,
}: {
  state: JoinOfferState;
  offer: Pick<JoinOffer, "start" | "add" | "reject">;
  account: CloudAccount;
  link: HubLink;
  onCode: () => void;
  onDevices: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const said = useSaid(state);
  const card = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // Another step: the heading takes the focus from what went away with the last one — never from somewhere else on the page.
  const step = state.kind === "adding" ? "confirm" : state.kind;
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    const at = document.activeElement;
    // The one step that waits for an answer comes into view too, where the page was scrolled on meanwhile.
    if (!at || at === document.body || card.current?.contains(at)) heading.current?.focus({ preventScroll: step !== "confirm" });
  }, [step]);
  const makeAnother = (
    <button type="button" data-testid="phone-join-again" data-variant="primary" className={cn(primary, "max-md:h-11")} onClick={() => void offer.start()}>
      {t("Show a new code")}
    </button>
  );
  /** The same, beside something else to do. */
  const orAnother = (
    <button type="button" data-testid="phone-join-again" className={cn(secondary, "max-md:h-11")} onClick={() => void offer.start()}>
      {t("Show a new code")}
    </button>
  );
  const notMine = (
    <button type="button" data-testid="phone-join-not-mine" className={cn(secondary, "max-md:h-11")} disabled={state.kind === "adding"} onClick={() => void offer.reject()}>
      {t("Not mine")}
    </button>
  );
  const close = (
    <button type="button" className={cn(quiet, "max-md:h-11")} onClick={onDone}>
      {t("close")}
    </button>
  );
  return (
    <div
      ref={card}
      data-testid="phone-join"
      data-state={state.kind}
      data-phone={state.kind === "added" ? state.phone : undefined}
      data-signal={said.tone}
      className={cn(
        "flex flex-col gap-3 rounded-md border border-border p-4",
        state.kind === "confirm" && "border-fg",
        said.tone === "ok" && "shadow-[inset_2px_0_0_var(--color-ok)]",
        said.tone === "danger" && "shadow-[inset_2px_0_0_var(--color-danger)]",
        said.tone === "warn" && "shadow-[inset_2px_0_0_var(--color-warn)]",
      )}
    >
      {/* Said as it changes: two regions that stay, so a reader hears each change once, the ones to act on at once. */}
      <div role="status" className="sr-only">{said.alert ? "" : said.title}</div>
      <div role="alert" className="sr-only">{said.alert ? said.title : ""}</div>
      <h3 ref={heading} tabIndex={-1} className="flex items-center gap-2 text-sm leading-5 font-semibold text-fg outline-none">
        {(state.kind === "making" || (state.kind === "scanned" && !silent(state)) || state.kind === "rejecting" || (state.kind === "added" && state.phone === "coming")) && <CircleNotchIcon aria-hidden="true" className="size-4 shrink-0 animate-spin text-faint" />}
        {state.kind === "added" && state.phone === "in" && <CheckIcon aria-hidden="true" className="size-4 shrink-0 text-ok" />}
        {said.title}
      </h3>
      {state.kind === "prove" && <Prove account={account} error={state.error} onProof={(proof) => offer.start(proof)} onCancel={onDone} />}
      {state.kind === "waiting" && <Waiting state={state} onCode={onCode} onCancel={onDone} />}
      {state.kind === "scanned" && (
        <>
          <Text>
            {state.offline
              ? t("This device is offline. It goes on as soon as it is back.")
              : state.gone
                ? t("It may be locked or offline. Open the page on it again: it goes on by itself. Or show a new code.")
                : t("Getting its check code…")}
          </Text>
          {state.slow && !state.gone && <Text>{t("This is taking long. Keep the page open on the phone, or show a new code.")}</Text>}
          <Row>
            {notMine}
            {state.slow && orAnother}
          </Row>
        </>
      )}
      {(state.kind === "confirm" || state.kind === "adding") && <Compare state={state} offer={offer} notMine={notMine} another={orAnother} onDevices={onDevices} />}
      {state.kind === "added" && (
        <>
          {state.phone === "coming" && <Text>{t("It opens Droppen by itself as soon as it is connected. If it is locked, unlock it.")}</Text>}
          {state.phone === "late" && <Text>{t("Unlock it and keep its page open: it goes on by itself. If that page has stopped or is gone, remove the phone in my devices, then show a new code and scan it again.")}</Text>}
          {/* The one it takes the place of may be all the phone has until it is in. */}
          {state.phone === "in" && <RetireReplaced account={account} link={link} added={state.device} />}
          <Row>
            {state.phone === "late" && (
              <button type="button" data-testid="phone-join-remove" className={cn(secondary, "max-md:h-11")} onClick={onDevices}>
                {t("Go to my devices")}
              </button>
            )}
            <button type="button" data-testid="phone-join-done" className={cn(secondary, "max-md:h-11")} onClick={onDone}>
              {t("done")}
            </button>
          </Row>
        </>
      )}
      {state.kind === "rejecting" && state.offline && <Text>{t("This device is offline. It tries again by itself as soon as it is back.")}</Text>}
      {state.kind === "rejectFailed" && (
        <>
          <Text>{t("The device is still waiting to be added. It can read nothing until you add it.")}</Text>
          <ErrorLine message={errorText(state.error)} />
          <Row>
            <button type="button" data-testid="phone-join-reject-again" data-variant="primary" className={cn(primary, "max-md:h-11")} onClick={() => void offer.reject()}>
              {t("try again")}
            </button>
          </Row>
        </>
      )}
      {state.kind === "rejected" && (
        <>
          <Text>
            {state.why === "unproved"
              ? t("It was turned away. Nothing was added.")
              : t("That device was signed out and the code no longer works. Nothing was added. If you did not scan it, someone else saw the code.")}
          </Text>
          <Row>
            {makeAnother}
            {close}
          </Row>
        </>
      )}
      {state.kind === "inChain" && (
        <>
          <Text>{t("Another of your devices added it. If it is not yours, remove it.")}</Text>
          <Row>
            <button type="button" data-testid="phone-join-remove" className={cn(secondary, "max-md:h-11")} onClick={onDevices}>
              {t("Remove it in my devices")}
            </button>
          </Row>
        </>
      )}
      {state.kind === "over" && (
        <>
          {state.why === "replaced" && <Text>{t("A newer one was made in another tab or window, or how you sign in changed.")}</Text>}
          {state.why === "waited" && <Text>{t("The codes were not compared in time. Nothing was added. Show a new code and scan it again.")}</Text>}
          {state.why === "lost" && <Text>{t("It closed the page or lost its connection before it was done. Nothing was added.")}</Text>}
          <Row>
            {makeAnother}
            {close}
          </Row>
        </>
      )}
      {state.kind === "failed" && (
        <>
          <Failure error={state.error} />
          <Row>
            {hubErrorKind(state.error) !== "rate" && makeAnother}
            <CodeInstead onCode={onCode} />
          </Row>
        </>
      )}
    </div>
  );
}

const Text = ({ children }: { children: ReactNode }) => <p className="text-xs leading-5 text-muted">{children}</p>;
const Row = ({ children }: { children: ReactNode }) => <div className="flex flex-wrap items-center gap-2">{children}</div>;

function Failure({ error }: { error: unknown }) {
  const { t } = useTranslation();
  if (hubErrorKind(error) !== "rate") return <ErrorLine message={errorText(error)} />;
  const ms = error instanceof HubApiError ? error.retryAfterMs : undefined;
  return <Text>{ms === undefined ? t("Try again later, or use an 8-digit code.") : t("Try again in {{n}} min, or use an 8-digit code.", { n: Math.max(1, Math.ceil(ms / 60_000)) })}</Text>;
}

/** The code itself, and how long it works. */
function Waiting({ state, onCode, onCancel }: { state: Extract<JoinOfferState, { kind: "waiting" }>; onCode: () => void; onCancel: () => void }) {
  const { t } = useTranslation();
  const now = useTicker(1000);
  const left = state.endsMs - now;
  return (
    <>
      {left > 0 ? (
        <QrCode key={state.link} text={state.link} label={t("QR code that lets a phone ask to join your account")} testId="phone-join-qr" />
      ) : (
        <div className="flex aspect-square w-full max-w-64 items-center justify-center self-center rounded-md border border-border">
          <CircleNotchIcon className="size-4 animate-spin text-faint" />
        </div>
      )}
      <p data-testid="phone-join-left" className="text-center font-mono text-xs text-fg tabular-nums">
        {t("Works once. {{time}} left.", { time: formatCountdown(left) })}
      </p>
      <Text>{t("Only scan it yourself: whoever scans it asks to join your account.")}</Text>
      {state.offline && (
        <p role="status" data-signal="warn" className="text-xs leading-5 text-warn-fg">
          {t("This device is offline. It goes on as soon as it is back.")}
        </p>
      )}
      <Row>
        <CodeInstead onCode={onCode} />
        <button type="button" className={cn(quiet, "max-md:h-11 max-md:w-full")} onClick={onCancel}>
          {t("cancel")}
        </button>
      </Row>
    </>
  );
}

/** The check code, and the person's answer to it. */
function Compare({
  state,
  offer,
  notMine,
  another,
  onDevices,
}: {
  state: Extract<JoinOfferState, { kind: "confirm" | "adding" }>;
  offer: Pick<JoinOffer, "add">;
  notMine: ReactNode;
  another: ReactNode;
  onDevices: () => void;
}) {
  const { t } = useTranslation();
  const why = useId();
  const [looked, setLooked] = useState(false);
  const left = state.kind === "confirm" && state.left;
  // And as it is said to look again: the second half of a double click is no answer to that.
  useEffect(() => {
    setLooked(false);
    const timer = setTimeout(() => setLooked(true), LOOK_FIRST_MS);
    return () => clearTimeout(timer);
  }, [left]);
  const adding = state.kind === "adding";
  return (
    <>
      <CheckCode value={state.fingerprint} />
      {left ? (
        <>
          <Text>{t("Look at your phone again. If it still shows this very code, add it. If it shows something else, choose “Not mine”. If it shows no code any more, show a new one here and scan it.")}</Text>
          <div className="flex max-md:flex-col">{another}</div>
        </>
      ) : (
        <Text>{t("Compare all of it. If your phone shows something else, or nothing, choose “Not mine”.")}</Text>
      )}
      {state.kind === "confirm" && state.limit && <LimitNote hit={state.limit} action={{ label: t("devices"), onClick: onDevices }} />}
      {state.kind === "confirm" && state.error != null && <ErrorLine message={errorText(state.error)} />}
      <div className="flex items-center justify-between gap-6 max-md:flex-col-reverse max-md:items-stretch">
        {notMine}
        {/* Never `disabled` while it waits: a button that left the focus order would lose whoever is on it, and could not say why. */}
        <button
          type="button"
          data-testid="phone-join-match"
          data-variant="primary"
          className={cn(primary, "max-md:h-11 aria-disabled:opacity-40")}
          aria-disabled={!looked || adding || undefined}
          aria-describedby={looked ? undefined : why}
          onClick={() => {
            if (looked && !adding) void offer.add();
          }}
        >
          {adding && <CircleNotchIcon aria-hidden="true" className="size-3.5 animate-spin" />}
          {t("They match: add it")}
        </button>
      </div>
      <p id={why} className={cn("text-right text-2xs leading-4 text-faint max-md:text-center", looked && "invisible")}>
        {t("Look at both codes first: the button works in a moment.")}
      </p>
    </>
  );
}

/** The person proves who they are, where this device signed in too long ago to show a code. */
function Prove({ account, error, onProof, onCancel }: { account: CloudAccount; error: unknown; onProof: (proof: Proof) => Promise<void>; onCancel: () => void }) {
  const { t } = useTranslation();
  const [methods, setMethods] = useState<SignInMethods | null>(null);
  const [failed, setFailed] = useState<unknown>(null);
  useEffect(() => {
    let live = true;
    account.api.signInMethods(account.session.token).then(
      (m) => live && setMethods(m),
      (err: unknown) => live && setFailed(err),
    );
    return () => {
      live = false;
    };
  }, [account]);
  return (
    <>
      <Text>{t("You signed in here a while ago. This code lets a new device ask to join, so prove it is you.")}</Text>
      {methods ? <ProveForm account={account} methods={methods} error={error} onProof={onProof} onCancel={onCancel} /> : failed === null ? <CircleNotchIcon className="size-4 animate-spin text-faint" /> : <ErrorLine message={errorText(failed)} />}
    </>
  );
}

function ProveForm({ account, methods, error, onProof, onCancel }: { account: CloudAccount; methods: SignInMethods; error: unknown; onProof: (proof: Proof) => Promise<void>; onCancel: () => void }) {
  const { t } = useTranslation();
  const proof = useProof(account, account.session.token, methods, pageCredentials() !== null);
  const [busy, setBusy] = useState(false);
  const [asking, setAsking] = useState<unknown>(null);
  const shown = asking ?? error;
  return (
    <form
      className="flex flex-col gap-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (busy || !proof.ready) return;
        setBusy(true);
        setAsking(null);
        proof
          .get()
          .then(onProof, (err: unknown) => setAsking(err))
          .finally(() => setBusy(false));
      }}
    >
      {proof.fields}
      <ErrorLine message={shown == null ? null : passkeyCancelled(shown) ? t("no passkey was used") : errorText(shown)} />
      <Row>
        <button type="submit" data-testid="phone-join-prove" data-variant="primary" className={cn(primary, "max-md:h-11")} disabled={busy || !proof.ready}>
          {busy && <CircleNotchIcon aria-hidden="true" className="size-3.5 animate-spin" />}
          {t("continue")}
        </button>
        <button type="button" className={cn(quiet, "max-md:h-11")} onClick={onCancel}>
          {t("cancel")}
        </button>
      </Row>
    </form>
  );
}
