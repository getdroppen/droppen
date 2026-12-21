/*
 * What every collaborator of `CloudAccount` may read of it: who it is, its
 * verified chain and chain clock as they stand now, and how its page is told.
 * Nothing here signs, seals or opens, nor reaches this browser's storage: keys,
 * vaults, the session, the hub API and the notes kept in `localStorage` (the
 * hub session among them) stay with the account. A collaborator that keeps a
 * note gets it bound to that note's key, in its own dependencies.
 */
import type { Bytes, ChainClock, ChainState } from "@/lib/e2e";

/** 32 cryptographically random bytes. */
export const random32 = (): Bytes => crypto.getRandomValues(new Uint8Array(32));

export interface AccountBasics {
  readonly account: string;
  readonly deviceId: string;
  /** The verified chain, `null` before there is one: read through on every use, as the account replaces it. */
  readonly state: ChainState | null;
  /** The chain clock (when this device first saw each entry): read through on every use, as the account replaces it. */
  readonly clock: ChainClock;
  /** Tell the page the account changed. */
  readonly emit: () => void;
  /** Whether the account stopped on this page (`CloudAccount.stopSession`): nothing more is sent or written for it (`gate.ts`). */
  readonly stopped?: boolean;
  /**
   * Whether nothing more is taken from its mailbox (`AccountLife.mail`, which
   * a sign-out stops first, `stopped` with it): mail read already is neither
   * kept nor answered.
   */
  readonly mailStopped?: boolean;
  /**
   * Whether the account goes on, read now: the browser is still in the
   * sign-in it opened into (`AccountLife.current`) — a page that finds it is
   * not stops, and goes to the sign-in page.
   */
  readonly current?: () => Promise<boolean>;
}

/**
 * One note this browser keeps for the account in `localStorage`, bound to its
 * key: a collaborator handed it reaches that note and no other.
 */
export interface AccountNote {
  read(): string | null;
  write(value: string): void;
  forget(): void;
}

/**
 * The basics over the account's own readers. Each value is read through when
 * used, never copied: the account sets its id and device from its constructor
 * and replaces its chain and clock as it syncs.
 */
export function accountBasics(of: {
  account: () => string;
  deviceId: () => string;
  state: () => ChainState | null;
  clock: () => ChainClock;
  emit: () => void;
  life: () => { readonly stopped: boolean; readonly mail: { readonly stopped: boolean }; current(): Promise<boolean> };
}): AccountBasics {
  return Object.freeze({
    get account() {
      return of.account();
    },
    get deviceId() {
      return of.deviceId();
    },
    get state() {
      return of.state();
    },
    get clock() {
      return of.clock();
    },
    get stopped() {
      return of.life().stopped;
    },
    get mailStopped() {
      return of.life().mail.stopped;
    },
    current: () => of.life().current(),
    emit: of.emit,
  });
}
