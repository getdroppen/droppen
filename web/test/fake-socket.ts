// Shared in-memory WebSocket stubs for feed, hub, gateway, and live-DOM tests.
import { deflateRawSync } from "node:zlib";

export class FakeSocket {
  readyState = 0;
  binaryType = "blob";
  closed = false;
  sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  private readonly onCloseHook?: (url: string) => void;

  constructor(
    readonly url: string = "",
    opts?: { onClose?: (url: string) => void },
  ) {
    this.onCloseHook = opts?.onClose;
  }

  send(data: string | Uint8Array): void {
    this.sent.push(typeof data === "string" ? data : Buffer.from(data).toString("utf8"));
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.readyState = 3;
    this.onCloseHook?.(this.url);
    this.onclose?.({});
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }

  frame(value: unknown): void {
    this.onmessage?.({ data: JSON.stringify(value) });
  }

  push(value: unknown): void {
    this.frame(value);
  }

  text(value: unknown): void {
    this.frame(value);
  }

  binary(value: unknown): void {
    const bytes = deflateRawSync(Buffer.from(JSON.stringify(value)));
    this.onmessage?.({ data: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) });
  }

  /** Simulate the server dropping the connection. */
  drop(): void {
    this.close();
  }
}

/** Variant whose `sent` array parses each outgoing frame as JSON. */
export class JsonFakeSocket {
  readyState = 0;
  binaryType = "blob";
  closed = false;
  sent: Record<string, unknown>[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  private readonly silentClose: boolean;

  constructor(readonly url: string = "", opts?: { silentClose?: boolean }) {
    this.silentClose = opts?.silentClose ?? false;
  }

  send(data: string): void {
    this.sent.push(JSON.parse(data) as Record<string, unknown>);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.readyState = 3;
    if (!this.silentClose) this.onclose?.({});
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }

  frame(value: unknown): void {
    this.onmessage?.({ data: JSON.stringify(value) });
  }

  push(value: unknown): void {
    this.frame(value);
  }

  binary(value: unknown): void {
    const bytes = deflateRawSync(Buffer.from(JSON.stringify(value)));
    this.onmessage?.({ data: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) });
  }

  drop(): void {
    this.readyState = 3;
    this.closed = true;
    this.onclose?.({});
  }

  subs(): Record<string, unknown>[] {
    return this.sent.filter((m) => m.t === "sub");
  }
}
