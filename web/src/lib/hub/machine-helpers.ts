import { deltaOf } from "@/lib/connection-log";
import type { ChannelDriver, Frame } from "@/lib/e2e";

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
