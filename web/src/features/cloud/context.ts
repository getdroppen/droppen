/*
 * The hooks the cloud screens read the page's cloud state with: the hub
 * link's state and presence, a machine's channel and copy (whether a
 * view shows the copy is `features/machines/copy-mode.ts`, which every mode
 * reads), and how far that copy has caught up from the hub. What there is to
 * read — the account, the link, every machine's channel and copy — is
 * droppen.app's shell (`hub-shell.ts`, `hubShell()`), `null` in local mode,
 * which is how the cloud components render nothing there.
 */
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { type AgentKeyState, agentKeyState, onAgentKeyState } from "@/lib/hub/deliver";
import type { CloudAccount } from "@/lib/hub/account";
import { accountClockSkew, type ClockSkewInfo, onAccountClockSkew } from "@/lib/hub/clock-skew";
import type { HubLink, LinkState, PresenceState } from "@/lib/hub/link";
import type { ConnectStep, MachineChannel, MachineStatus } from "@/lib/hub/machine";
import type { MachineMirror } from "@/lib/hub/mirror";
import type { RelayPool } from "@/lib/hub/relays";
import { isCatchingUp, NO_PROGRESS, sameProgress, type StreamProgress } from "@/lib/hub/streams";
import type { MachineKey } from "@/lib/machines/key";
import { hubOnly, onHubOnly } from "@/lib/transport/p2p";
import { hubShell } from "@/features/machines/shells";

/** `machine`'s offline copy, when droppen.app has it open and this device holds a key for it. */
export function mirrorFor(machine: MachineKey): MachineMirror | null {
  return hubShell()?.machine(machine)?.mirror ?? null;
}

/** The copies droppen.app's shell holds, as a lookup that is a new one when the shell is another (an effect that reads it re-runs). */
export function useShellCopies(): (machine: MachineKey) => MachineMirror | null {
  const shell = hubShell();
  return useMemo(() => (machine: MachineKey) => shell?.machine(machine)?.mirror ?? null, [shell]);
}

const noopUnsubscribe = () => undefined;
const returnFalse = () => false;
const returnZero = () => 0;
const returnNull = () => null;
const returnUndefined = () => undefined;
const returnNoProgress = () => NO_PROGRESS;

export function usePresence(link: HubLink | null | undefined, machine: string | null | undefined): PresenceState | null {
  const subscribe = useCallback(
    (notify: () => void) => (link ? link.onPresence(notify) : noopUnsubscribe),
    [link],
  );
  const getSnapshot = useCallback(
    () => (link && machine ? (link.presence.get(machine)?.state ?? null) : null),
    [link, machine],
  );
  return useSyncExternalStore(subscribe, getSnapshot);
}

/**
 * A machine's presence as this page can tell (relay-and-plans §2.9): online
 * when the hub says so, or when a relay this page is connected to has it
 * signed in — so a hub restart does not flip the machine to its offline copy.
 */
export function useMachinePresence(link: HubLink | null | undefined, relays: RelayPool | null | undefined, machine: string | null | undefined): PresenceState | null {
  const hub = usePresence(link, machine);
  const subscribe = useCallback(
    (notify: () => void) => (relays ? relays.onChange(notify) : noopUnsubscribe),
    [relays],
  );
  const getSnapshot = useCallback(
    () => (relays && machine ? relays.online(machine) : false),
    [relays, machine],
  );
  const onRelay = useSyncExternalStore(subscribe, getSnapshot, returnFalse);
  return onRelay ? "online" : hub;
}

/** Re-render when the relay pool changes (its list, round trips, connections, the manual choice). */
export function useRelayPool(relays: RelayPool | null | undefined): number {
  const subscribe = useCallback(
    (notify: () => void) => (relays ? relays.onChange(notify) : noopUnsubscribe),
    [relays],
  );
  const getSnapshot = useCallback(() => relays?.version ?? 0, [relays]);
  return useSyncExternalStore(subscribe, getSnapshot, returnZero);
}

let version = 0;
const getPresenceVersion = () => version;

