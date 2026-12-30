/*
 * Settings › Voice input: the speech-to-text providers voice input sends its
 * recordings to (`/api/voice/*`). Exports the pure view (`VoiceProvidersView`)
 * for the render tests and the connected section (`VoiceSection`).
 */
import { PlusIcon } from "@phosphor-icons/react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { SETTINGS_PROSE_MAX_WIDTH, SETTING_LABEL_CLASS, SettingsColumn, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { SettingsPage } from "@/features/settings/settings-page";
import { cn } from "@/lib/cn";
import { voiceErrorText } from "./voice-errors";
import {
  MAX_VOICE_PROVIDERS,
  presetOf,
  voiceHost,
  type VoiceProviderInfo,
  type VoiceProviderUpdate,
} from "./voice-model";
import { usePresetName, VoiceProviderModal } from "./voice-provider-modal";
import {
  useDeleteVoiceProvider,
  useSaveVoiceProvider,
  useSetDefaultVoiceProvider,
  useVoiceProviders,
  type VoiceProvidersQueryResult,
} from "./use-voice-providers";

export interface VoiceProvidersViewProps {
  state:
    | { kind: "loading" }
    | { kind: "unsupported" }
    | { kind: "forbidden"; message: string }
    | { kind: "error"; message: string }
    | { kind: "ready"; providers: readonly VoiceProviderInfo[]; defaultId: string | null };
  busyIds?: ReadonlySet<string>;
  rowErrors?: Readonly<Record<string, string>>;
  onRetry?: () => void;
  onAdd: () => void;
  onEdit: (provider: VoiceProviderInfo) => void;
  onDelete: (provider: VoiceProviderInfo) => void;
  onSetDefault: (provider: VoiceProviderInfo) => void;
}

function VoiceProviderRow({
  provider,
  isDefault,
  busy,
  error,
  onEdit,
  onDelete,
  onSetDefault,
}: {
  provider: VoiceProviderInfo;
  isDefault: boolean;
  busy: boolean;
  error: string | null;
  onEdit: () => void;
  onDelete: () => void;
  onSetDefault: () => void;
}) {
  const { t } = useTranslation();
  const presetName = usePresetName();
  const preset = presetOf(provider);
  return (
    <li
      data-voice-provider={provider.id}
      data-voice-default={isDefault ? "true" : "false"}
      data-voice-has-key={provider.hasKey ? "true" : "false"}
      className="flex min-w-0 flex-col gap-2 rounded-md border border-border-card bg-card shadow-card p-3"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <span className={cn(SETTING_LABEL_CLASS, "min-w-0 truncate")}>{provider.label}</span>
        <Badge variant="outline">{presetName(preset)}</Badge>
        {isDefault && <Badge data-voice-default-badge="">{t("default")}</Badge>}
      </div>
      <div className="flex min-w-0 flex-wrap items-center gap-x-1.5 font-mono text-2xs leading-4 text-faint">
        <span className="min-w-0 truncate" title={provider.baseUrl}>
          {voiceHost(provider.baseUrl)}
        </span>
        <span aria-hidden="true">·</span>
        <span className="min-w-0 truncate">{provider.model}</span>
        <span aria-hidden="true">·</span>
        <span>{provider.language ?? t("language: auto")}</span>
      </div>
      <div data-voice-key={provider.hasKey ? "saved" : "missing"}>
        {provider.hasKey ? (
          <SettingsNote tone="ok" mono={false} className="text-xs">
            {t("API key saved")}
          </SettingsNote>
        ) : (
          <SettingsNote tone="warn" mono={false} className="text-xs">
            {t("No API key: add one to use this provider")}
          </SettingsNote>
        )}
      </div>
      {error && (
        <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
          {error}
        </SettingsNote>
      )}
      <div className="flex flex-wrap items-center gap-1.5 border-t border-border pt-2">
        {!isDefault && (
          <Button data-voice-set-default={provider.id} disabled={busy} onClick={onSetDefault}>
            {t("make default")}
          </Button>
        )}
        <Button data-voice-edit={provider.id} disabled={busy} onClick={onEdit}>
          {t("edit…")}
        </Button>
        <Button variant="ghost" data-voice-delete={provider.id} disabled={busy} onClick={onDelete} className="ml-auto">
          {t("delete…")}
        </Button>
      </div>
    </li>
  );
}

