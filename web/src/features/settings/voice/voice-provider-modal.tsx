/*
 * Add / edit form for a speech-to-text provider (`PUT /api/voice/providers/{id}`).
 *
 * The key field is write-only: it opens empty, a saved key shows as "saved",
 * and the request carries `apiKey` only when something was typed. Editing
 * sends only the fields that changed.
 */
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SelectField } from "@/components/ui/select";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { useUnsavedState } from "@/lib/unsaved-state";
import {
  buildVoicePatch,
  hasVoiceDraftErrors,
  hasVoicePatchChanges,
  initialVoiceDraft,
  switchVoicePreset,
  VOICE_PRESETS,
  voiceDraftErrors,
  voiceIdFor,
  voicePreset,
  type VoiceBaseUrlError,
  type VoiceFormDraft,
  type VoicePresetId,
  type VoiceProviderInfo,
  type VoiceProviderUpdate,
} from "./voice-model";

const DIALOG_WIDTH = "w-[min(30rem,calc(100vw-2rem))]";

export interface VoiceProviderModalProps {
  open: boolean;
  /** `null` to add one; the provider being edited otherwise. */
  existing: VoiceProviderInfo | null;
  /** Ids in use, so a new provider gets a free one. */
  takenIds: ReadonlySet<string>;
  saving: boolean;
  error: string | null;
  onClose: () => void;
  onSubmit: (id: string, body: VoiceProviderUpdate) => void;
}

export function VoiceProviderModal(props: VoiceProviderModalProps) {
  const { open, existing, onClose } = props;
  const { t } = useTranslation();
  const title = existing ? t("Edit voice provider · {{name}}", { name: existing.label }) : t("Add voice provider");
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onClose()}>
      <DialogContent title={title} closeLabel={t("close")} className={DIALOG_WIDTH}>
        {open && <VoiceProviderForm key={existing ? `edit:${existing.id}` : "new"} {...props} />}
      </DialogContent>
    </Dialog>
  );
}

/** A preset's name as the form shows it. */
export function usePresetName() {
  const { t } = useTranslation();
  return (id: VoicePresetId) => (id === "custom" ? t("Custom (OpenAI-compatible)") : voicePreset(id).label);
}

