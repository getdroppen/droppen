/**
 * Fail-closed browser network guard for standalone preview mode.
 *
 * Intercepts `fetch`, `WebSocket`, `EventSource`, `XMLHttpRequest`, and
 * `navigator.sendBeacon` so preview can never contact a production backend or
 * third-party endpoint. Any blocked request emits `console.error` and invokes
 * `onBlocked` so diagnostics are always surfaced (including when `chrome=0`
 * and in `pnpm preview:shots`).
 */

export type BlockedNetworkChannel =
  | "fetch"
  | "WebSocket"
  | "EventSource"
  | "XMLHttpRequest"
  | "sendBeacon";

export interface BlockedNetworkEvent {
  readonly channel: BlockedNetworkChannel;
  readonly detail: string;
  readonly message: string;
}

export interface NetworkGuardOptions {
  readonly baseOrigin: string;
  readonly syntheticHubHttpOrigin?: string;
  readonly syntheticHubWsOrigin?: string;
  readonly isSyntheticRelayHost?: (hostname: string) => boolean;
  readonly handleLocalFetch?: (request: Request) => Promise<Response> | null;
  readonly handleSyntheticHubFetch?: (url: URL, request: Request) => Promise<Response> | null;
  readonly handleSyntheticRelayFetch?: (url: URL, request: Request) => Promise<Response> | null;
  readonly openLocalSocket?: (pathname: string, url: URL) => unknown | null;
  readonly openSyntheticHubSocket?: (url: string) => unknown | null;
  /** Allow same-origin non-`/api/` WebSockets (e.g. Vite HMR in dev mode). */
  readonly allowSameOriginNonApiWs?: boolean;
  readonly onBlocked: (event: BlockedNetworkEvent) => void;
}

export interface NetworkGuardHandle {
  dispose(): void;
}

type FetchFn = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
type SendBeaconFn = (url: string | URL, data?: BodyInit | null) => boolean;

interface XhrLike {
  open(method: string, url: string | URL, async?: boolean, username?: string | null, password?: string | null): void;
  send(body?: Document | XMLHttpRequestBodyInit | null): void;
  setRequestHeader?: (name: string, value: string) => void;
  overrideMimeType?: (mime: string) => void;
  abort?: () => void;
  dispatchEvent?: (event: Event) => boolean;
}

interface XhrConstructorLike {
  prototype: XhrLike;
}

interface SocketConstructorLike {
  new (url: string | URL, protocols?: string | string[]): unknown;
  readonly CONNECTING?: number;
  readonly OPEN?: number;
  readonly CLOSING?: number;
  readonly CLOSED?: number;
}

interface EventSourceConstructorLike {
  new (url: string | URL, init?: EventSourceInit): unknown;
  readonly CONNECTING?: number;
  readonly OPEN?: number;
  readonly CLOSED?: number;
}

export interface NetworkGuardTarget {
  fetch?: FetchFn;
  WebSocket?: SocketConstructorLike;
  EventSource?: EventSourceConstructorLike;
  XMLHttpRequest?: XhrConstructorLike;
  navigator?: { sendBeacon?: SendBeaconFn };
}

class BlockedWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSING = 2;
  readonly CLOSED = 3;

  binaryType = "arraybuffer";
  readyState = 3;
  readonly bufferedAmount = 0;
  readonly extensions = "";
  readonly protocol = "";
  readonly url: string;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string; wasClean?: boolean }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  private readonly listeners = new Map<string, Set<(ev: unknown) => void>>();

  constructor(url: string, reason: string) {
    this.url = url;
    queueMicrotask(() => {
      const errEv = { type: "error", message: reason };
      this.onerror?.(errEv);
      for (const fn of [...(this.listeners.get("error") ?? [])]) fn(errEv);
      const closeEv = { type: "close", code: 4403, reason, wasClean: false };
      this.onclose?.(closeEv);
      for (const fn of [...(this.listeners.get("close") ?? [])]) fn(closeEv);
    });
  }

  send(): void {
    // intentionally no-op: blocked external socket
  }

  close(): void {
    // already closed
  }

  addEventListener(type: string, listener: (ev: unknown) => void): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: (ev: unknown) => void): void {
    this.listeners.get(type)?.delete(listener);
  }

  dispatchEvent(): boolean {
    return false;
  }
}

class BlockedEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;

  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSED = 2;

  readonly readyState = 2;
  readonly url: string;
  readonly withCredentials = false;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: unknown) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  private readonly listeners = new Map<string, Set<(ev: unknown) => void>>();

  constructor(url: string, reason: string) {
    this.url = url;
    queueMicrotask(() => {
      const errEv = { type: "error", message: reason };
      this.onerror?.(errEv);
      for (const fn of [...(this.listeners.get("error") ?? [])]) fn(errEv);
    });
  }

  close(): void {
    // already closed
  }

  addEventListener(type: string, listener: (ev: unknown) => void): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: (ev: unknown) => void): void {
    this.listeners.get(type)?.delete(listener);
  }

  dispatchEvent(): boolean {
    return false;
  }
}

