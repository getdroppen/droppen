import { type FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import type { CloudAccount } from "@/lib/hub/account";
import { PASSWORD_MIN_CHARS, type Proof, type SignInMethods } from "@/lib/hub/api";
import { useEmailSignIn } from "@/lib/hub/email-sign-in";
import { pageCredentials, passkeyCancelled, passkeyReauth } from "@/lib/hub/passkey";
import { openAddBrowser } from "./devices-nav";
import { isPhone } from "./is-phone";
import { danger, ErrorLine, errorText, field, Fold, Note, primary, quiet, secondary } from "./ui";

/*
 * The account's password on its settings page (`account-settings.tsx`): the
 * form that sets or changes it, the one that removes it, and the proof that
 * it is still the person, which the passkey rows and the deletion ask too.
 */

/** Ask one of the account's passkeys to prove it is still the person (a gesture). */
async function passkeyProof(account: CloudAccount, token: string): Promise<Proof> {
  const credentials = pageCredentials();
  if (!credentials) throw new Error("no passkeys in this browser");
  return { passkey: await passkeyReauth(account.api, { credentials }, { token }) };
}

/**
 * How a form proves it is still the person, as the hub asks before a way to
 * sign in is added or taken away: one of the account's passkeys (asked for
 * as the form is sent; the default where there is one and this browser can
 * use it), or the current password typed here (where there is one). `fields`
 * goes in the form; `ready` says whether it can be sent; `get` makes the proof.
 */
export function useProof(account: CloudAccount, token: string, methods: SignInMethods, webauthn: boolean) {
  const { t } = useTranslation();
  const canPasskey = webauthn && methods.passkeys.length > 0;
  const [withPasskey, setWithPasskey] = useState(canPasskey || !methods.password);
  const [current, setCurrent] = useState("");
  const ready = withPasskey ? canPasskey : methods.password && current.length > 0;
  const fields = (
    <>
      {!withPasskey && methods.password && (
        <label className="flex flex-col gap-1.5">
          <span className="text-2xs text-muted">{t("current password")}</span>
          <input type="password" autoComplete="current-password" className={field} value={current} onChange={(e) => setCurrent(e.target.value)} />
        </label>
      )}
      {withPasskey && canPasskey && <p className="text-xs leading-5 text-muted">{t("First, one of your passkeys checks it is you.")}</p>}
      {methods.password && canPasskey && (
        <button type="button" className={cn(quiet, "h-7 self-start px-2 text-2xs")} onClick={() => setWithPasskey(!withPasskey)}>
          {withPasskey ? t("use the current password instead") : t("use a passkey instead")}
        </button>
      )}
    </>
  );
  const get = (): Promise<Proof> => (withPasskey ? passkeyProof(account, token) : Promise.resolve({ currentPassword: current }));
  return { fields, ready, withPasskey, get };
}

/**
 * Before the password is set, changed or removed while devices wait to be
 * added (`waiting`, their ids): the hub signs those out with it, and each
 * has to sign in again. The way to add them first, which keeps them.
 */
function WaitingSignedOut({ waiting }: { waiting: readonly string[] }) {
  const { t } = useTranslation();
  const newest = waiting.at(-1);
  if (newest === undefined) return null;
  return (
    <div data-testid="password-waiting" data-signal="warn" className="flex flex-col items-start gap-2 border-l-2 border-warn pl-3">
      <p className="text-xs leading-5 text-fg [overflow-wrap:anywhere]">
        {t("Devices still waiting to be added ({{devices}}) are signed out when the password is set, changed or removed. Add them first, or sign in on them again afterwards.", { devices: waiting.join(", ") })}
      </p>
      <button type="button" data-testid="password-waiting-add" className={cn(secondary, "h-7 px-3 text-xs pointer-coarse:h-9")} onClick={() => openAddBrowser({ mode: "code", device: newest })}>
        {t("add a browser or phone")}
      </button>
    </div>
  );
}

/**
 * Set or change the password, once it is proved still the person: the
 * current password, or one of the account's passkeys. Setting the first one
 * (an account made with a passkey): a passkey, asked for as the form is sent.
 */
export function PasswordForm({
  account,
  token,
  methods,
  webauthn,
  waiting = [],
  forDevice,
  onDone,
  onCancel,
}: {
  account: CloudAccount;
  token: string;
  methods: SignInMethods;
  webauthn: boolean;
  /** The devices signed in and not added yet, oldest first: this signs them out. */
  waiting?: readonly string[];
  /** Set for another device to sign in with: said what it is for, and what comes next. */
  forDevice: boolean;
  onDone: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const proof = useProof(account, token, methods, webauthn);
  // Signed in with a link and no idea of the password: only a person with no passkey is stuck here, and only where links are sent do they come.
  const mayBeStuck = methods.password && methods.passkeys.length === 0;
  const { on: sendsLinks } = useEmailSignIn(mayBeStuck);
  const [next, setNext] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const short = [...next].length < PASSWORD_MIN_CHARS;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    if (short) return setError(t("a password needs at least {{n}} characters", { n: PASSWORD_MIN_CHARS }));
    setBusy(true);
    setError(null);
    try {
      await account.api.setPassword(token, next, await proof.get());
      onDone();
    } catch (err) {
      setError(passkeyCancelled(err) ? t("no passkey was used") : errorText(err));
      setBusy(false);
    }
  };
  return (
    <form data-testid="password-form" className="flex max-w-xl flex-col gap-3 px-6 pb-4 max-md:px-4" onSubmit={(e) => void submit(e)}>
      {forDevice && (
        <p data-testid="password-for-device" className="text-xs leading-5 text-fg">
          {isPhone()
            ? t("Choose a password to sign in with on your other device. Next, this page helps you add that device.")
            : t("Choose a password to sign in with on your phone. Next, this page helps you add the phone.")}
        </p>
      )}
      <WaitingSignedOut waiting={waiting} />
      {proof.fields}
      {mayBeStuck && sendsLinks && (
        <Fold question={t("Don't know it?")} testId="password-unknown">
          {t("Droppen cannot change it yet without the current password or one of your passkeys, and adding a passkey asks for the same. You can keep signing in with a link sent to your e-mail.")}
        </Fold>
      )}
      <label className="flex flex-col gap-1.5">
        <span className="text-2xs text-muted">{methods.password ? t("new password") : t("password")}</span>
        <input type="password" autoComplete="new-password" className={field} value={next} onChange={(e) => setNext(e.target.value)} autoFocus={forDevice} />
      </label>
      {!methods.password && <p className="text-2xs leading-4 text-faint">{t("At least 10 characters. Your password signs you in; it cannot decrypt anything.")}</p>}
      <div className="flex flex-wrap gap-2">
        <button type="submit" data-variant="primary" className={primary} disabled={busy || next.length === 0 || !proof.ready}>
          {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
          {proof.withPasskey ? t("check with a passkey and save") : t("save")}
        </button>
        <button type="button" className={quiet} onClick={onCancel}>
          {t("cancel")}
        </button>
      </div>
      <ErrorLine message={error} />
    </form>
  );
}

/** Remove the password: the account then signs in with its passkeys only. A passkey (or the password itself) proves it is the person. */
export function RemovePassword({ account, token, methods, webauthn, waiting = [], onDone, onCancel }: { account: CloudAccount; token: string; methods: SignInMethods; webauthn: boolean; waiting?: readonly string[]; onDone: () => void; onCancel: () => void }) {
  const { t } = useTranslation();
  const proof = useProof(account, token, methods, webauthn);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = async () => {
    setBusy(true);
    setError(null);
    try {
      await account.api.deletePassword(token, await proof.get());
      onDone();
    } catch (err) {
      setError(passkeyCancelled(err) ? t("no passkey was used") : errorText(err));
      setBusy(false);
    }
  };
  return (
    <div className="px-6 pb-4 max-md:px-4">
      <Note tone="warn" className="max-w-xl">
        <p className="text-xs leading-5 text-muted">{t("Without a password this account signs in with its passkeys only.")}</p>
        <WaitingSignedOut waiting={waiting} />
        {proof.fields}
        <div className="flex flex-wrap gap-2">
          <button type="button" className={cn(danger, "h-7 px-3 text-xs pointer-coarse:h-9")} disabled={busy || !proof.ready} onClick={() => void go()}>
            {busy && <CircleNotchIcon className="size-3 animate-spin" />}
            {t("remove the password")}
          </button>
          <button type="button" className={cn(quiet, "h-7 pointer-coarse:h-9")} onClick={onCancel}>
            {t("cancel")}
          </button>
        </div>
        <ErrorLine message={error} />
      </Note>
    </div>
  );
}
