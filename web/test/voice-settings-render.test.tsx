/*
 * DOM tests for Settings › Voice input: the list (default, missing key, no
 * key ever on the page), adding with the OpenAI preset, editing without
 * resending the key, the key asked again when the address moves, making a
 * provider the default, the delete confirmation, adding from a stale list,
 * refusals worded by their code, and 404/403 degradation.
 */
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import type { components } from "../src/api/schema.js";
import type { Transport } from "../src/lib/transport/index.js";
import { installJsdom } from "./jsdom.js";

type VoiceProviderInfo = components["schemas"]["VoiceProviderInfo"];
type VoiceProviderList = components["schemas"]["VoiceProviderList"];

const { window, document } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
if (!window.HTMLElement.prototype.scrollIntoView) {
  window.HTMLElement.prototype.scrollIntoView = () => {};
}
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { VoiceSection } = await import("../src/features/settings/voice/voice-section.js");
const { voiceZhCN } = await import("../src/i18n/voice.zh-CN.js");

/** A key the test types; it must never come back onto the page. */
const TYPED_KEY = "sk-test-voice-typed-placeholder";

interface Sent {
  method: string;
  path: string;
  /** The query string, `""` when none. */
  search: string;
  body: unknown;
}

interface MockState {
  list: VoiceProviderList;
  listStatus?: 200 | 403 | 404;
  /** A refusal every save answers with, as the server words it. */
  refuseSave?: { status: number; error: string; hint: string };
}

const OPENAI: VoiceProviderInfo = {
  id: "openai",
  kind: "openai",
  label: "OpenAI",
  baseUrl: "https://api.openai.com/v1",
  model: "gpt-transcribe",
  hasKey: true,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
};
const GEMINI: VoiceProviderInfo = {
  id: "gemini",
  kind: "gemini",
  label: "Gemini",
  baseUrl: "https://generativelanguage.googleapis.com/v1beta",
  model: "gemini-transcribe-1",
  hasKey: false,
  createdAt: "2026-12-02T00:00:00Z",
  updatedAt: "2026-12-02T00:00:00Z",
};
const CUSTOM: VoiceProviderInfo = {
  id: "custom",
  kind: "openai",
  label: "Team speech server",
  baseUrl: "https://stt.example.com/v1",
  model: "whisper-large-v3",
  language: "zh",
  hasKey: true,
  createdAt: "2026-12-03T00:00:00Z",
  updatedAt: "2026-12-03T00:00:00Z",
};

function makeTransport(sent: Sent[], state: MockState): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" || request.method === "DELETE" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, search: url.search, body });
      if (url.pathname === "/api/voice/providers" && request.method === "GET") {
        if (state.listStatus === 404) return Response.json({ error: "not_found" }, { status: 404 });
        if (state.listStatus === 403) {
          return Response.json(
            { error: "plugin_forbidden", hint: "plugins cannot manage voice input settings" },
            { status: 403 },
          );
        }
        return Response.json(state.list);
      }
      if (url.pathname === "/api/voice/default" && request.method === "PUT") {
        const { id } = body as { id: string };
        state.list = { ...state.list, defaultId: id };
        return Response.json(state.list);
      }
      const match = /^\/api\/voice\/providers\/([^/]+)$/.exec(url.pathname);
      if (match) {
        const id = decodeURIComponent(match[1]!);
        const existing = state.list.providers.find((p) => p.id === id);
        if (request.method === "PUT") {
          if (state.refuseSave) {
            const { status, ...refusal } = state.refuseSave;
            return Response.json(refusal, { status });
          }
          // As the server: `?create=true` adds and never overwrites; without
          // it the provider must be there.
          const create = url.searchParams.get("create") === "true";
          if (create && existing) {
            return Response.json({ error: "voice_provider_exists", hint: "a voice provider with this id already exists" }, { status: 409 });
          }
          if (!create && !existing) {
            return Response.json({ error: "voice_provider_not_found", hint: "no such voice provider" }, { status: 404 });
          }
          const patch = (body ?? {}) as Record<string, string | undefined>;
          const saved: VoiceProviderInfo = {
            ...(existing ?? {
              id,
              kind: (patch.kind as VoiceProviderInfo["kind"]) ?? "openai",
              label: "",
              baseUrl: "",
              model: "",
              hasKey: false,
              createdAt: "2026-12-04T00:00:00Z",
            }),
            ...(patch.label !== undefined ? { label: patch.label } : {}),
            ...(patch.baseUrl !== undefined ? { baseUrl: patch.baseUrl } : {}),
            ...(patch.model !== undefined ? { model: patch.model } : {}),
            ...(patch.apiKey !== undefined ? { hasKey: patch.apiKey !== "" } : {}),
            updatedAt: "2026-12-04T00:00:00Z",
          };
          state.list = {
            providers: existing ? state.list.providers.map((p) => (p.id === id ? saved : p)) : [...state.list.providers, saved],
            defaultId: state.list.defaultId ?? id,
          };
          return Response.json(saved);
        }
        if (request.method === "DELETE") {
          const providers = state.list.providers.filter((p) => p.id !== id);
          state.list = {
            providers,
            ...(state.list.defaultId === id ? (providers[0] ? { defaultId: providers[0].id } : {}) : { defaultId: state.list.defaultId }),
          };
          return Response.json({ accepted: true });
        }
      }
      return Response.json({ error: "not_found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: () => ({
      readyState: 0,
      binaryType: "blob",
      send() {},
      close() {},
      onopen: null,
      onmessage: null,
      onclose: null,
    }),
  };
}