function toHttpOrigin(url: URL): string {
  if (url.protocol === "ws:") return `http://${url.host}`;
  if (url.protocol === "wss:") return `https://${url.host}`;
  return url.origin;
}

function safeParseUrl(raw: string | URL, baseOrigin: string): URL | null {
  try {
    return raw instanceof URL ? raw : new URL(raw, baseOrigin);
  } catch {
    return null;
  }
}

export function installNetworkGuard(
  target: NetworkGuardTarget,
  options: NetworkGuardOptions,
): NetworkGuardHandle {
  const cleanups: Array<() => void> = [];
  const baseHttpOrigin = new URL(options.baseOrigin).origin;

  const reportBlocked = (channel: BlockedNetworkChannel, detail: string, message: string): void => {
    console.error(`[droppen-preview][diagnostic:blocked-network] ${message}`);
    options.onBlocked({ channel, detail, message });
  };

  // 1. fetch
  if (typeof target.fetch === "function") {
    const nativeFetch = target.fetch.bind(target);
    const prevFetch = target.fetch;
    target.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
      const req = input instanceof Request ? input : new Request(input, init);
      const url = new URL(req.url, baseHttpOrigin);

      if (url.origin === baseHttpOrigin) {
        if (url.pathname.startsWith("/api/")) {
          const handled = options.handleLocalFetch?.(req);
          if (handled) return handled;
        }
        return nativeFetch(input, init);
      }

      if (options.syntheticHubHttpOrigin && url.origin === options.syntheticHubHttpOrigin) {
        const handled = options.handleSyntheticHubFetch?.(url, req);
        if (handled) return handled;
      }

      if (options.isSyntheticRelayHost?.(url.hostname)) {
        const handled = options.handleSyntheticRelayFetch?.(url, req);
        if (handled) return handled;
      }

      const detail = `${req.method} ${url.origin}${url.pathname}`;
      const message = `Preview blocked external fetch: ${detail}`;
      reportBlocked("fetch", detail, message);
      return new Response(
        JSON.stringify({
          error: "preview_network_blocked",
          message,
        }),
        { status: 503, headers: { "content-type": "application/json" } },
      );
    };
    cleanups.push(() => {
      target.fetch = prevFetch;
    });
  }

  // 2. WebSocket
  if (typeof target.WebSocket === "function") {
    const NativeWebSocket = target.WebSocket;
    target.WebSocket = new Proxy(NativeWebSocket, {
      construct(ctor, args: [string | URL, (string | string[])?], newTarget) {
        const [rawUrl, protocols] = args;
        const parsed = safeParseUrl(rawUrl, baseHttpOrigin);
        const rawStr = String(rawUrl);

        if (parsed) {
          const wsHttpOrigin = toHttpOrigin(parsed);
          if (wsHttpOrigin === baseHttpOrigin) {
            if (parsed.pathname.startsWith("/api/")) {
              const localSock = options.openLocalSocket?.(parsed.pathname, parsed);
              if (localSock && typeof localSock === "object") return localSock;
            } else if (options.allowSameOriginNonApiWs) {
              return Reflect.construct(ctor, protocols !== undefined ? [rawUrl, protocols] : [rawUrl], newTarget);
            }
          }

          if (options.syntheticHubWsOrigin && parsed.origin === options.syntheticHubWsOrigin) {
            const hubSock = options.openSyntheticHubSocket?.(parsed.href);
            if (hubSock && typeof hubSock === "object") return hubSock;
          }
        }

        const detail = `WebSocket ${parsed ? `${parsed.origin}${parsed.pathname}` : rawStr}`;
        const message = `Preview blocked external WebSocket: ${detail}`;
        reportBlocked("WebSocket", detail, message);
        return new BlockedWebSocket(rawStr, message);
      },
    });
    cleanups.push(() => {
      target.WebSocket = NativeWebSocket;
    });
  }

  // 3. EventSource
  if (typeof target.EventSource === "function") {
    const NativeEventSource = target.EventSource;
    target.EventSource = new Proxy(NativeEventSource, {
      construct(ctor, args: [string | URL, EventSourceInit?], newTarget) {
        const [rawUrl, init] = args;
        const parsed = safeParseUrl(rawUrl, baseHttpOrigin);
        const rawStr = String(rawUrl);

        if (parsed && parsed.origin === baseHttpOrigin && !parsed.pathname.startsWith("/api/")) {
          return Reflect.construct(ctor, init !== undefined ? [rawUrl, init] : [rawUrl], newTarget);
        }

        const detail = `EventSource ${parsed ? `${parsed.origin}${parsed.pathname}` : rawStr}`;
        const message = `Preview blocked external EventSource: ${detail}`;
        reportBlocked("EventSource", detail, message);
        return new BlockedEventSource(rawStr, message);
      },
    });
    cleanups.push(() => {
      target.EventSource = NativeEventSource;
    });
  }

  // 4. XMLHttpRequest
  if (target.XMLHttpRequest?.prototype) {
    const proto = target.XMLHttpRequest.prototype;
    const nativeOpen = proto.open;
    const nativeSend = proto.send;
    const nativeSetRequestHeader = proto.setRequestHeader;
    const nativeOverrideMimeType = proto.overrideMimeType;
    const nativeAbort = proto.abort;
    const blockedRequests = new WeakMap<XhrLike, { detail: string; message: string }>();

    proto.open = function open(
      method: string,
      rawUrl: string | URL,
      async = true,
      username?: string | null,
      password?: string | null,
    ): void {
      const parsed = safeParseUrl(rawUrl, baseHttpOrigin);
      const upper = String(method).toUpperCase();
      const allowed = parsed !== null && parsed.origin === baseHttpOrigin && !parsed.pathname.startsWith("/api/");
      if (!allowed) {
        const detail = `XMLHttpRequest ${upper} ${parsed ? `${parsed.origin}${parsed.pathname}` : String(rawUrl)}`;
        const message = `Preview blocked external XMLHttpRequest: ${detail}`;
        blockedRequests.set(this, { detail, message });
        return;
      }
      blockedRequests.delete(this);
      nativeOpen.call(this, method, rawUrl, async, username ?? null, password ?? null);
    };

    if (typeof nativeSetRequestHeader === "function") {
      proto.setRequestHeader = function setRequestHeader(name: string, value: string): void {
        if (blockedRequests.has(this)) return;
        nativeSetRequestHeader.call(this, name, value);
      };
    }

    if (typeof nativeOverrideMimeType === "function") {
      proto.overrideMimeType = function overrideMimeType(mime: string): void {
        if (blockedRequests.has(this)) return;
        nativeOverrideMimeType.call(this, mime);
      };
    }

    if (typeof nativeAbort === "function") {
      proto.abort = function abort(): void {
        if (blockedRequests.has(this)) {
          blockedRequests.delete(this);
          return;
        }
        nativeAbort.call(this);
      };
    }

    proto.send = function send(body?: Document | XMLHttpRequestBodyInit | null): void {
      const blocked = blockedRequests.get(this);
      if (blocked) {
        blockedRequests.delete(this);
        reportBlocked("XMLHttpRequest", blocked.detail, blocked.message);
        queueMicrotask(() => {
          const dispatchOnce = (type: "error" | "loadend", handlerName: "onerror" | "onloadend"): void => {
            if (typeof this.dispatchEvent === "function" && typeof Event === "function") {
              // On browser XMLHttpRequest (an EventTarget), dispatching the Event invokes
              // both the IDL `onerror`/`onloadend` handler and `addEventListener` listeners
              // exactly once — avoid invoking the property directly on top of dispatchEvent.
              this.dispatchEvent(new Event(type));
              return;
            }
            const handler: unknown = Reflect.get(this, handlerName);
            if (typeof handler === "function") {
              (handler as (event: unknown) => void).call(this, { type });
            }
          };
          dispatchOnce("error", "onerror");
          dispatchOnce("loadend", "onloadend");
        });
        return;
      }
      nativeSend.call(this, body ?? null);
    };

    cleanups.push(() => {
      proto.open = nativeOpen;
      proto.send = nativeSend;
      if (nativeSetRequestHeader) proto.setRequestHeader = nativeSetRequestHeader;
      if (nativeOverrideMimeType) proto.overrideMimeType = nativeOverrideMimeType;
      if (nativeAbort) proto.abort = nativeAbort;
    });
  }

  // 5. navigator.sendBeacon
  if (target.navigator) {
    const nav = target.navigator;
    const prevBeacon = nav.sendBeacon;
    if (typeof prevBeacon === "function") {
      const nativeBeacon = prevBeacon.bind(nav);
      nav.sendBeacon = (rawUrl: string | URL, data?: BodyInit | null): boolean => {
        const parsed = safeParseUrl(rawUrl, baseHttpOrigin);
        if (parsed && parsed.origin === baseHttpOrigin && !parsed.pathname.startsWith("/api/")) {
          return nativeBeacon(rawUrl, data);
        }
        const detail = `sendBeacon ${parsed ? `${parsed.origin}${parsed.pathname}` : String(rawUrl)}`;
        const message = `Preview blocked external sendBeacon: ${detail}`;
        reportBlocked("sendBeacon", detail, message);
        return false;
      };
      cleanups.push(() => {
        nav.sendBeacon = prevBeacon;
      });
    }
  }

  return {
    dispose() {
      for (const cleanup of cleanups.reverse()) cleanup();
    },
  };
}
