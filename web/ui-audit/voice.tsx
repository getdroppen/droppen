/*
 * Settings › Voice input (`features/settings/voice/`): the provider list with
 * the four synthetic providers of `web/fixtures/voice.ts`
 * (`?fixture=voice&lang=<lang>`), and with `&form=add|edit` its form open —
 * adding on the OpenAI preset, or editing the custom OpenAI-compatible one.
 */
import { createRoot } from "react-dom/client";
import { VoiceProviderModal } from "@/features/settings/voice/voice-provider-modal";
import { VoiceProvidersView } from "@/features/settings/voice/voice-section";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common";
import { createVoiceProviders, VOICE_CUSTOM_PROVIDER_ID } from "../fixtures/voice";
import { noop } from "./harness";

export async function mountVoice(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const list = createVoiceProviders(createClock(FIXED_NOW_MS));
  const form = query.get("form");
  const editing = list.providers.find((provider) => provider.id === VOICE_CUSTOM_PROVIDER_ID) ?? null;
  createRoot(document.getElementById("root")!).render(
    <div data-fixture-root="" className="@container/settings flex h-full min-h-0 min-w-0 flex-col">
      <VoiceProvidersView
        state={{ kind: "ready", providers: list.providers, defaultId: list.defaultId ?? null }}
        onAdd={noop}
        onEdit={noop}
        onDelete={noop}
        onSetDefault={noop}
      />
      {(form === "add" || form === "edit") && (
        <VoiceProviderModal
          open
          existing={form === "edit" ? editing : null}
          takenIds={new Set(list.providers.map((provider) => provider.id))}
          saving={false}
          error={null}
          onClose={noop}
          onSubmit={noop}
        />
      )}
    </div>,
  );
}