let root: ReturnType<typeof createRoot> | null = null;
const container = document.body.appendChild(document.createElement("div"));

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  localStorage.clear();
});

async function mount(sent: Sent[], state: MockState) {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, makeTransport(sent, state), {
    info: constantStore({
      key: LOCAL,
      name: "studio",
      state: "online" as const,
      since: 0,
      canManage: true,
      live: "live" as const,
    }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <QueryClientProvider client={queries}>
        <MachineProvider machine={LOCAL}>
          <VoiceSection />
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
}

async function until(label: string, ok: () => boolean, ms = 2500) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (ok()) return;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
  assert.fail(`timed out waiting for ${label}`);
}

const $ = <T extends Element = HTMLElement>(sel: string) => document.querySelector<T>(sel);

const click = (el: Element | null) =>
  act(async () => {
    assert.ok(el, "expected control to be rendered");
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });

const setInputValue = (el: HTMLInputElement | null, value: string) =>
  act(async () => {
    assert.ok(el, "expected input to be rendered");
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new window.Event("input", { bubbles: true }));
    el.dispatchEvent(new window.Event("change", { bubbles: true }));
  });

const submit = () => click($("[data-voice-submit]"));
const puts = (sent: Sent[]) => sent.filter((s) => s.method === "PUT");

test("lists providers with the default marked, a missing key flagged, and no key anywhere", async () => {
  const sent: Sent[] = [];
  await mount(sent, { list: { providers: [OPENAI, GEMINI, CUSTOM], defaultId: "openai" } });
  await until("rows", () => document.querySelectorAll("[data-voice-provider]").length === 3);

  const openai = $('[data-voice-provider="openai"]')!;
  assert.equal(openai.dataset.voiceDefault, "true");
  assert.ok(openai.querySelector("[data-voice-default-badge]"));
  assert.equal(openai.querySelector("[data-voice-set-default]"), null, "the default offers no make-default");
  assert.equal(openai.querySelector("[data-voice-key]")?.getAttribute("data-voice-key"), "saved");
  assert.match(openai.textContent!, /api\.openai\.com·gpt-transcribe·language: auto/);

  const gemini = $('[data-voice-provider="gemini"]')!;
  assert.equal(gemini.querySelector("[data-voice-key]")?.getAttribute("data-voice-key"), "missing");
  assert.match(gemini.textContent!, /No API key/);
  assert.equal(gemini.querySelector('[data-signal="warn"]')?.textContent, "No API key: add one to use this provider");

  const custom = $('[data-voice-provider="custom"]')!;
  assert.match(custom.textContent!, /Custom \(OpenAI-compatible\)/);
  assert.match(custom.textContent!, /stt\.example\.com·whisper-large-v3·zh/);
  assert.equal(document.querySelectorAll("[data-voice-default-badge]").length, 1);
});