function VoiceProviderForm({ existing, takenIds, saving, error, onClose, onSubmit }: VoiceProviderModalProps) {
  useUnsavedState("settings-form", true);
  const { t } = useTranslation();
  const presetName = usePresetName();
  const [draft, setDraft] = useState<VoiceFormDraft>(() => initialVoiceDraft(existing));
  const [touched, setTouched] = useState(false);
  const isEdit = existing !== null;
  const preset = voicePreset(draft.preset);
  const errors = voiceDraftErrors(draft, existing);
  const patch = buildVoicePatch(draft, existing);
  // Errors on fields not yet typed in show on the first submit.
  const canSubmit = !saving && (!isEdit || hasVoicePatchChanges(patch));
  const show = (field: keyof VoiceFormDraft) => touched || draft[field] !== initialVoiceDraft(existing, draft.preset)[field];
  const set = (field: keyof VoiceFormDraft) => (event: React.ChangeEvent<HTMLInputElement>) => {
    const value = event.target.value;
    setDraft((prev) => ({ ...prev, [field]: value }));
  };

  const baseUrlText: Record<VoiceBaseUrlError, string> = {
    empty: t("enter the provider's base URL"),
    invalid: t("enter a URL such as https://stt.example.com/v1"),
    https: t("the base URL must start with https://"),
    credentials: t("put the key in the API key field, not in the URL"),
    query: t("leave out the query string and fragment"),
  };

  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    setTouched(true);
    if (!canSubmit || hasVoiceDraftErrors(errors)) return;
    onSubmit(existing ? existing.id : voiceIdFor(draft.preset, takenIds), patch);
  };

  return (
    <form data-voice-modal={isEdit ? "edit" : "add"} onSubmit={handleSubmit} className="flex flex-col gap-3">
      {isEdit ? (
        <div className="flex flex-wrap items-center gap-2 border-b border-border pb-2.5 text-2xs text-faint">
          <span>{t("provider")}</span>
          <Badge variant="outline">{presetName(draft.preset)}</Badge>
          <span className="ml-2">{t("id")}</span>
          <span className="font-mono text-fg">{existing.id}</span>
        </div>
      ) : (
        <SettingField label={t("provider")}>
          <SelectField<VoicePresetId>
            data-voice-preset-select=""
            aria-label={t("provider")}
            value={draft.preset}
            onValueChange={(next) => setDraft((prev) => switchVoicePreset(prev, next))}
            options={VOICE_PRESETS.map((item) => ({ value: item.id, label: presetName(item.id) }))}
          />
        </SettingField>
      )}

      <SettingField label={t("display name")}>
        <Input
          data-voice-label-input=""
          value={draft.label}
          onChange={set("label")}
          placeholder={draft.preset === "custom" ? t("My speech server") : preset.label}
          autoComplete="off"
          spellCheck={false}
        />
        {errors.label && show("label") && (
          <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
            {t("enter a name of at most 64 bytes, on one line")}
          </SettingsNote>
        )}
      </SettingField>

      {draft.preset === "custom" && (
        <SettingField label={t("base URL (OpenAI-compatible)")} hint={t("· https:// and a public address")}>
          <Input
            data-voice-base-url-input=""
            value={draft.baseUrl}
            onChange={set("baseUrl")}
            placeholder="https://stt.example.com/v1"
            autoComplete="off"
            spellCheck={false}
            className="font-mono"
          />
          {errors.baseUrl && show("baseUrl") && (
            <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
              {baseUrlText[errors.baseUrl]}
            </SettingsNote>
          )}
        </SettingField>
      )}

      <SettingField
        label={t("api key")}
        hint={existing?.hasKey ? t("· saved (enter a new one to replace)") : undefined}
      >
        <Input
          data-voice-key-input=""
          type="password"
          value={draft.apiKey}
          onChange={set("apiKey")}
          placeholder={existing?.hasKey ? "••••••••" : preset.keyPlaceholder}
          autoComplete="new-password"
          spellCheck={false}
          className="font-mono"
        />
        {errors.keyAgain ? (
          <div data-voice-key-again="">
            <SettingsNote as="p" tone="warn" mono={false} className="text-2xs">
              {t("enter the API key again: a saved key is only sent to the address it was saved for")}
            </SettingsNote>
          </div>
        ) : errors.apiKey ? (
          <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
            {t("an API key is one word without spaces")}
          </SettingsNote>
        ) : (
          !existing?.hasKey && (
            <SettingsHint className="text-2xs leading-4">
              {t("without a key this provider cannot transcribe; you can add it later")}
            </SettingsHint>
          )
        )}
      </SettingField>

      <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)] gap-2 max-md:grid-cols-1">
        <SettingField label={t("model")}>
          <Input
            data-voice-model-input=""
            value={draft.model}
            onChange={set("model")}
            placeholder={preset.model || "whisper-1"}
            autoComplete="off"
            spellCheck={false}
            className="font-mono"
          />
          {errors.model && show("model") && (
            <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
              {t("enter the model name: letters, digits and . _ : / - only")}
            </SettingsNote>
          )}
        </SettingField>
        <SettingField label={t("language hint")} hint={t("· optional")}>
          <Input
            data-voice-language-input=""
            value={draft.language}
            onChange={set("language")}
            placeholder={t("detect automatically")}
            autoComplete="off"
            spellCheck={false}
            className="font-mono"
          />
          {errors.language ? (
            <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
              {t("use a language code such as zh or en-US, or leave it empty")}
            </SettingsNote>
          ) : (
            <SettingsHint className="text-2xs leading-4">{t("a code such as zh or en-US")}</SettingsHint>
          )}
        </SettingField>
      </div>

      <SettingsHint className="border-t border-border pt-2.5">
        {t("Recordings go from this device to the provider. The key is kept on this device and never shown again.")}
      </SettingsHint>

      {error && (
        <div data-voice-save-error="">
          <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
            {error}
          </SettingsNote>
        </div>
      )}

      <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
        <Button disabled={saving} onClick={onClose}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" data-voice-submit="" disabled={!canSubmit}>
          {saving ? t("saving…") : isEdit ? t("save changes") : t("add provider")}
        </Button>
      </div>
    </form>
  );
}
