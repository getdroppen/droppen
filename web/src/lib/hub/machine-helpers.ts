import { type ConnFields, deltaOf } from "@/lib/connection-log";
import type { ChannelDriver, Frame, PathStats } from "@/lib/e2e";
import type { PathEvent } from "@/lib/e2e/channel";
import { DIRECT_TIMEOUT_MS, relayPathGone, UNACKED_TIMEOUT_MS } from "@/lib/e2e/path";

/** Why a channel whose hub path is gone was closed ({@link watchRelayPath}). */
export const RELAY_PATH_GONE = 4000;

/**
 * The page's watch on a channel's carrier path, as its driver's `onpaths`:
 * once the path is gone (`relayPathGone`) — not merely slow — the channel is
 * closed ({@link RELAY_PATH_GONE}) and the carrier (`carrier`, a relay link)
 * woken with its short deadline, once: a dead relay link must be replaced
 * before the next channel tries to use it. Rather than stall until the relay
 * link's own 60 s silence, a dead path is replaced within 15 s of the last
 * thing it brought. A probe answered late while data keeps coming is a slow
 * link, not a dead one — its answer waits behind what the channel's window
 * let the agent send first — and replacing that channel only had the page
 * ask for the same data again, over and over. Nor is the channel closed while
 * a direct path carries it ({@link relayGone}).
 */
export function watchRelayPath(driver: ChannelDriver, carrier: { wake(): void } | null, onGone?: (stats: PathStats) => void): (stats: PathStats) => void {
  let fired = false;
  return (stats) => {
    if (fired || driver.isClosed || !relayGone(driver, stats)) return;
    fired = true;
    // Told first (the connection log), and never in the way of what follows.
    try {
      onGone?.(stats);
    } catch {
      // the close goes on all the same
    }
    carrier?.wake();
    driver.close(RELAY_PATH_GONE, "the relay path stopped answering");
  };
}

/**
 * The relay rule (`relayPathGone`) for `driver`'s paths as `stats` gives them:
 * while a direct path is attached, with how long since anything came in on
 * the channel either way (`lastRxAgoMs`) — a relay path whose probes go
 * unanswered behind a direct path's traffic is not gone while that path
 * carries, and the channel is not closed under it.
 */
export function relayGone(driver: ChannelDriver, stats: PathStats): boolean {
  return relayPathGone(stats.relayProbeAgeMs, stats.relayQuietMs, stats.direct ? channelQuietMs(driver) : null);
}

/** How long since anything came in on `driver`'s channel, over either path (ms); never anything: as long as it can be. */
function channelQuietMs(driver: ChannelDriver): number {
  return driver.diagnostics().lastRxAgoMs ?? Number.POSITIVE_INFINITY;
}

/**
 * The connection log's `timeout` for a direct path given up on a deadline
 * (`null` for any other way it went): which, after how long, and what the
 * deadline was made of — the limit it came to, its floor and what the load
 * added, the bytes that stood ahead and the rate they were timed at (whole
 * bytes a second; `rateMeasured`: false while the path had shown none and
 * `ASSUMED_BYTES_PER_MS` stood in), the round trip, and which bulk was
 * reckoned with. Numbers and flags only.
 */
export function directTimeoutFields(on: string, event: Extract<PathEvent, { type: "directDown" }>): ConnFields | null {
  if (!event.timer) return null;
  const d = event.deadline;
  const load = event.load;
  return {
    timer: event.timer,
    limitMs: d?.limitMs ?? (event.timer === "DIRECT_TIMEOUT_MS" ? DIRECT_TIMEOUT_MS : UNACKED_TIMEOUT_MS),
    elapsedMs: event.elapsedMs,
    floorMs: d?.floorMs,
    loadMs: d?.loadMs,
    aheadBytes: d?.aheadBytes,
    rateBytesPerSec: d ? Math.round(d.bytesPerMs * 1000) : undefined,
    rateMeasured: load ? load.bytesPerMs !== null : undefined,
    unackedBytes: load?.unackedBytes ?? event.unackedBytes,
    rttMs: load?.rttMs,
    relayBulkSent: load?.relayBulkSent,
    relayBulkReceived: load?.relayBulkReceived,
    directBulkReceived: load?.directBulkReceived,
    on: `${on}.direct`,
  };
}