test("adding opens on OpenAI gpt-transcribe and sends the key once, write-only", async () => {
  const sent: Sent[] = [];
  const state: MockState = { list: { providers: [] } };
  await mount(sent, state);
  await until("empty state", () => Boolean($("[data-voice-empty]")));

  await click($("[data-voice-add]"));
  await until("form", () => Boolean($('[data-voice-modal="add"]')));
  assert.equal($<HTMLInputElement>("[data-voice-model-input]")!.value, "gpt-transcribe");
  assert.equal($<HTMLInputElement>("[data-voice-label-input]")!.value, "OpenAI");
  assert.equal($<HTMLInputElement>("[data-voice-language-input]")!.value, "", "the language is detected unless told");
  const key = $<HTMLInputElement>("[data-voice-key-input]")!;
  assert.equal(key.type, "password");
  assert.equal(key.value, "");
  assert.equal($("[data-voice-base-url-input]"), null, "a preset's address is not a field");

  await setInputValue(key, TYPED_KEY);
  await submit();
  await until("saved", () => !$("[data-voice-modal]"));
  assert.deepEqual(puts(sent).at(-1), {
    method: "PUT",
    path: "/api/voice/providers/openai",
    search: "?create=true",
    body: { kind: "openai", label: "OpenAI", baseUrl: "https://api.openai.com/v1", model: "gpt-transcribe", apiKey: TYPED_KEY },
  });
  await until("row", () => Boolean($('[data-voice-provider="openai"]')));
  assert.equal($('[data-voice-provider="openai"]')!.dataset.voiceHasKey, "true");
  assert.ok(!document.body.innerHTML.includes(TYPED_KEY), "the typed key is gone from the page once saved");
});

test("editing shows a saved key as saved and leaves it out of the patch", async () => {
  const sent: Sent[] = [];
  await mount(sent, { list: { providers: [OPENAI, CUSTOM], defaultId: "openai" } });
  await until("rows", () => document.querySelectorAll("[data-voice-provider]").length === 2);

  await click($('[data-voice-edit="custom"]'));
  await until("form", () => Boolean($('[data-voice-modal="edit"]')));
  const form = $('[data-voice-modal="edit"]')!;
  assert.match(form.textContent!, /saved \(enter a new one to replace\)/);
  assert.equal($<HTMLInputElement>("[data-voice-key-input]")!.value, "", "the key field opens empty");
  assert.equal($<HTMLInputElement>("[data-voice-base-url-input]")!.value, "https://stt.example.com/v1");
  assert.equal($<HTMLInputElement>("[data-voice-language-input]")!.value, "zh");

  await setInputValue($<HTMLInputElement>("[data-voice-model-input]"), "whisper-1");
  await submit();
  await until("saved", () => !$("[data-voice-modal]"));
  assert.deepEqual(puts(sent).at(-1)?.body, { model: "whisper-1" });
  assert.equal(puts(sent).at(-1)?.search, "", "a change is not an add");
});

test("moving a provider with a key to another address asks for the key first", async () => {
  const sent: Sent[] = [];
  await mount(sent, { list: { providers: [CUSTOM], defaultId: "custom" } });
  await until("row", () => Boolean($('[data-voice-provider="custom"]')));
  await click($('[data-voice-edit="custom"]'));
  await until("form", () => Boolean($('[data-voice-modal="edit"]')));

  await setInputValue($<HTMLInputElement>("[data-voice-base-url-input]"), "https://other.example.com/v1");
  assert.ok($("[data-voice-key-again]"), "the form says the key is needed again");
  await submit();
  assert.equal(puts(sent).length, 0, "nothing is sent without the key");

  await setInputValue($<HTMLInputElement>("[data-voice-key-input]"), TYPED_KEY);
  assert.equal($("[data-voice-key-again]"), null);
  await submit();
  await until("saved", () => !$("[data-voice-modal]"));
  assert.deepEqual(puts(sent).at(-1)?.body, { baseUrl: "https://other.example.com/v1", apiKey: TYPED_KEY });
});

