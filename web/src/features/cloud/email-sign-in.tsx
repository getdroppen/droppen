import { type FormEvent, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { PrefsControls } from "@/components/prefs-controls";
import { cn } from "@/lib/cn";
import type { CloudAccount } from "@/lib/hub/account";
import type { HubApi, HubSession } from "@/lib/hub/api";
import { askForLink, linkTrouble, pastedLinkToken, signInOver } from "@/lib/hub/email-sign-in";
import { watchSignInElsewhere } from "@/lib/hub/sign-in-elsewhere";
import { isIos, isStandalone } from "@/lib/install";
import { AddressLine, mainButton, plainButton, RATE_WAIT_MS, sideButton, troubleText, useHold, useStepTitle } from "./email-sign-in-parts";
import { Centered, ErrorLine, Field, field, Note, Panel } from "./ui";

/*
 * Asking for a link to sign in with, from "Can't sign in?" on the sign-in
 * page (`auth-screen.tsx`), and "check your e-mail" after it.
 *
 * What this page says is the same whoever's address is typed: the hub answers
 * alike for one that has an account, one that has none and one that never
 * confirmed its address, so the page says "if", and nothing of what came of it.
 *
 * The link opens in a tab of its own (`sign-in-link.tsx`), often of this very
 * browser: this page then says so, and goes on by itself once that tab is in
 * the account (`lib/hub/sign-in-elsewhere.ts`). Where the link cannot open —
 * the mail is on another device, this is a home-screen app or the window a
 * computer's settings opened — it is pasted here instead, and is looked at
 * and asked about like any other before it signs in.
 */

/** After a link was sent, before another may be asked for: the hub sends only so many to one mailbox, and says nothing of one it held back. */
const RESEND_GAP_MS = 60_000;

/** What the page around the sign-in screen does for a link (`cloud-app.tsx`); a screen without it offers none. */
export interface SignInLinks {
  /** Opens the sign-in another tab kept, as the app would: to look whether it is in the account. */
  open: (session: HubSession) => Promise<CloudAccount>;
  /** A link was pasted: its page, in this window. */
  onLink: (token: string) => void;
  /** Go on as whoever this browser is signed in as now. */
  onHere: () => void;
  /** Open on asking for a link. */
  asking?: boolean;
  /** The hub just turned links off: said on the sign-in page. */
  off?: boolean;
  /** This window is the one a computer's settings opened, which that computer closes after a while (`features/link/opener.ts`). */
  popup?: boolean;
}

export function EmailSignInScreen({
  api,
  address,
  links,
  onBack,
  onOff,
}: {
  api: HubApi;
  /** What the sign-in form holds already. */
  address: string;
  links: SignInLinks;
  /** Back to the sign-in form, with the address as it is here. */
  onBack: (address: string) => void;
  onOff: () => void;
}) {
  const { t } = useTranslation();
  const [email, setEmail] = useState(address);
  /** Where the last link went, and whether it was the first. */
  const [sent, setSent] = useState<{ to: string; again: boolean } | null>(null);
  const [writing, setWriting] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { left, hold } = useHold();
  /** The wait is for every address, not only the one just asked for. */
  const [limited, setLimited] = useState(false);
  /** Another tab of this browser signed in meanwhile. */
  const [elsewhere, setElsewhere] = useState(false);
  const sending = useRef(false);
  const latest = useRef(links);
  useEffect(() => {
    latest.current = links;
  });

  const waits = sent !== null;
  useEffect(() => {
    if (!waits) return;
    return watchSignInElsewhere({
      onHeard: setElsewhere,
      isIn: async (session) => {
        const account = await latest.current.open(session).catch((error: unknown) => {
          // Over: no more to ask about it. A new sign-in is heard of.
          if (signInOver(error)) return null;
          throw error;
        });
        if (!account) return false;
        try {
          return account.standing === "active" && !account.refusal && account.forked === null && !(await account.lacksKeys());
        } finally {
          account.stopSession();
        }
      },
      onIn: () => latest.current.onHere(),
    });
  }, [waits]);

  const title = useStepTitle(elsewhere ? "elsewhere" : writing ? "" : "sent");
  const to = email.trim();
  const held = left > 0 && (limited || to.toLowerCase() === sent?.to.toLowerCase());

  const send = async (to: string) => {
    if (sending.current || held || !to) return;
    sending.current = true;
    setBusy(true);
    setError(null);
    try {
      await askForLink(api, to);
      setSent((last) => ({ to, again: last?.to === to }));
      setWriting(false);
      setLimited(false);
      hold(RESEND_GAP_MS);
    } catch (err) {
      const trouble = linkTrouble(err);
      if (trouble.kind === "off") return onOff();
      if (trouble.kind === "rate") {
        setLimited(true);
        hold(trouble.retryAfterMs ?? RATE_WAIT_MS);
      }
      setError(troubleText(trouble));
    } finally {
      sending.current = false;
      setBusy(false);
    }
  };

  if (elsewhere) {
    return (
      <Centered aside={<PrefsControls />}>
        <Panel title={t("you signed in in another tab")} titleRef={title}>
          <p data-testid="link-elsewhere" className="text-xs leading-5 text-muted">
            {t("Go on there. This page follows by itself as soon as this browser is in your account.")}
          </p>
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-t border-border pt-3">
            <span className="text-xs text-muted">{t("Closed that tab?")}</span>
            <button type="button" data-testid="link-elsewhere-here" className={sideButton} onClick={() => links.onHere()}>
              {t("go on here")}
            </button>
          </div>
        </Panel>
      </Centered>
    );
  }

  const back = (
    <button type="button" data-testid="link-back" className={cn(plainButton, "-ml-3")} onClick={() => onBack(email)}>
      {t("back to sign in")}
    </button>
  );
  /** A wait of minutes is a refusal's; the usual one counts its seconds. */
  const minutes = left > 90 ? Math.ceil(left / 60) : null;

  if (writing || !sent) {
    return (
      <Centered aside={<PrefsControls />}>
        <Panel title={t("sign in with a link")}>
          <form
            data-testid="link-ask"
            className="flex flex-col gap-3"
            onSubmit={(event: FormEvent) => {
              event.preventDefault();
              void send(to);
            }}
          >
            <p className="text-xs leading-5 text-muted">{t("Type your account's e-mail address: the link goes there.")}</p>
            <Field label={t("e-mail")}>
              <input data-testid="link-email" type="email" value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="email" autoFocus className={cn(field, "max-md:h-11")} />
            </Field>
            <ErrorLine message={error} />
            <button type="submit" data-testid="link-send" data-variant="primary" disabled={busy || held || !to} className={mainButton}>
              {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
              {!held ? t("send the link") : minutes ? t("send the link in {{n}} min", { n: minutes }) : t("send the link in {{n}} s", { n: left })}
            </button>
          </form>
          <div className="border-t border-border pt-3">{back}</div>
        </Panel>
      </Centered>
    );
  }

  return (
    <Centered aside={<PrefsControls />}>
      <Panel title={t("check your e-mail")} titleRef={title}>
        <div data-testid="link-sent" role="status" className="flex flex-col gap-3">
          <AddressLine address={sent.to} />
          <p className="text-xs leading-5 text-muted">
            {t("If this address has a Droppen account, a link is on its way. It works once, for 15 minutes. Open it on the device you want to sign in on.")}
          </p>
          {sent.again && (
            <p data-signal="ok" className="font-mono text-2xs text-ok">
              {t("sent again")}
            </p>
          )}
        </div>
        {links.popup && (
          <Note tone="warn">
            <p data-testid="link-popup-note" className="text-xs leading-5 text-muted">
              {t("This window closes after 15 minutes. Then start again on the device that opened it: once you have signed in here, you stay signed in.")}
            </p>
          </Note>
        )}
        <p className="text-xs leading-5 text-muted">
          {t("Nothing after a few minutes? Look in the spam folder, and check the address. A link goes only to an address that was confirmed after signing up, and only a few times an hour.")}
        </p>
        <ErrorLine message={error} />
        <div className="flex flex-col items-start gap-1">
          <button type="button" data-testid="link-again" disabled={busy || held} className={sideButton} onClick={() => void send(sent.to)}>
            {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
            {!held ? t("send another link") : minutes ? t("send another link in {{n}} min", { n: minutes }) : t("send another link in {{n}} s", { n: left })}
          </button>
          <p className="text-xs leading-5 text-faint">{t("The one before keeps working.")}</p>
        </div>
        <PasteLink onLink={links.onLink} />
        <div className="flex flex-wrap gap-x-2 border-t border-border pt-3">
          <button
            type="button"
            data-testid="link-other-address"
            className={cn(plainButton, "-ml-3")}
            onClick={() => {
              setError(null);
              setWriting(true);
            }}
          >
            {t("use another address")}
          </button>
          <button type="button" data-testid="link-back" className={plainButton} onClick={() => onBack(email)}>
            {t("back to sign in")}
          </button>
        </div>
      </Panel>
    </Centered>
  );
}

/**
 * The link pasted into this window: only its token is taken, whatever address
 * it is on, and what was pasted is gone from the field as soon as it is read.
 */
function PasteLink({ onLink }: { onLink: (token: string) => void }) {
  const { t } = useTranslation();
  const [value, setValue] = useState("");
  const [bad, setBad] = useState(false);
  // An app on an iPhone's home screen has a storage of its own, and a link in a mail never opens in it.
  const [homeScreen] = useState(() => isIos() && isStandalone());
  return (
    <form
      data-testid="link-paste-form"
      autoComplete="off"
      className="flex flex-col gap-2 border-t border-border pt-3"
      onSubmit={(event: FormEvent) => {
        event.preventDefault();
        const token = pastedLinkToken(value);
        setValue("");
        setBad(token === null);
        if (token !== null) onLink(token);
      }}
    >
      <h2 className="text-xs leading-5 font-medium text-fg">{t("Mail open somewhere else?")}</h2>
      <p className="text-xs leading-5 text-muted">
        {homeScreen
          ? t("The link opens in your browser, not in this app. To sign in here, copy the link and paste it below.")
          : t("Copy the link there and paste it here, to sign in in this window.")}
      </p>
      <Field label={t("link from the e-mail")}>
        <input
          data-testid="link-paste"
          type="text"
          inputMode="url"
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setBad(false);
          }}
          autoComplete="off"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          className={cn(field, "max-md:h-11")}
        />
      </Field>
      <ErrorLine message={bad ? t("That is not the link from the e-mail: copy all of it and paste it again.") : null} />
      <button type="submit" data-testid="link-paste-go" disabled={!value.trim()} className={cn(sideButton, "self-start")}>
        {t("continue")}
      </button>
    </form>
  );
}
