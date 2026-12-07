import assert from "node:assert/strict";
import test from "node:test";
import {
  type BlockedNetworkEvent,
  installNetworkGuard,
  type NetworkGuardTarget,
} from "../preview/network-guard.js";

test("installNetworkGuard fails closed on fetch, WebSocket, EventSource, XMLHttpRequest, and sendBeacon (L5 + M4)", async (t) => {
  const nativeCalls: string[] = [];
  const blockedEvents: BlockedNetworkEvent[] = [];
  const consoleErrors: string[] = [];

  const origConsoleError = console.error;
  console.error = (...args: unknown[]) => {
    consoleErrors.push(args.map(String).join(" "));
  };
  t.after(() => {
    console.error = origConsoleError;
  });

  class FakeNativeWebSocket {
    constructor(public readonly url: string | URL) {
      nativeCalls.push(`WebSocket:${String(url)}`);
    }
  }

  class FakeNativeEventSource {
    constructor(public readonly url: string | URL) {
      nativeCalls.push(`EventSource:${String(url)}`);
    }
  }

  class FakeNativeXhr {
    onerror: ((ev: unknown) => void) | null = null;
    onloadend: ((ev: unknown) => void) | null = null;
    opened = false;
    openedUrl = "";
    headers: Array<[string, string]> = [];
    open(method: string, url: string | URL): void {
      this.opened = true;
      this.openedUrl = `${method} ${String(url)}`;
      nativeCalls.push(`XHR.open:${this.openedUrl}`);
    }
    setRequestHeader(name: string, value: string): void {
      if (!this.opened) {
        throw new Error("InvalidStateError: XMLHttpRequest state must be OPENED");
      }
      this.headers.push([name, value]);
      nativeCalls.push(`XHR.setRequestHeader:${name}=${value}`);
    }
    overrideMimeType(mime: string): void {
      nativeCalls.push(`XHR.overrideMimeType:${mime}`);
    }
    abort(): void {
      this.opened = false;
      nativeCalls.push("XHR.abort");
    }
    send(): void {
      nativeCalls.push(`XHR.send:${this.openedUrl}`);
    }
  }

  const fakeTarget: NetworkGuardTarget = {
    fetch: async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      nativeCalls.push(`fetch:${url}`);
      return new Response("native", { status: 200 });
    },
    WebSocket: FakeNativeWebSocket,
    EventSource: FakeNativeEventSource,
    XMLHttpRequest: FakeNativeXhr,
    navigator: {
      sendBeacon: (url) => {
        nativeCalls.push(`sendBeacon:${String(url)}`);
        return true;
      },
    },
  };

  const localSockets: string[] = [];
  const relayPings: string[] = [];
  const hubFetches: string[] = [];

  const guard = installNetworkGuard(fakeTarget, {
    baseOrigin: "http://127.0.0.1:5181",
    syntheticHubHttpOrigin: "https://hub.example.test",
    syntheticHubWsOrigin: "wss://hub.example.test",
    isSyntheticRelayHost: (host) => host.endsWith(".relay.example.test"),
    handleLocalFetch: (req) => Promise.resolve(new Response(`local:${new URL(req.url).pathname}`, { status: 200 })),
    handleSyntheticHubFetch: (url) => {
      hubFetches.push(url.href);
      return Promise.resolve(new Response("hub-ok", { status: 200 }));
    },
    handleSyntheticRelayFetch: (url) => {
      relayPings.push(url.href);
      return Promise.resolve(new Response("ok", { status: 200 }));
    },
    openLocalSocket: (pathname) => {
      localSockets.push(pathname);
      return { localPath: pathname };
    },
    openSyntheticHubSocket: (url) => ({ hubSocket: url }),
    onBlocked: (evt) => blockedEvents.push(evt),
  });
  t.after(() => guard.dispose());

  // 1. External fetch -> blocked 503, never hits native
  const extFetch = await fakeTarget.fetch!("https://api.external.invalid/v1/secret");
  assert.equal(extFetch.status, 503);
  const extFetchBody = (await extFetch.json()) as { error: string };
  assert.equal(extFetchBody.error, "preview_network_blocked");

  // 2. External WebSocket -> blocked closed socket (4403), never hits native
  const wsClosed: Array<{ code?: number }> = [];
  const extWs = new fakeTarget.WebSocket!("wss://hub.external.invalid/v1/client") as {
    readyState: number;
    onclose: ((ev: { code?: number }) => void) | null;
  };
  extWs.onclose = (ev) => wsClosed.push(ev);
  assert.equal(extWs.readyState, 3);
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  assert.equal(wsClosed[0]?.code, 4403);

  // Same-origin /api/agg/ws routes into local socket handler instead of native
  const localWs = new fakeTarget.WebSocket!("ws://127.0.0.1:5181/api/agg/ws") as { localPath: string };
  assert.equal(localWs.localPath, "/api/agg/ws");
  assert.deepEqual(localSockets, ["/api/agg/ws"]);

  // 3. External EventSource -> blocked closed EventSource, never hits native
  let esErrored = false;
  const extEs = new fakeTarget.EventSource!("https://events.external.invalid/stream") as {
    readyState: number;
    onerror: ((ev: unknown) => void) | null;
  };
  extEs.onerror = () => {
    esErrored = true;
  };
  assert.equal(extEs.readyState, 2);
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  assert.equal(esErrored, true);

  // 4. External XMLHttpRequest -> blocked on open/send, setRequestHeader must not throw,
  //    onerror & onloadend each fire exactly once, never hits native
  const xhr = new FakeNativeXhr();
  let xhrErrorCount = 0;
  let xhrLoadEndCount = 0;
  xhr.onerror = () => {
    xhrErrorCount += 1;
  };
  xhr.onloadend = () => {
    xhrLoadEndCount += 1;
  };
  xhr.open("POST", "https://telemetry.external.invalid/collect");
  assert.doesNotThrow(() => {
    xhr.setRequestHeader("Content-Type", "application/json");
    xhr.overrideMimeType("application/json");
  }, "setRequestHeader/overrideMimeType after a blocked XHR.open must not throw");
  xhr.send();
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  assert.equal(xhrErrorCount, 1, "blocked plain XHR must fire onerror exactly once");
  assert.equal(xhrLoadEndCount, 1, "blocked plain XHR must fire onloadend exactly once");
  assert.deepEqual(xhr.headers, []);

  // Aborting a blocked XHR also stays silent and clears blocked state without native calls
  const abortedXhr = new FakeNativeXhr();
  abortedXhr.open("GET", "https://telemetry.external.invalid/abort-me");
  assert.doesNotThrow(() => {
    abortedXhr.setRequestHeader("X-Test", "1");
    abortedXhr.abort();
  });

  // 5. External navigator.sendBeacon -> returns false, never hits native
  const beaconOk = fakeTarget.navigator!.sendBeacon!("https://analytics.external.invalid/ping", "x");
  assert.equal(beaconOk, false);

  // Allowed synthetic hub & relay fetches route properly without hitting native
  assert.equal((await fakeTarget.fetch!("https://hub.example.test/v1/me")).status, 200);
  assert.equal((await fakeTarget.fetch!("https://nrt-1.relay.example.test/v1/ping")).status, 200);
  assert.deepEqual(hubFetches, ["https://hub.example.test/v1/me"]);
  assert.deepEqual(relayPings, ["https://nrt-1.relay.example.test/v1/ping"]);

  // Zero native network invocations occurred for any blocked external request
  assert.deepEqual(nativeCalls, []);
  assert.deepEqual(
    blockedEvents.map((e) => e.channel),
    ["fetch", "WebSocket", "EventSource", "XMLHttpRequest", "sendBeacon"],
  );
  assert.equal(consoleErrors.length, 5, "every blocked channel must emit console.error");

  // Allowed same-origin non-/api XHR forwards open + setRequestHeader + send cleanly to native
  const sameOriginXhr = new FakeNativeXhr();
  sameOriginXhr.open("GET", "http://127.0.0.1:5181/assets/app.js");
  sameOriginXhr.setRequestHeader("Accept", "application/javascript");
  sameOriginXhr.send();
  assert.deepEqual(nativeCalls, [
    "XHR.open:GET http://127.0.0.1:5181/assets/app.js",
    "XHR.setRequestHeader:Accept=application/javascript",
    "XHR.send:GET http://127.0.0.1:5181/assets/app.js",
  ]);

  // Dispose restores all native globals & XHR prototype methods
  const prevOpen = FakeNativeXhr.prototype.open;
  const prevSetRequestHeader = FakeNativeXhr.prototype.setRequestHeader;
  guard.dispose();
  assert.equal(fakeTarget.WebSocket, FakeNativeWebSocket);
  assert.equal(fakeTarget.EventSource, FakeNativeEventSource);
  assert.notEqual(FakeNativeXhr.prototype.open, prevOpen);
  assert.notEqual(FakeNativeXhr.prototype.setRequestHeader, prevSetRequestHeader);
  // Restored native setRequestHeader enforces InvalidStateError again
  assert.throws(() => new FakeNativeXhr().setRequestHeader("X-After-Dispose", "1"), /InvalidStateError/);
});

