/*
 * Signing in with a link sent by e-mail (docs/hub-api/http.md "A link sent by
 * e-mail"), for a person who forgot the password and has no passkey at hand:
 * whether this hub sends such links ({@link askEmailSignIn}), its three calls,
 * what a refusal means for the person ({@link linkTrouble}), and who the
 * browser that opens a link is signed in as already ({@link signedInHere}).
 * The pages: `features/cloud/email-sign-in.tsx` (asking for a link) and
 * `features/cloud/sign-in-link.tsx` (opening one).
 *
 * A link only signs in: like a password, it gives a login session, which
 * registers this browser and reads nothing. Nor does it change a password.
 */
import { useCallback, useEffect, useSyncExternalStore } from "react";
import type { components } from "@/api/hub-schema";
import { tokenIn } from "@/lib/sign-in-link-boot";
import type { CloudAccount } from "./account";
import { AccountError } from "./account/errors";
import { authErrorKind, type HubApi, HubApiError, type HubSession, hubErrorKind, isNetworkError, type SignedIn } from "./api";
import { num, signedIn, str } from "./api-views";
import { hubHttpOrigin } from "./config";
import { HUB_HOSTS_PATH } from "./hosts";

type Schemas = components["schemas"];
type Api = Pick<HubApi, "typed" | "client">;

// ------------------------------------------------------------ whether the hub sends links

/** How long the sign-in page waits to hear whether the hub sends links; past it, it offers none. */
const ASK_WAIT_MS = 5_000;

/**
 * Whether the hub this page signs in to sends sign-in links: `email_sign_in`
 * in its `GET /.well-known/droppen-hub`, `true` and nothing else. Any other
 * answer, or none — an older hub, one that sends no mail, one that turned
 * links off — is no.
 *
 * Asked of the hub itself, not of this page's own host (`hosts.ts`): where
 * the app is served as static files, that one has the build's document, which
 * says where the hosts are and knows nothing of the hub's switches.
 */
export async function askEmailSignIn(fetchFn: typeof fetch = globalThis.fetch, waitMs = ASK_WAIT_MS): Promise<boolean> {
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), waitMs);
  try {
    const res = await fetchFn(`${hubHttpOrigin() ?? ""}${HUB_HOSTS_PATH}`, { credentials: "omit", cache: "no-store", headers: { accept: "application/json" }, signal: abort.signal });
    if (!res.ok) return false;
    return ((await res.json()) as { email_sign_in?: unknown } | null)?.email_sign_in === true;
  } catch {
    return false;
  } finally {
    clearTimeout(timer);
  }
}

let sends = false;
const listeners = new Set<() => void>();

function setSends(on: boolean): void {
  if (sends === on) return;
  sends = on;
  for (const fn of [...listeners]) fn();
}

const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => void listeners.delete(fn);
};

/**
 * Whether to offer a sign-in link, asked each time a page that would offer
 * one opens, `false` until the hub said so: the page is drawn without
 * waiting. What it said last on this page stands until it says otherwise.
 * `turnOff`: the hub just said it sends none.
 */
export function useEmailSignIn(ask = true): { on: boolean; turnOff: () => void } {
  useEffect(() => {
    if (!ask) return;
    let live = true;
    void askEmailSignIn().then((on) => live && setSends(on));
    return () => {
      live = false;
    };
  }, [ask]);
  const on = useSyncExternalStore(
    subscribe,
    () => sends,
    () => false,
  );
  return { on, turnOff: useCallback(() => setSends(false), []) };
}

// ------------------------------------------------------------ the three calls

/** What a link's token starts as, up to its end: as the hub makes it (`v1.<link>.<issued_ms>.<tag>`). */
const LINK_START = /^v1\.[\x21-\x2d\x2f-\x7e]{1,64}\.\d{1,20}\.[A-Za-z0-9_-]+/;
/** The longest token a link has. */
const TOKEN_MAX = 200;

const invalid = () => new HubApiError(404, "sign_in_link_invalid", "not a sign-in link");

/** `token` if it may be a link's; else refused here as the hub would, which is not asked. */
function mayBeLink(token: string): string {
  if (token.length > TOKEN_MAX || LINK_START.exec(token)?.[0] !== token) throw invalid();
  return token;
}

/**
 * The token of a link pasted into the page (`null`: there is none in it).
 * Only what follows a `#` is read: where the link leads does not matter,
 * the hub this page is signing in to says whether the token is any good. It
 * may come with the mail's text round it, which may have a `#` of its own,
 * and with what the text or the mail program put right behind it (`>`, `.`,
 * `)`, `。`): the token ends where no more of it can follow.
 */
export function pastedLinkToken(text: string): string | null {
  for (const [, fragment] of text.matchAll(/#([^\s#]+)/g)) {
    const token = LINK_START.exec(tokenIn(fragment!) ?? "")?.[0];
    if (token && token.length <= TOKEN_MAX) return token;
  }
  return null;
}

/**
 * Ask for a link to be sent to `email`. The hub's answer is the same whether
 * or not an account has the address, and says nothing of it; so neither does
 * this one.
 */
export async function askForLink(api: Api, email: string): Promise<void> {
  const body: Schemas["AskForLink"] = { email };
  await api.typed<Schemas["LinkAsked"]>((headers) => api.client.POST("/v1/login/email", { body, headers }));
}

/** The longest an e-mail address is. */
const ADDRESS_MAX = 254;
/** Two parts and one `@`, in any script, with nothing in them that is drawn as a gap or not at all, breaks the line or turns the text's direction. */
const ADDRESS = /^[^@\s\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}]+@[^@\s\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}]+$/u;

/**
 * `value` if it can be an e-mail address, else `null`. The pages show it as
 * whose account this is, which the person says yes to: words, or a page full
 * of them, are no answer to that. It says nothing of whether the address is
 * the true one: only the hub knows.
 */
