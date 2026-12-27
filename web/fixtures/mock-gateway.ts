/**
 * The local install's gateway socket (`GET /api/agg/ws`), for a scenario whose
 * account has other computers: it lists them and hands each one's index, status
 * and sessions to the real `GatewayLink` / `GatewayShell` as whole copies. It
 * never changes afterwards, so there is nothing to do for `unsub` and `ping`.
 */
import type { GatewayDevice, GatewayName } from "@/lib/gateway/link";
import type { StatusState } from "@/lib/hub/streams";
import type { SocketLike } from "@/lib/transport/types";
import type { SessionRecord } from "./datasets/sessions";

export interface MockGatewayDevice {
  readonly device: GatewayDevice;
  readonly status: StatusState;
  readonly sessions: readonly SessionRecord[];
}

interface SubFrame {
  readonly t: "sub";
  readonly s: number;
  readonly machine: string;
  readonly name: GatewayName;
}

function isSubFrame(value: unknown): value is SubFrame {
  return typeof value === "object" && value !== null && "t" in value && value.t === "sub" && "s" in value && "machine" in value && "name" in value;
}

/** The one body a whole copy of `name` is made of, or `null` when the device has none. */
function bodyOf({ status, sessions }: MockGatewayDevice, name: GatewayName): object | null {
  if (name.kind === "status") return status;
  if (name.kind === "index") return { reset: true, upserts: sessions.map((s) => s.summary), removed: [], asOf: status.asOf };
  const found = sessions.find((s) => s.summary.source === name.source && s.summary.id === name.id);
  return found ? { fromIndex: 0, endIndex: found.items.length, items: found.items, fp: `preview-fp:${name.id}` } : null;
}

export class MockGatewaySocket implements SocketLike {
  readyState = 0;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(private readonly devices: readonly MockGatewayDevice[]) {
    queueMicrotask(() => {
      if (this.readyState !== 0) return;
      this.readyState = 1;
      this.onopen?.({});
      this.push({ t: "dir", machines: devices.map((d) => d.device) });
    });
  }

  private push(message: object): void {
    if (this.readyState === 1) this.onmessage?.({ data: JSON.stringify(message) });
  }

  send(data: string): void {
    const frame: unknown = JSON.parse(data);
    if (!isSubFrame(frame)) return;
    const held = this.devices.find((d) => d.device.id === frame.machine);
    const body = held ? bodyOf(held, frame.name) : null;
    queueMicrotask(() =>
      this.push(body ? { t: "copy", s: frame.s, reset: true, bodies: [body], headSeq: 1, epoch: 1, headTimeMs: held?.device.copyAsOfMs ?? 0 } : { t: "missing", s: frame.s }),
    );
  }

  close(): void {
    this.readyState = 3;
  }
}