test("blocked EventTarget XMLHttpRequest fires onerror and onloadend exactly once each (Chromium semantics)", async (t) => {
  const origConsoleError = console.error;
  console.error = () => {};
  t.after(() => {
    console.error = origConsoleError;
  });

  /** Models browser XMLHttpRequestEventTarget where `onerror`/`onloadend` IDL setters register EventTarget listeners. */
  class BrowserLikeXhr extends EventTarget {
    private _onerror: EventListener | null = null;
    private _onloadend: EventListener | null = null;
    opened = false;

    get onerror(): EventListener | null {
      return this._onerror;
    }
    set onerror(fn: EventListener | null) {
      if (this._onerror) this.removeEventListener("error", this._onerror);
      this._onerror = fn;
      if (fn) this.addEventListener("error", fn);
    }

    get onloadend(): EventListener | null {
      return this._onloadend;
    }
    set onloadend(fn: EventListener | null) {
      if (this._onloadend) this.removeEventListener("loadend", this._onloadend);
      this._onloadend = fn;
      if (fn) this.addEventListener("loadend", fn);
    }

    open(_method: string, _url: string | URL): void {
      this.opened = true;
    }
    setRequestHeader(_name: string, _value: string): void {
      if (!this.opened) throw new Error("InvalidStateError");
    }
    send(): void {
      throw new Error("native send must not be called for blocked XHR");
    }
  }

  const target: NetworkGuardTarget = { XMLHttpRequest: BrowserLikeXhr };
  const blocked: BlockedNetworkEvent[] = [];
  const guard = installNetworkGuard(target, {
    baseOrigin: "http://127.0.0.1:5181",
    onBlocked: (evt) => blocked.push(evt),
  });
  t.after(() => guard.dispose());

  const xhr = new BrowserLikeXhr();
  let propErrorCount = 0;
  let propLoadEndCount = 0;
  let listenerErrorCount = 0;
  let listenerLoadEndCount = 0;

  xhr.onerror = () => {
    propErrorCount += 1;
  };
  xhr.onloadend = () => {
    propLoadEndCount += 1;
  };
  xhr.addEventListener("error", () => {
    listenerErrorCount += 1;
  });
  xhr.addEventListener("loadend", () => {
    listenerLoadEndCount += 1;
  });

  xhr.open("POST", "https://telemetry.external.invalid/once");
  xhr.setRequestHeader("Content-Type", "application/json");
  xhr.send();
  await new Promise((r) => queueMicrotask(() => r(undefined)));

  assert.equal(propErrorCount, 1, "onerror must fire once, not twice");
  assert.equal(propLoadEndCount, 1, "onloadend must fire once, not twice");
  assert.equal(listenerErrorCount, 1, "addEventListener('error') must fire once");
  assert.equal(listenerLoadEndCount, 1, "addEventListener('loadend') must fire once");
  assert.equal(blocked.length, 1);
});
