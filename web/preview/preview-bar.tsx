import { useEffect, useState } from "react";
import type { MockPairingErrorPreset } from "../fixtures/mock-hub";
import type {
  MockConnectionMode,
  MockDiagnostic,
  WriteErrorPreset,
} from "../fixtures/mock-transport";
import {
  getScenarioMeta,
  PREVIEW_SCENARIO_META,
  type PreviewDesktopUpdatePreset,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
} from "../fixtures/scenarios/meta";
import { VOICE_ANSWER_PRESETS, type VoiceAnswerPreset } from "../fixtures/voice";
import type { PreviewLang, PreviewTheme, PreviewViewport } from "./url-state";

const GROUP_LABELS: Record<PreviewScenarioGroup, string> = {
  sessions: "Sessions",
  workspace: "Chat & Workspace",
  settings: "Settings & Accounts",
  states: "Alerts & States",
  cloud: "Cloud & Devices",
  tour: "Product Tour",
};

const GROUPS: readonly PreviewScenarioGroup[] = ["sessions", "workspace", "settings", "states", "cloud", "tour"];

const PAIRING_ERRORS: readonly { id: MockPairingErrorPreset; label: string }[] = [
  { id: "none", label: "None (pairing succeeds)" },
  { id: "tooMany", label: "429 too_many_pairings" },
  { id: "windowClosed", label: "403 pairing_window_closed" },
  { id: "expired", label: "404 pairing expired" },
  { id: "full", label: "429 pairing_full (requires peer POST)" },
  { id: "rate", label: "429 rate limited" },
  { id: "offline", label: "Network error (offline)" },
  { id: "unavailable", label: "503 hub unavailable" },
];

const LANGUAGES: readonly { id: PreviewLang; label: string }[] = [
  { id: "en", label: "English" },
  { id: "zh-CN", label: "简体中文" },
  { id: "zh-TW", label: "繁體中文" },
  { id: "ja", label: "日本語" },
];

const VIEWPORTS: readonly { id: PreviewViewport; label: string }[] = [
  { id: "full", label: "Full" },
  { id: "desktop", label: "1440" },
  { id: "mobile", label: "390" },
];

const CONNECTIONS: readonly { id: MockConnectionMode; label: string }[] = [
  { id: "online", label: "Online" },
  { id: "offline-copy", label: "Offline" },
  { id: "reconnecting", label: "Reconn" },
];

const WRITE_ERRORS: readonly { id: WriteErrorPreset | ""; label: string }[] = [
  { id: "", label: "Off (normal writes)" },
  { id: "403-limited", label: "403 limited_device" },
  { id: "412-stale", label: "412 stale revision" },
  { id: "503-offline", label: "503 machine_offline" },
  { id: "500-internal", label: "500 internal_error" },
];

/** How the next transcription answers: the synthetic transcript, or one of the device's refusals. */
const VOICE_ANSWERS: readonly { id: VoiceAnswerPreset; label: string }[] = VOICE_ANSWER_PRESETS.map((id) => ({
  id,
  label: id === "text" ? "Transcript (normal)" : id,
}));

const UPDATE_PRESETS: readonly { id: PreviewDesktopUpdatePreset; label: string }[] = [
  { id: "ready", label: "Ready (0.2.154)" },
  { id: "downloading", label: "Downloading (64%)" },
  { id: "idle", label: "Up to date" },
  { id: "checking", label: "Checking" },
  { id: "installing", label: "Installing" },
  { id: "restarting", label: "Restarting" },
  { id: "long-notes", label: "Long release notes" },
  { id: "translocated", label: "Translocated" },
  { id: "package", label: "Package install" },
  { id: "problem-signature", label: "Signature error" },
];

