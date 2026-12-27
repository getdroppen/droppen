/*
 * Join codes at the hub (docs/hub-api/http.md "Join codes"): the five calls,
 * and whether this hub takes them at all. What a code is, `lib/e2e/join-code.ts`;
 * the device that shows one, `join-offer.ts`; the phone that opens it,
 * `join-phone.ts`.
 *
 * A hub from before them answers `404 not_found` to every one, and one that
 * switched them off `403 join_codes_off`: either way a phone gets in as it
 * did before, by signing in and an 8-digit code. The pages offer the one that
 * works, so they ask first ({@link askJoinCodes}): with a token that is none,
 * which a hub that takes codes refuses (`400 bad_request`). No code is made
 * or used up. Signed in, the question costs nothing else either; signed out it
 * counts as a look, of which a network has 30 in 10 minutes — asked only as
 * the part of the page that offers a code is opened, and not again for
 * {@link ASK_AGAIN_MS}.
 */
import { useEffect, useSyncExternalStore } from "react";
import type { components } from "@/api/hub-schema";
import { type HubApi, HubApiError, hubErrorKind, type Proof, type SignedIn } from "./api";
import { num, reauthBody, signedIn } from "./api-views";

/** What a code's life at the hub looks like from the device that made it (`GET /v1/join-codes/{id}`). */
export type JoinCodeStanding = "waiting" | "redeemed" | "registered" | "rejected" | "void" | "expired";
const STANDINGS: readonly string[] = ["waiting", "redeemed", "registered", "rejected", "void", "expired"] satisfies JoinCodeStanding[];

export interface JoinCodeStatus {
  state: JoinCodeStanding;
  /** The device that registered with it. */
  device: string | null;
  /** While `waiting`: how much longer it may be used. */
  expiresInMs: number | null;
}

type Api = Pick<HubApi, "typed" | "client">;

const inMs = (v: unknown): number => {
  const ms = num(v);
  if (ms === null || ms < 0) throw new HubApiError(502, "bad_join_code", "the hub's answer does not say how long the code works");
  return ms;
};

/** Make a code for `token` ({@link joinToken}), as a full device; `403 reauth_required` without `proof` where one is due (the same token may be sent again with it). */
export async function makeJoinCode(api: Api, session: string, token: string, proof?: Proof): Promise<{ id: string; expiresInMs: number }> {
  const body: components["schemas"]["NewJoinCode"] = { token, ...(proof ? reauthBody(proof) : {}) };
  const r = await api.typed<components["schemas"]["JoinCodeMade"]>((headers) => api.client.POST("/v1/join-codes", { body, headers }), { token: session });
  if (typeof r?.id !== "string") throw new HubApiError(502, "bad_join_code", "the hub's answer names no code");
  return { id: r.id, expiresInMs: inMs(r.expires_in_ms) };
}

/** Whose account the code is for, and how much longer it works. No sign-in; the code is not used up, but the look counts towards the network's limit. */
export async function lookAtJoinCode(api: Api, token: string): Promise<{ email: string; expiresInMs: number }> {
  const r = await api.typed<components["schemas"]["JoinCodeOf"]>((headers) => api.client.POST("/v1/join-codes/look", { body: { token }, headers }));
  // Said to the person before they join: without it there is nothing to say yes to.
  if (typeof r?.email !== "string" || !r.email) throw new HubApiError(502, "bad_join_code", "the hub's answer does not say whose code it is");
  return { email: r.email, expiresInMs: inMs(r.expires_in_ms) };
}

/** Use the code, once: a login session good for registering one device. */
export async function redeemJoinCode(api: Api, token: string): Promise<SignedIn> {
  return signedIn(await api.typed<components["schemas"]["SignedIn"]>((headers) => api.client.POST("/v1/join-codes/redeem", { body: { token }, headers })));
}