test("make default and delete go through their own routes and confirmation", async () => {
  const sent: Sent[] = [];
  await mount(sent, { list: { providers: [OPENAI, GEMINI], defaultId: "openai" } });
  await until("rows", () => document.querySelectorAll("[data-voice-provider]").length === 2);

  await click($('[data-voice-set-default="gemini"]'));
  await until("new default", () => $('[data-voice-provider="gemini"]')?.dataset.voiceDefault === "true");
  assert.deepEqual(puts(sent).at(-1), { method: "PUT", path: "/api/voice/default", search: "", body: { id: "gemini" } });

  await click($('[data-voice-delete="gemini"]'));
  await until("confirm", () => Boolean($('[data-voice-delete-confirm="gemini"]')));
  assert.match($('[data-voice-delete-confirm="gemini"]')!.textContent!, /becomes the default/);
  await click($("[data-voice-confirm-delete]"));
  await until("deleted", () => !$('[data-voice-provider="gemini"]'));
  assert.ok(sent.some((s) => s.method === "DELETE" && s.path === "/api/voice/providers/gemini"));
  await until("default passed on", () => $('[data-voice-provider="openai"]')?.dataset.voiceDefault === "true");
});

test("an older device and a refused caller degrade to a note", async () => {
  await mount([], { list: { providers: [] }, listStatus: 404 });
  await until("unsupported", () => Boolean($("[data-voice-unsupported]")));
  await act(async () => root?.unmount());
  root = null;

  await mount([], { list: { providers: [] }, listStatus: 403 });
  await until("forbidden", () => Boolean($("[data-voice-forbidden]")));
  assert.match($("[data-voice-forbidden]")!.textContent!, /need a primary account login on a full device/);
  assert.doesNotMatch($("[data-voice-forbidden]")!.textContent!, /plugins cannot/, "worded by the code, not the server's English");
});

test("adding from a list another device changed is refused, the list is read again, and the next save takes a free id", async () => {
  const sent: Sent[] = [];
  const state: MockState = { list: { providers: [] } };
  await mount(sent, state);
  await until("empty state", () => Boolean($("[data-voice-empty]")));
  // Another device adds OpenAI after this one read the list.
  state.list = { providers: [OPENAI], defaultId: "openai" };

  await click($("[data-voice-add]"));
  await until("form", () => Boolean($('[data-voice-modal="add"]')));
  await setInputValue($<HTMLInputElement>("[data-voice-key-input]"), TYPED_KEY);
  await submit();
  await until("refused", () => Boolean($("[data-voice-save-error]")));
  assert.equal(
    $("[data-voice-save-error]")!.textContent,
    "a provider was just added on another device: the list is up to date now, save again",
  );
  assert.equal(state.list.providers.length, 1, "the other device's provider is not overwritten");
  await until("list read again", () => Boolean($('[data-voice-provider="openai"]')));

  await submit();
  await until("saved", () => !$("[data-voice-modal]"));
  assert.deepEqual(
    puts(sent).map((s) => `${s.path}${s.search}`),
    ["/api/voice/providers/openai?create=true", "/api/voice/providers/openai-2?create=true"],
  );
  await until("both rows", () => document.querySelectorAll("[data-voice-provider]").length === 2);
});

test("a refusal is shown in the reader's language by its code, never as the server's English", async () => {
  i18next.addResourceBundle("zh-CN", "translation", voiceZhCN, true, true);
  await act(async () => {
    await i18next.changeLanguage("zh-CN");
  });
  try {
    const sent: Sent[] = [];
    const state: MockState = {
      list: { providers: [CUSTOM], defaultId: "custom" },
      refuseSave: { status: 400, error: "voice_base_url_not_public", hint: "the base URL must use https:// and a public host name" },
    };
    await mount(sent, state);
    await until("row", () => Boolean($('[data-voice-provider="custom"]')));
    await click($('[data-voice-edit="custom"]'));
    await until("form", () => Boolean($('[data-voice-modal="edit"]')));
    await setInputValue($<HTMLInputElement>("[data-voice-base-url-input]"), "https://stt.internal.example/v1");
    await setInputValue($<HTMLInputElement>("[data-voice-key-input]"), TYPED_KEY);
    await submit();
    await until("refused", () => Boolean($("[data-voice-save-error]")));
    assert.equal(
      $("[data-voice-save-error]")!.textContent,
      voiceZhCN["the base URL must reach a public address, not a local or private one"],
    );
  } finally {
    await act(async () => {
      await i18next.changeLanguage("en");
    });
  }
});