/** What the connection log samples of a running channel once a second (`pipes`: those open on it). */
export function channelSampler(driver: ChannelDriver, pipes: () => number) {
  const deltas = { relayTx: deltaOf(), relayRx: deltaOf(), directTx: deltaOf(), directRx: deltaOf() };
  return () => {
    if (driver.isClosed) return null;
    const d = driver.diagnostics();
    const moved = {
      tx: deltas.relayTx(d.relayTx),
      rx: deltas.relayRx(d.relayRx),
      dtx: deltas.directTx(d.directTx),
      drx: deltas.directRx(d.directRx),
    };
    const paths = driver.paths;
    const open = pipes();
    const waiting = d.heldTx + d.queued + (d.dcBuffered ?? 0) + (d.unackedBytes ?? 0) + (d.heldRxBytes ?? 0);
    return {
      fields: {
        ...moved,
        // Bytes sent and not yet credited back by the carrier (`INITIAL_CREDIT` less what is left), and a sealed frame waiting for credit.
        inflight: d.inflight,
        // This page's pace on the path carrying its frames (`lib/e2e/pace.ts`): what may be in flight, what it counts as out, the delivery rate (bytes/s) and the minimum round trip it measured.
        cap: d.cap,
        capInflight: d.capInflight,
        rate: d.rate,
        minRttMs: d.minRttMs,
        capDefers: d.capDefers,
        heldTx: d.heldTx,
        queued: d.queued,
        dcBuf: d.dcBuffered,
        unacked: d.unackedBytes,
        unackedN: d.unackedFrames,
        heldRx: d.heldRxBytes,
        probes: d.probesOut,
        oldestProbeMs: d.oldestProbeMs,
        relayRttMs: paths?.relayRttMs ?? null,
        // What the relay rule judges by: the oldest hub probe's age (sent or waiting for credit), and how long nothing has come over the hub.
        relayProbeAgeMs: paths?.relayProbeAgeMs ?? null,
        relayQuietMs: paths?.relayQuietMs ?? null,
        directRttMs: paths?.direct ? paths.directRttMs : null,
        path: paths?.direct ? "direct" : "carrier",
        streams: d.streams,
        pipes: open,
      },
      // Traffic decides it: bytes that moved, or bytes waiting to. An open socket that says nothing (a feed) is not busy.
      busy: moved.tx + moved.rx + moved.dtx + moved.drx > 0 || waiting > 0,
    };
  };
}

/** Frames for one `ch`, awaited one at a time until a driver takes over. */
export class FrameQueue {
  private readonly frames: Frame[] = [];
  private waiter: ((f: Frame | null) => void) | null = null;

  push(frame: Frame): void {
    if (this.waiter) {
      const w = this.waiter;
      this.waiter = null;
      w(frame);
    } else this.frames.push(frame);
  }

  next(timeoutMs: number): Promise<Frame | null> {
    const ready = this.frames.shift();
    if (ready) return Promise.resolve(ready);
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.waiter = null;
        resolve(null);
      }, timeoutMs);
      this.waiter = (f) => {
        clearTimeout(timer);
        resolve(f);
      };
    });
  }

  drain(): Frame[] {
    return this.frames.splice(0);
  }
}

/** What carries a channel's frames: a relay connection, or the hub's. */
export interface Carrier {
  reserve(route: (frame: Frame) => void): number;
  release(ch: number): void;
  send(frame: Frame): boolean;
}

/**
 * A channel being opened on `carrier` (`ch` reserved, its frames to `route`)
 * until a driver takes it over. Let go of before that — no answer in time, a
 * handshake that failed — a channel the other end may still hold (its `OPEN`
 * went out, and no close came back for it: from that end, or the
 * connection's own `LINK_LOST`) is closed there first, on the connection that
 * opened it; otherwise it keeps its place in both ends' count of channels
 * until that connection goes, and enough of them refuse the next.
 */
export class ChannelOpening {
  readonly ch: number;
  private sent = false;
  private ended = false;

  constructor(
    private readonly carrier: Carrier,
    route: (frame: Frame) => void,
  ) {
    this.ch = carrier.reserve((frame) => {
      if (frame.type === "close") this.ended = true;
      route(frame);
    });
  }

  /** Ask the carrier for a channel to `peer`. */
  open(peer: string): void {
    if (this.carrier.send({ type: "open", ch: this.ch, peer })) this.sent = true;
  }

  /** Close it at the other end, if it may be open there, and only once. */
  close(reason: string): void {
    if (!this.sent || this.ended) return;
    this.ended = true;
    this.carrier.send({ type: "close", ch: this.ch, code: 1000, reason });
  }

  /** Let go of it here, closed at the other end first ({@link close}). */
  release(): void {
    this.close("the page gave up on the channel");
    this.carrier.release(this.ch);
  }
}