export interface PreviewBarProps {
  scenarioId: PreviewScenarioId;
  theme: PreviewTheme;
  lang: PreviewLang;
  viewport: PreviewViewport;
  connectionMode: MockConnectionMode;
  armedWriteError: WriteErrorPreset | null;
  voiceAnswer: VoiceAnswerPreset;
  desktopUpdatePreset: PreviewDesktopUpdatePreset | null;
  cloudHubOnline: boolean;
  cloudView: "shell" | "pairing" | "signIn" | null;
  cloudPairingError: MockPairingErrorPreset;
  diagnostics: readonly MockDiagnostic[];
  currentRoute: string;
  onSelectScenario: (id: PreviewScenarioId) => void;
  onResetScenario: () => void;
  onChangeTheme: (theme: PreviewTheme) => void;
  onChangeLang: (lang: PreviewLang) => void;
  onChangeViewport: (viewport: PreviewViewport) => void;
  onChangeConnection: (mode: MockConnectionMode) => void;
  onChangeWriteError: (preset: WriteErrorPreset | null) => void;
  onChangeVoiceAnswer: (preset: VoiceAnswerPreset) => void;
  onChangeDesktopUpdatePreset: (preset: PreviewDesktopUpdatePreset) => void;
  onChangeCloudHubOnline: (online: boolean) => void;
  onChangeCloudPairingError: (preset: MockPairingErrorPreset) => void;
  onNavigateCloudPage: (page: "devices" | "account") => void;
  onClearDiagnostics: () => void;
  onTriggerStream: () => void;
  onTriggerPermission: (kind: "claude" | "acp") => void;
  onTriggerQuestion: () => void;
  onTriggerQueue: () => void;
  onTriggerRotation: () => void;
  onCopyLink: () => Promise<boolean>;
}

/** Match Alt+P across keyboard layouts, including macOS where Option+P yields `π`. */
export function isPreviewToggleShortcut(
  event: Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "code">,
): boolean {
  return event.altKey && !event.ctrlKey && !event.metaKey && event.code === "KeyP";
}

/**
 * Non-intrusive floating scenario switcher & live trigger panel for
 * `pnpm dev:preview`. Collapsed by default to a 28px bottom-right pill
 * (`Alt+P` toggles).
 */