export function usePresenceVersion(link: HubLink | null | undefined): number {
  const subscribe = useCallback(
    (notify: () => void) => {
      if (!link) return noopUnsubscribe;
      return link.onPresence(() => {
        version++;
        notify();
      });
    },
    [link],
  );
  return useSyncExternalStore(subscribe, getPresenceVersion, getPresenceVersion);
}

export function useLinkState(link: HubLink | null | undefined): LinkState {
  const subscribe = useCallback(
    (notify: () => void) => (link ? link.onState(notify) : noopUnsubscribe),
    [link],
  );
  const getSnapshot = useCallback((): LinkState => link?.state ?? "closed", [link]);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** Latest `clock_skew` refusal on the hub link (`null` when signed in or not refused for clock skew). */
export function useHubClockSkew(link: HubLink | null | undefined): ClockSkewInfo | null {
  const subscribe = useCallback(
    (notify: () => void) => (link ? link.onClockSkew(notify) : noopUnsubscribe),
    [link],
  );
  const getSnapshot = useCallback(() => link?.clockSkew ?? null, [link]);
  return useSyncExternalStore(subscribe, getSnapshot, returnNull);
}

/** Whether the hub link was last refused with `error.code === "too_many_connections"`. */
export function useHubTooManyConnections(link: HubLink | null | undefined): boolean {
  const subscribe = useCallback(
    (notify: () => void) => (typeof link?.onTooManyConnections === "function" ? link.onTooManyConnections(notify) : noopUnsubscribe),
    [link],
  );
  const getSnapshot = useCallback(() => link?.tooManyConnections ?? false, [link]);
  return useSyncExternalStore(subscribe, getSnapshot, returnFalse);
}

/** Latest HTTP `clock_skew` refusal observed on `account`'s session renewals (`null` when clear). */
export function useAccountClockSkew(account: string | null | undefined): ClockSkewInfo | null {
  const getSnapshot = useCallback(() => (account ? accountClockSkew(account) : null), [account]);
  return useSyncExternalStore(onAccountClockSkew, getSnapshot, returnNull);
}

export function useChannelStatus(channel: MachineChannel | null | undefined): MachineStatus {
  const subscribe = useCallback(
    (notify: () => void) => (channel ? channel.onStatus(notify) : noopUnsubscribe),
    [channel],
  );
  const getSnapshot = useCallback((): MachineStatus => channel?.status ?? "idle", [channel]);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** What the channel being opened waits on now (`MachineChannel.step`). */
export function useChannelStep(channel: MachineChannel | null | undefined): ConnectStep | null {
  const subscribe = useCallback(
    (notify: () => void) => (channel ? channel.onStep(notify) : noopUnsubscribe),
    [channel],
  );
  const getSnapshot = useCallback(() => channel?.step ?? null, [channel]);
  return useSyncExternalStore(subscribe, getSnapshot, returnNull);
}

/**
 * When the next try is due (ms) while the hub link (`HubLink.retryAt`) or a
 * machine's channel (`ModeController.retryAt`) waits out a backoff; `null`
 * otherwise. It changes when a backoff starts or ends, not as it runs down.
 */
export function useRetryAt(source: { readonly retryAt: number | null; onRetry(fn: () => void): () => void } | null | undefined): number | null {
  const subscribe = useCallback(
    (notify: () => void) => (source ? source.onRetry(notify) : noopUnsubscribe),
    [source],
  );
  const getSnapshot = useCallback(() => source?.retryAt ?? null, [source]);
  return useSyncExternalStore(subscribe, getSnapshot, returnNull);
}

/** This device's "hub only" setting (no direct paths). */
export function useHubOnly(): boolean {
  return useSyncExternalStore(onHubOnly, hubOnly, returnFalse);
}

export interface CopyView {
  /** The device copy has been read. */
  loaded: boolean;
  hasCopy: boolean;
  /** How current it is (the newest machine-signed head of the index), ms. */
  freshestMs: number | null;
}

const NO_COPY: CopyView = { loaded: false, hasCopy: false, freshestMs: null };
const copyViews = new WeakMap<MachineMirror, CopyView>();

function viewOf(mirror: MachineMirror | null | undefined): CopyView {
  if (!mirror) return NO_COPY;
  const next = { loaded: mirror.loaded, hasCopy: mirror.hasCopy, freshestMs: mirror.freshestMs };
  const held = copyViews.get(mirror);
  if (held && held.loaded === next.loaded && held.hasCopy === next.hasCopy && held.freshestMs === next.freshestMs) return held;
  copyViews.set(mirror, next);
  return next;
}

/** The offline copy's state, for the notice that says how old it is. */
export function useCopyView(mirror: MachineMirror | null | undefined): CopyView {
  const subscribe = useCallback(
    (notify: () => void) => {
      if (!mirror) return noopUnsubscribe;
      let active = true;
      const off = mirror.onChange((change) => {
        if (change.kind === "index") notify();
      });
      if (!mirror.loaded) {
        void mirror.whenLoaded().then(() => {
          if (active) notify();
        });
      }
      return () => {
        active = false;
        off();
      };
    },
    [mirror],
  );
  const getSnapshot = useCallback(() => viewOf(mirror), [mirror]);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** A machine's copy source, as the catch-up is read from it (`HubCopySource` is one: `HubMachine.source`). */
export interface CatchUpSource {
  readonly progress: StreamProgress;
  onProgress(fn: () => void): () => void;
}

const caughtUp = new WeakMap<CatchUpSource, StreamProgress>();

function progressOf(source: CatchUpSource | null | undefined): StreamProgress {
  if (!source) return NO_PROGRESS;
  const next = source.progress;
  const held = caughtUp.get(source);
  if (held && sameProgress(held, next)) return held;
  caughtUp.set(source, next);
  return next;
}

/**
 * How far one machine's copy has caught up from the hub
 * (`StreamClient.progress`): its streams by phase and kind, and the
 * checkpoint pages being fetched. The source is the machine's own
 * (`HubMachine.source`), so the counts are that machine's.
 */
export function useCatchUp(source: CatchUpSource | null | undefined): StreamProgress {
  const subscribe = useCallback(
    (notify: () => void) => (source ? source.onProgress(notify) : noopUnsubscribe),
    [source],
  );
  const getSnapshot = useCallback(() => progressOf(source), [source]);
  return useSyncExternalStore(subscribe, getSnapshot, returnNoProgress);
}

/** Whether anything of the machine's copy is being caught up on (`isCatchingUp`): re-renders only when that flips, not on every page. */
export function useCatchingUp(source: CatchUpSource | null | undefined): boolean {
  const subscribe = useCallback(
    (notify: () => void) => (source ? source.onProgress(notify) : noopUnsubscribe),
    [source],
  );
  const getSnapshot = useCallback(() => (source ? isCatchingUp(source.progress) : false), [source]);
  return useSyncExternalStore(subscribe, getSnapshot, returnFalse);
}

/** What the last check on this page said about `machine`'s agent and its key (`undefined`: not checked). */
export function useAgentKeyState(machine: string | null | undefined): AgentKeyState | undefined {
  const getSnapshot = useCallback(
    () => (machine ? agentKeyState(machine) : undefined),
    [machine],
  );
  return useSyncExternalStore(onAgentKeyState, getSnapshot, returnUndefined);
}

const versions = new WeakMap<CloudAccount, number>();

/** Re-render when the account's chain or keys change. */
export function useAccountVersion(account: CloudAccount | null | undefined): number {
  const subscribe = useCallback(
    (notify: () => void) =>
      account
        ? account.onChange(() => {
            versions.set(account, (versions.get(account) ?? 0) + 1);
            notify();
          })
        : noopUnsubscribe,
    [account],
  );
  const getSnapshot = useCallback(
    () => (account ? (versions.get(account) ?? 0) : 0),
    [account],
  );
  return useSyncExternalStore(subscribe, getSnapshot, returnZero);
}