/** Where the code stands (the device that made it). */
export async function joinCodeStatus(api: Api, session: string, id: string): Promise<JoinCodeStatus> {
  const r = await api.typed<components["schemas"]["JoinCodeStatus"]>((headers) => api.client.GET("/v1/join-codes/{id}", { params: { path: { id } }, headers }), { token: session });
  if (!STANDINGS.includes(r?.state)) throw new HubApiError(502, "bad_join_code", "the hub's answer does not say where the code stands");
  return { state: r.state as JoinCodeStanding, device: r.device ?? null, expiresInMs: num(r.expires_in_ms) };
}

/** "Not mine": the code, the session it gave and the device that registered with it, all at once. 409 `in_chain`: that device is in the account already. */
export async function rejectJoinCode(api: Api, session: string, id: string): Promise<void> {
  await api.typed<unknown>((headers) => api.client.DELETE("/v1/join-codes/{id}", { params: { path: { id } }, headers }), { token: session });
}

/** Whether `error`, the hub's answer to one of the calls that make, look at or use a code, says it takes none: switched off, or from before them. */
export function joinCodesOff(error: unknown): boolean {
  return error instanceof HubApiError && (hubErrorKind(error) === "joinCodesOff" || (error.status === 404 && error.code !== "join_code_invalid"));
}

/** Whether this hub takes join codes: `null`, not known (it did not answer, or was not asked). */
export type JoinCodesOn = boolean | null;

/** What the hub said, by who asked (an account's id; "" for a page nobody is signed in on). In this page's memory only. */
const said = new Map<string, { on: JoinCodesOn; atMs: number; asking: Promise<void> | null }>();
const listeners = new Set<() => void>();
/** How long an answer — or that there was none — stands before the hub is asked again. */
export const ASK_AGAIN_MS = 5 * 60_000;

const tell = () => {
  for (const fn of [...listeners]) fn();
};

/** What {@link askJoinCodes} brought (`undefined`: still asking, or never asked). */
export function joinCodesOn(who: string): JoinCodesOn | undefined {
  const had = said.get(who);
  return had && !had.asking ? had.on : undefined;
}

/** The hub just said, by a code made or refused, whether it takes them: so for every part of the page from now on. */
export function noteJoinCodes(who: string, on: boolean, now = Date.now()): void {
  said.set(who, { on, atMs: now, asking: null });
  tell();
}

/**
 * Ask the hub once whether it takes join codes, on behalf of `who`:
 * signed in (`session`) with the call that makes one, else with the one that
 * looks at one. Asked at most every {@link ASK_AGAIN_MS}, answered or not.
 */
export function askJoinCodes(api: Api, who: string, session: string | null, now = Date.now()): Promise<void> {
  const had = said.get(who);
  if (had?.asking) return had.asking;
  if (had && now - had.atMs < ASK_AGAIN_MS) return Promise.resolve();
  const asking = (session === null ? lookAtJoinCode(api, "") : makeJoinCode(api, session, "")).then(
    () => true,
    (error: unknown): JoinCodesOn => {
      if (joinCodesOff(error)) return false;
      // Refused for what it was sent, or for how often it is asked: it takes them.
      if (error instanceof HubApiError && (error.status === 400 || error.status === 429 || (error.status === 403 && error.code === "email_unverified"))) return true;
      if (error instanceof HubApiError && error.status === 403) return false;
      return null;
    },
  );
  const done = asking.then((on) => {
    said.set(who, { on, atMs: now, asking: null });
    tell();
  });
  said.set(who, { on: null, atMs: now, asking: done });
  return done;
}

/** Forget what the hub said (tests). */
export function forgetJoinCodesAnswer(): void {
  said.clear();
  tell();
}

const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
};

/**
 * Whether the hub takes join codes, asked as the part of the page that offers
 * one is first drawn (`ask`): `undefined` until it answered, `null` when it did not.
 */
export function useJoinCodes(api: Api, who: string, session: string | null, ask = true): JoinCodesOn | undefined {
  useEffect(() => {
    if (ask) void askJoinCodes(api, who, session);
  }, [api, who, session, ask]);
  return useSyncExternalStore(subscribe, () => joinCodesOn(who), () => undefined);
}