export function PreviewBar({
  scenarioId,
  theme,
  lang,
  viewport,
  connectionMode,
  armedWriteError,
  voiceAnswer,
  desktopUpdatePreset,
  cloudHubOnline,
  cloudView,
  cloudPairingError,
  diagnostics,
  currentRoute,
  onSelectScenario,
  onResetScenario,
  onChangeTheme,
  onChangeLang,
  onChangeViewport,
  onChangeConnection,
  onChangeWriteError,
  onChangeVoiceAnswer,
  onChangeDesktopUpdatePreset,
  onChangeCloudHubOnline,
  onChangeCloudPairingError,
  onNavigateCloudPage,
  onClearDiagnostics,
  onTriggerStream,
  onTriggerPermission,
  onTriggerQuestion,
  onTriggerQueue,
  onTriggerRotation,
  onCopyLink,
}: PreviewBarProps) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const meta = getScenarioMeta(scenarioId);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (isPreviewToggleShortcut(event)) {
        event.preventDefault();
        setOpen((prev) => !prev);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const handleCopy = async () => {
    const ok = await onCopyLink();
    if (!ok) return;
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };

  const framed = viewport !== "full";
  const isCloudScenario = meta.cloud === true;
  const dotState =
    diagnostics.length > 0 || armedWriteError
      ? "warn"
      : isCloudScenario
        ? cloudHubOnline
          ? "online"
          : "offline-copy"
        : connectionMode;

  if (!open) {
    return (
      <div className="dp-preview-root" data-preview-bar="collapsed" data-framed={framed ? "true" : "false"}>
        <button
          type="button"
          className="dp-preview-pill"
          aria-expanded="false"
          aria-label="Open preview scenario switcher"
          onClick={() => setOpen(true)}
        >
          <span
            className="dp-preview-dot"
            data-state={dotState}
            aria-hidden="true"
          />
          <span>{meta.label}</span>
          {diagnostics.length > 0 && (
            <span className="dp-preview-diag-badge" data-diagnostics-count={diagnostics.length}>
              {diagnostics.length} diag
            </span>
          )}
          {viewport !== "full" && <span className="dp-preview-kbd">{viewport === "mobile" ? "390" : "1440"}</span>}
          <span className="dp-preview-kbd">Alt+P</span>
        </button>
      </div>
    );
  }

  return (
    <aside
      className="dp-preview-root"
      data-preview-bar="open"
      data-framed={framed ? "true" : "false"}
      aria-label="Preview controls"
    >
      <div className="dp-preview-drawer">
        <div className="dp-preview-head">
          <span className="dp-preview-head-title">
            <span
              className="dp-preview-dot"
              data-state={dotState}
              aria-hidden="true"
            />
            <span>Preview</span>
          </span>
          <button
            type="button"
            className="dp-preview-icon-btn"
            aria-label="Collapse preview controls"
            onClick={() => setOpen(false)}
          >
            Hide
          </button>
        </div>
        <div className="dp-preview-body">
          <label className="dp-preview-field">
            <span className="dp-preview-label">Scenario ({PREVIEW_SCENARIO_META.length})</span>
            <select
              className="dp-preview-select"
              aria-label="Preview scenario"
              value={scenarioId}
              onChange={(e) => onSelectScenario(e.target.value as PreviewScenarioId)}
            >
              {GROUPS.map((group) => (
                <optgroup key={group} label={GROUP_LABELS[group]}>
                  {PREVIEW_SCENARIO_META.filter((s) => s.group === group).map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.label}
                    </option>
                  ))}
                </optgroup>
              ))}
            </select>
            <p className="dp-preview-desc">{meta.description}</p>
          </label>

          <div className="dp-preview-row">
            <div className="dp-preview-field">
              <span className="dp-preview-label">Theme</span>
              <div className="dp-preview-seg" role="group" aria-label="Preview theme">
                <button
                  type="button"
                  className="dp-preview-seg-btn"
                  data-active={theme === "light" ? "true" : "false"}
                  onClick={() => onChangeTheme("light")}
                >
                  Light
                </button>
                <button
                  type="button"
                  className="dp-preview-seg-btn"
                  data-active={theme === "dark" ? "true" : "false"}
                  onClick={() => onChangeTheme("dark")}
                >
                  Dark
                </button>
              </div>
            </div>

            <label className="dp-preview-field">
              <span className="dp-preview-label">Language</span>
              <select
                className="dp-preview-select"
                aria-label="Preview language"
                value={lang}
                onChange={(e) => onChangeLang(e.target.value as PreviewLang)}
              >
                {LANGUAGES.map((entry) => (
                  <option key={entry.id} value={entry.id}>
                    {entry.label}
                  </option>
                ))}
              </select>
            </label>
          </div>

          <div className="dp-preview-row">
            <div className="dp-preview-field">
              <span className="dp-preview-label">Viewport</span>
              <div className="dp-preview-seg dp-preview-seg-3" role="group" aria-label="Preview viewport">
                {VIEWPORTS.map((vp) => (
                  <button
                    key={vp.id}
                    type="button"
                    className="dp-preview-seg-btn"
                    data-active={viewport === vp.id ? "true" : "false"}
                    onClick={() => onChangeViewport(vp.id)}
                  >
                    {vp.label}
                  </button>
                ))}
              </div>
            </div>

            {isCloudScenario ? (
              <div className="dp-preview-field">
                <span className="dp-preview-label">Hub link</span>
                <div className="dp-preview-seg" role="group" aria-label="Mock hub availability">
                  <button
                    type="button"
                    className="dp-preview-seg-btn"
                    data-active={cloudHubOnline ? "true" : "false"}
                    onClick={() => onChangeCloudHubOnline(true)}
                  >
                    Online
                  </button>
                  <button
                    type="button"
                    className="dp-preview-seg-btn"
                    data-active={!cloudHubOnline ? "true" : "false"}
                    onClick={() => onChangeCloudHubOnline(false)}
                  >
                    Offline
                  </button>
                </div>
              </div>
            ) : (
              <div className="dp-preview-field">
                <span className="dp-preview-label">Connection</span>
                <div className="dp-preview-seg dp-preview-seg-3" role="group" aria-label="Mock connection mode">
                  {CONNECTIONS.map((conn) => (
                    <button
                      key={conn.id}
                      type="button"
                      className="dp-preview-seg-btn"
                      data-active={connectionMode === conn.id ? "true" : "false"}
                      onClick={() => onChangeConnection(conn.id)}
                    >
                      {conn.label}
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>

          {desktopUpdatePreset !== null && (
            <label className="dp-preview-field">
              <span className="dp-preview-label">Desktop update state</span>
              <select
                className="dp-preview-select"
                aria-label="Desktop update state"
                value={desktopUpdatePreset}
                onChange={(e) => onChangeDesktopUpdatePreset(e.target.value as PreviewDesktopUpdatePreset)}
              >
                {UPDATE_PRESETS.map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.label}
                  </option>
                ))}
              </select>
            </label>
          )}

          {isCloudScenario ? (
            <div className="dp-preview-section">
              <span className="dp-preview-label">Cloud controls</span>
              {cloudView === "shell" && (
                <div className="dp-preview-row">
                  <button
                    type="button"
                    className="dp-preview-chip"
                    onClick={() => onNavigateCloudPage("devices")}
                  >
                    My devices
                  </button>
                  <button
                    type="button"
                    className="dp-preview-chip"
                    onClick={() => onNavigateCloudPage("account")}
                  >
                    Account
                  </button>
                </div>
              )}
              {cloudView === "pairing" && (
                <label className="dp-preview-field">
                  <span className="dp-preview-label">Pairing error</span>
                  <select
                    className="dp-preview-select"
                    aria-label="Mock pairing error"
                    value={cloudPairingError}
                    onChange={(e) => onChangeCloudPairingError(e.target.value as MockPairingErrorPreset)}
                  >
                    {PAIRING_ERRORS.map((item) => (
                      <option key={item.id} value={item.id}>
                        {item.label}
                      </option>
                    ))}
                  </select>
                </label>
              )}
            </div>
          ) : (
            <div className="dp-preview-section">
              <span className="dp-preview-label">Live triggers</span>
              <div className="dp-preview-trigger-grid">
                <button type="button" className="dp-preview-chip" onClick={onTriggerStream}>
                  Stream reply
                </button>
                <button type="button" className="dp-preview-chip" onClick={() => onTriggerPermission("claude")}>
                  Permission
                </button>
                <button type="button" className="dp-preview-chip" onClick={() => onTriggerPermission("acp")}>
                  ACP perm
                </button>
                <button type="button" className="dp-preview-chip" onClick={onTriggerQuestion}>
                  Question
                </button>
                <button type="button" className="dp-preview-chip" onClick={onTriggerQueue}>
                  Queue msg
                </button>
                <button type="button" className="dp-preview-chip" onClick={onTriggerRotation}>
                  Quota rotate
                </button>
              </div>
              <label className="dp-preview-field">
                <span className="dp-preview-label">
                  Next write error{armedWriteError ? " (armed)" : ""}
                </span>
                <select
                  className="dp-preview-select"
                  aria-label="Inject next write error"
                  value={armedWriteError ?? ""}
                  onChange={(e) => {
                    const raw = e.target.value;
                    onChangeWriteError(raw ? (raw as WriteErrorPreset) : null);
                  }}
                >
                  {WRITE_ERRORS.map((item) => (
                    <option key={item.id || "off"} value={item.id}>
                      {item.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="dp-preview-field">
                <span className="dp-preview-label">Voice answer</span>
                <select
                  className="dp-preview-select"
                  aria-label="Voice transcription answer"
                  value={voiceAnswer}
                  onChange={(e) => onChangeVoiceAnswer(e.target.value as VoiceAnswerPreset)}
                >
                  {VOICE_ANSWERS.map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          )}

          {diagnostics.length > 0 && (
            <div className="dp-preview-section" data-testid="preview-diagnostics">
              <div className="dp-preview-diag-head">
                <span className="dp-preview-label">Mock diagnostics ({diagnostics.length})</span>
                <button type="button" className="dp-preview-diag-clear" onClick={onClearDiagnostics}>
                  Clear
                </button>
              </div>
              <div className="dp-preview-diag-list" role="log" aria-live="polite">
                {diagnostics.map((item) => (
                  <div key={item.id} className="dp-preview-diag-item">
                    <span className="dp-preview-diag-kind">[{item.kind}]</span>
                    <span>{item.message}</span>
                  </div>
                ))}
              </div>
            </div>
          )}

          <div className="dp-preview-route" title={currentRoute}>
            {currentRoute}
          </div>

          <div className="dp-preview-actions">
            <button type="button" className="dp-preview-btn" onClick={onResetScenario}>
              Reset state
            </button>
            <button type="button" className="dp-preview-btn" onClick={() => void handleCopy()}>
              {copied ? "Copied link" : "Copy link"}
            </button>
          </div>
        </div>
      </div>
    </aside>
  );
}