function addressIn(value: string | null): string | null {
  return value !== null && value.length <= ADDRESS_MAX && ADDRESS.test(value) ? value : null;
}

/** Whose account `token`'s link signs in to, and how much longer it works. Spends nothing. */
export async function lookAtLink(api: Api, token: string): Promise<{ email: string; expiresInMs: number }> {
  const body: Schemas["LinkToken"] = { token: mayBeLink(token) };
  const r = await api.typed<Schemas["LinkOf"]>((headers) => api.client.POST("/v1/login/email/look", { body, headers }));
  const email = addressIn(str(r?.email));
  const expiresInMs = num(r?.expires_in_ms);
  // Whose account it is, is what the person says yes to: no answer to that, no sign-in.
  if (email === null || expiresInMs === null) throw new HubApiError(502, "bad_sign_in_link", "the hub's answer does not say whose link it is");
  if (expiresInMs <= 0) throw invalid();
  return { email, expiresInMs };
}

/**
 * Use the link, once: a login session, good for registering one device. The
 * hub gives no known-client token with it (nobody proved the password), and
 * the one this browser keeps for the address stays as it is.
 */
export async function redeemLink(api: Api, token: string): Promise<SignedIn> {
  const body: Schemas["LinkToken"] = { token: mayBeLink(token) };
  return signedIn(await api.typed<Schemas["SignedIn"]>((headers) => api.client.POST("/v1/login/email/redeem", { body, headers })));
}

/** End the login session a link gave, which nobody goes on with: best effort, it ends by itself soon after. */
export function giveBack(api: Pick<HubApi, "logout">, session: HubSession): void {
  void api.logout(session.token).catch(() => undefined);
}

// ------------------------------------------------------------ what a refusal means

export type LinkTrouble =
  /** The link does not work (any more). The hub does not say which of the reasons it is. */
  | { kind: "invalid" }
  /** The link registered its one device already. */
  | { kind: "used" }
  /** The hub sends no links (now). */
  | { kind: "off" }
  /** A human check, which this page does not draw. */
  | { kind: "human" }
  | { kind: "rate"; retryAfterMs: number | null }
  /** Not taken as an e-mail address. */
  | { kind: "address" }
  /** The hub was not reached, or is unwell: worth trying again. */
  | { kind: "offline" }
  | { kind: "unavailable" }
  | { kind: "other"; error: unknown };

/** What the hub's refusal of one of the calls above — or of registering a device with the session a link gave — means for the person. */
export function linkTrouble(error: unknown): LinkTrouble {
  if (isNetworkError(error)) return { kind: "offline" };
  if (!(error instanceof HubApiError)) return { kind: "other", error };
  if (error.status === 404) return { kind: error.code === "sign_in_link_invalid" ? "invalid" : "off" };
  const kind = hubErrorKind(error);
  if (kind === "signInLinkUsed") return { kind: "used" };
  if (kind === "emailSignInOff") return { kind: "off" };
  const auth = authErrorKind(error);
  if (auth === "turnstileRequired" || auth === "turnstileRetry" || auth === "turnstileFailed") return { kind: "human" };
  if (auth === "rate") return { kind: "rate", retryAfterMs: error.retryAfterMs ?? null };
  if (error.status === 400) return { kind: "address" };
  if (kind === "unavailable") return { kind: "unavailable" };
  return { kind: "other", error };
}

// ------------------------------------------------------------ who is signed in here already

/** Who the browser that opens a link is signed in as. */
export type SignedInHere =
  | { kind: "nobody" }
  /** In `email`'s account. `waiting`: signed in, and not let into the account yet. */
  | { kind: "in"; email: string; waiting: boolean; account: CloudAccount }
  /** Signed in, in a state the app has a page of its own for (removed, its keys unreadable, …). */
  | { kind: "app" };

/** Whether opening a kept sign-in failed because that sign-in is over: opening it again fails the same. */
export function signInOver(error: unknown): boolean {
  if (error instanceof AccountError) return error.kind === "refused";
  return error instanceof HubApiError && error.status === 401 && hubErrorKind(error) !== "clockSkew";
}

/**
 * Who `kept`, the session this browser kept, is signed in as. It is opened as
 * the app would open it (`open`), which registers nothing, and asked for its
 * own address; the account it hands back is stopped. Rejects while the hub
 * cannot be asked, or does not say: that is no answer.
 */
export async function signedInHere(kept: HubSession | null, open: (session: HubSession) => Promise<CloudAccount>): Promise<SignedInHere> {
  if (!kept) return { kind: "nobody" };
  let account: CloudAccount;
  try {
    account = await open(kept);
  } catch (error) {
    if (signInOver(error)) return { kind: "nobody" };
    const kind = hubErrorKind(error);
    if (isNetworkError(error) || kind === "unavailable" || kind === "rate") throw error;
    return { kind: "app" };
  }
  try {
    // Refused before it was ever let in: that sign-in holds nothing, and a new one takes its place.
    if (account.refusal && account.refusal !== "deleted" && (account.chain ? account.standing === "absent" : !account.pinned)) return { kind: "nobody" };
    if (account.refusal || account.forked !== null || account.standing === "removed") return { kind: "app" };
    const email = addressIn((await account.api.me(account.session.token)).email.address);
    if (email === null) throw new HubApiError(502, "bad_me", "the hub's answer does not say whose account this is");
    return { kind: "in", email, waiting: account.chain !== null && account.standing !== "active", account };
  } finally {
    account.stopSession();
  }
}

/** Whether two addresses, both as the hub gave them, are one account's. */
export function sameAddress(a: string, b: string): boolean {
  return a.trim().toLowerCase() === b.trim().toLowerCase();
}
