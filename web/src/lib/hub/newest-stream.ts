/*
 * The newest of a machine's index (or status) streams, each followed over the
 * page's `StreamClient` (`streams.ts`).
 */
import { type Bytes, hex, type SignedHead } from "@/lib/e2e";
import type { PageLane } from "./page-queue";
import type { SavedStream, StreamClient, StreamEvents, StreamFold, StreamSubscription } from "./streams";

/** One of a machine's index (or status) streams: its name under one key epoch. */
export interface NamedStream {
  epoch: number;
  stream: Bytes;
}

/** What a {@link NewestStream} says. */
export interface NewestStreamEvents<S> {
  /** The stream shown is another now: a newer epoch's that has something, or — looking — an older one. */
  onSwitch?(to: NamedStream): void;
  /** New state of the stream shown (as {@link StreamEvents.onState}). */
  onState?(at: NamedStream, state: S, change: { reset: boolean; bodies: unknown[]; head: SignedHead; seq: number; freshestMs: number | null; keySeq: number | null }): void;
  /** Every stream looked at has caught up: whether any of them is on the hub. */
  onSynced?(exists: boolean): void;
}

/**
 * Follow the newest of a machine's index (or status) streams
 * (relay-and-plans §5). An agent that names its streams per key epoch keeps
 * these under its newest epoch and moves them on a rotation; one that has not
 * yet (off since, or from before `streams/2`) has them under an older one.
 * So: the newest epoch held is tried first, then older ones while the newer
 * say they have nothing — and every newer name stays followed, so the moment
 * the machine moves (its new name gets something) this switches to it and lets
 * go of the older ones. Starts from the stream `start.at` (newest first), with
 * the copy saved for it.
 */
export class NewestStream<S> {
  private candidates: NamedStream[];
  /** Which candidate is shown. */
  private shown: number;
  private readonly subs = new Map<string, { at: NamedStream; sub: StreamSubscription<S>; synced: boolean; exists: boolean }>();
  private closed = false;
  /** The lane every name's checkpoint pages are fetched in ({@link setLane}). */
  private lane: PageLane = "bg";

  constructor(
    private readonly client: StreamClient,
    private readonly fold: StreamFold<S>,
    candidates: readonly NamedStream[],
    private readonly events: NewestStreamEvents<S>,
    start: { at: number; saved: SavedStream<S> | null } = { at: 0, saved: null },
  ) {
    this.candidates = [...candidates].sort((a, b) => b.epoch - a.epoch);
    this.shown = Math.min(Math.max(start.at, 0), Math.max(this.candidates.length - 1, 0));
    for (let i = 0; i <= this.shown && i < this.candidates.length; i++) this.follow(this.candidates[i]!, i === this.shown ? start.saved : null);
  }

  /** The stream shown now (`null`: no candidate at all). */
  get current(): NamedStream | null {
    return this.candidates[this.shown] ?? null;
  }

  /** How many of the names are subscribed right now: the shown one, and every newer one still watched. */
  get followed(): number {
    return this.subs.size;
  }

  /** Fetch every name's checkpoint pages in `lane` from now on, the names followed later too (`StreamSubscription.setLane`). */
  setLane(lane: PageLane): void {
    this.lane = lane;
    for (const { sub } of this.subs.values()) sub.setLane(lane);
  }

  /** The machine's names under every epoch held now (more epochs came): the newer ones are followed too. */
  setCandidates(candidates: readonly NamedStream[]): void {
    if (this.closed) return;
    const shownHex = this.current ? hex(this.current.stream) : null;
    const known = new Set(this.candidates.map((c) => hex(c.stream)));
    this.candidates = [...candidates].sort((a, b) => b.epoch - a.epoch);
    const at = this.candidates.findIndex((c) => hex(c.stream) === shownHex);
    this.shown = at < 0 ? 0 : at;
    for (let i = 0; i < this.shown; i++) {
      const c = this.candidates[i]!;
      if (!known.has(hex(c.stream)) || !this.subs.has(hex(c.stream))) this.follow(c, null);
    }
    if (at < 0 && this.current) this.follow(this.current, null);
    // The one shown said already that it has nothing, and older names came with these: looked at now, not never.
    else this.lookBack();
  }

  private follow(at: NamedStream, saved: SavedStream<S> | null): void {
    const key = hex(at.stream);
    if (this.subs.has(key) || this.closed) return;
    const entry = { at, synced: false, exists: false, sub: null as unknown as StreamSubscription<S> };
    this.subs.set(key, entry);
    entry.sub = this.client.subscribe(
      at.stream,
      this.fold,
      {
        onState: (state, change) => {
          entry.exists = true;
          const i = this.candidates.findIndex((c) => hex(c.stream) === key);
          if (i < 0) return;
          if (i < this.shown) this.promote(i);
          if (i === this.shown) this.events.onState?.(at, state, change);
        },
        onSynced: (exists) => {
          entry.synced = true;
          entry.exists ||= exists;
          this.settle();
        },
      },
      saved,
    );
    entry.sub.setLane(this.lane);
  }

  /** A newer name has something: show it, and let go of the older ones. */
  private promote(i: number): void {
    this.shown = i;
    for (const c of this.candidates.slice(i + 1)) {
      const key = hex(c.stream);
      this.subs.get(key)?.sub.close();
      this.subs.delete(key);
    }
    this.events.onSwitch?.(this.candidates[i]!);
  }

  /** The shown name has nothing and nothing was saved for it: look one epoch further back. Say when everything looked at has answered. */
  private settle(): void {
    if (this.closed || this.lookBack()) return;
    const all = [...this.subs.values()];
    if (all.length && all.every((e) => e.synced)) this.events.onSynced?.(all.some((e) => e.exists));
  }

  /** The shown name has caught up with nothing in it and nothing saved: show (and follow) the next older one, if there is one. Whether it did. */
  private lookBack(): boolean {
    const shown = this.current;
    const entry = shown ? this.subs.get(hex(shown.stream)) : undefined;
    if (this.closed || !entry?.synced || entry.exists || entry.sub.hasState || this.shown + 1 >= this.candidates.length) return false;
    this.shown += 1;
    this.events.onSwitch?.(this.candidates[this.shown]!);
    this.follow(this.candidates[this.shown]!, null);
    return true;
  }

  close(): void {
    this.closed = true;
    for (const { sub } of this.subs.values()) sub.close();
    this.subs.clear();
  }
}
