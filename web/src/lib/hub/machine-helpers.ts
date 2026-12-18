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