export function VoiceProvidersView({
  state,
  busyIds = new Set(),
  rowErrors = {},
  onRetry,
  onAdd,
  onEdit,
  onDelete,
  onSetDefault,
}: VoiceProvidersViewProps) {
  const { t } = useTranslation();
  const addButton = (disabled = false) => (
    <Button variant="secondary" data-voice-add="" disabled={disabled} onClick={onAdd} className="w-fit">
      <PlusIcon className="size-3.5" />
      {t("add provider")}
    </Button>
  );
  return (
    <SettingsPage>
      <div data-voice-section="">
        <SettingsColumn className="flex flex-col gap-3">
          <SettingsHint>
            {t("Voice input turns what you say into text with a speech-to-text provider; the default one is used. API keys are kept on this device and never shown again.")}
          </SettingsHint>

          {state.kind === "loading" && (
            <p data-voice-loading="" className="font-mono text-2xs text-faint">
              {t("loading…")}
            </p>
          )}

          {state.kind === "unsupported" && (
            <div data-voice-unsupported="">
              <SettingsNote as="p" tone="faint" mono={false} className={cn("text-xs", SETTINGS_PROSE_MAX_WIDTH)}>
                {t("This device’s Droppen version does not support voice input yet. Update Droppen on the device to set it up.")}
              </SettingsNote>
            </div>
          )}

          {state.kind === "forbidden" && (
            <div data-voice-forbidden="">
              <SettingsNote as="p" tone="warn" mono={false} className={cn("text-xs", SETTINGS_PROSE_MAX_WIDTH)}>
                {state.message || t("Voice input settings need a primary account login on a full device.")}
              </SettingsNote>
            </div>
          )}

          {state.kind === "error" && (
            <div data-voice-error="" className="flex flex-wrap items-center gap-2">
              <SettingsNote as="span" tone="danger" mono={false} className="text-xs">
                {state.message}
              </SettingsNote>
              {onRetry && <Button onClick={onRetry}>{t("retry")}</Button>}
            </div>
          )}

          {state.kind === "ready" &&
            (state.providers.length > 0 ? (
              <>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  {addButton(state.providers.length >= MAX_VOICE_PROVIDERS)}
                  {state.providers.length >= MAX_VOICE_PROVIDERS && (
                    <span className="font-mono text-2xs text-faint">
                      {t("limit reached ({{n}} providers)", { n: MAX_VOICE_PROVIDERS })}
                    </span>
                  )}
                </div>
                <ul data-voice-list="" className="flex flex-col gap-2.5">
                  {state.providers.map((provider) => (
                    <VoiceProviderRow
                      key={provider.id}
                      provider={provider}
                      isDefault={provider.id === state.defaultId}
                      busy={busyIds.has(provider.id)}
                      error={rowErrors[provider.id] ?? null}
                      onEdit={() => onEdit(provider)}
                      onDelete={() => onDelete(provider)}
                      onSetDefault={() => onSetDefault(provider)}
                    />
                  ))}
                </ul>
              </>
            ) : (
              <div data-voice-empty="" className="flex flex-col items-start gap-2.5 rounded-md border border-border bg-card p-3 md:p-4">
                <p className={cn("text-xs leading-[18px] text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
                  {t("No voice providers yet. Add OpenAI, OpenRouter, Gemini, Fish Audio or an OpenAI-compatible address to use voice input.")}
                </p>
                {addButton()}
              </div>
            ))}
        </SettingsColumn>
      </div>
    </SettingsPage>
  );
}

/** The confirmation before a provider and its key are removed. */
export function VoiceDeleteDialog({
  provider,
  isDefault,
  deleting,
  error,
  onClose,
  onConfirm,
}: {
  provider: VoiceProviderInfo | null;
  isDefault: boolean;
  deleting: boolean;
  error: string | null;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={provider !== null} onOpenChange={(open) => !open && onClose()}>
      <DialogContent title={t("Delete voice provider")} closeLabel={t("close")}>
        {provider && (
          <div data-voice-delete-confirm={provider.id} className="flex flex-col gap-3">
            <p className="text-xs leading-[18px] text-muted">
              {t("Delete {{name}}? Its API key is removed from this device at once.", { name: provider.label })}
              {isDefault && <> {t("The oldest provider left becomes the default.")}</>}
            </p>
            {error && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
                {error}
              </SettingsNote>
            )}
            <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
              <Button disabled={deleting} onClick={onClose}>
                {t("cancel")}
              </Button>
              <Button variant="danger" data-voice-confirm-delete="" disabled={deleting} onClick={onConfirm}>
                {deleting ? t("deleting…") : t("delete")}
              </Button>
            </div>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

function viewState(isPending: boolean, error: unknown, data: VoiceProvidersQueryResult | undefined): VoiceProvidersViewProps["state"] {
  if (isPending && !data) return { kind: "loading" };
  if (error) return { kind: "error", message: voiceErrorText(error) };
  if (!data) return { kind: "loading" };
  if (data.status === "unsupported") return { kind: "unsupported" };
  if (data.status === "forbidden") return { kind: "forbidden", message: data.message };
  return { kind: "ready", providers: data.list.providers, defaultId: data.list.defaultId ?? null };
}

export function VoiceSection() {
  const query = useVoiceProviders();
  const save = useSaveVoiceProvider();
  const remove = useDeleteVoiceProvider();
  const setDefault = useSetDefaultVoiceProvider();

  const [modal, setModal] = useState<{ open: boolean; existing: VoiceProviderInfo | null }>({ open: false, existing: null });
  const [modalError, setModalError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<VoiceProviderInfo | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [rowErrors, setRowErrors] = useState<Readonly<Record<string, string>>>({});

  const state = viewState(query.isPending, query.error, query.data);
  const providers = state.kind === "ready" ? state.providers : [];
  const defaultId = state.kind === "ready" ? state.defaultId : null;
  const takenIds = useMemo(() => new Set(providers.map((provider) => provider.id)), [providers]);

  const handleSave = (id: string, body: VoiceProviderUpdate) => {
    setModalError(null);
    save.mutate(
      { id, body, create: modal.existing === null },
      {
        onSuccess: () => setModal({ open: false, existing: null }),
        onError: (err) => setModalError(voiceErrorText(err)),
      },
    );
  };

  const handleSetDefault = (provider: VoiceProviderInfo) => {
    setRowErrors((prev) => {
      if (!(provider.id in prev)) return prev;
      const next = { ...prev };
      delete next[provider.id];
      return next;
    });
    setBusyIds((prev) => new Set(prev).add(provider.id));
    setDefault.mutate(provider.id, {
      onError: (err) => setRowErrors((prev) => ({ ...prev, [provider.id]: voiceErrorText(err) })),
      onSettled: () =>
        setBusyIds((prev) => {
          const next = new Set(prev);
          next.delete(provider.id);
          return next;
        }),
    });
  };

  const handleConfirmDelete = () => {
    if (!deleting) return;
    setDeleteError(null);
    remove.mutate(deleting.id, {
      onSuccess: () => setDeleting(null),
      onError: (err) => setDeleteError(voiceErrorText(err)),
    });
  };

  return (
    <>
      <VoiceProvidersView
        state={state}
        busyIds={busyIds}
        rowErrors={rowErrors}
        onRetry={() => void query.refetch()}
        onAdd={() => {
          setModalError(null);
          setModal({ open: true, existing: null });
        }}
        onEdit={(provider) => {
          setModalError(null);
          setModal({ open: true, existing: provider });
        }}
        onDelete={(provider) => {
          setDeleteError(null);
          setDeleting(provider);
        }}
        onSetDefault={handleSetDefault}
      />
      <VoiceProviderModal
        open={modal.open}
        existing={modal.existing}
        takenIds={takenIds}
        saving={save.isPending}
        error={modalError}
        onClose={() => {
          if (!save.isPending) setModal({ open: false, existing: null });
        }}
        onSubmit={handleSave}
      />
      <VoiceDeleteDialog
        provider={deleting}
        isDefault={deleting !== null && deleting.id === defaultId}
        deleting={remove.isPending}
        error={deleteError}
        onClose={() => {
          if (!remove.isPending) setDeleting(null);
        }}
        onConfirm={handleConfirmDelete}
      />
    </>
  );
}
