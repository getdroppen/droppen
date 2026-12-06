import { useEffect, useState } from "react";
import {
  getScenarioMeta,
  PREVIEW_SCENARIO_META,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
} from "../fixtures/scenarios/meta";
import type { PreviewLang, PreviewTheme } from "./url-state";

const GROUP_LABELS: Record<PreviewScenarioGroup, string> = {
  workspace: "Workspace",
  settings: "Settings",
  states: "States",
};

const GROUPS: readonly PreviewScenarioGroup[] = ["workspace", "settings", "states"];

const LANGUAGES: readonly { id: PreviewLang; label: string }[] = [
  { id: "en", label: "English" },
  { id: "zh-CN", label: "简体中文" },
  { id: "zh-TW", label: "繁體中文" },
  { id: "ja", label: "日本語" },
];

export interface PreviewBarProps {
  scenarioId: PreviewScenarioId;
  theme: PreviewTheme;
  lang: PreviewLang;
  currentRoute: string;
  onSelectScenario: (id: PreviewScenarioId) => void;
  onResetScenario: () => void;
  onChangeTheme: (theme: PreviewTheme) => void;
  onChangeLang: (lang: PreviewLang) => void;
  onCopyLink: () => Promise<boolean>;
}

/** Match Alt+P across keyboard layouts, including macOS where Option+P yields `π`. */
export function isPreviewToggleShortcut(
  event: Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "code">,
): boolean {
  return event.altKey && !event.ctrlKey && !event.metaKey && event.code === "KeyP";
}

/**
 * Non-intrusive floating scenario switcher for `pnpm dev:preview`.
 * Collapsed by default to a 28px bottom-right pill (`Alt+P` toggles).
 */
export function PreviewBar({
  scenarioId,
  theme,
  lang,
  currentRoute,
  onSelectScenario,
  onResetScenario,
  onChangeTheme,
  onChangeLang,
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

  if (!open) {
    return (
      <div className="dp-preview-root" data-preview-bar="collapsed">
        <button
          type="button"
          className="dp-preview-pill"
          aria-expanded="false"
          aria-label="Open preview scenario switcher"
          onClick={() => setOpen(true)}
        >
          <span className="dp-preview-dot" aria-hidden="true" />
          <span>{meta.label}</span>
          <span className="dp-preview-kbd">Alt+P</span>
        </button>
      </div>
    );
  }

  return (
    <aside className="dp-preview-root" data-preview-bar="open" aria-label="Preview controls">
      <div className="dp-preview-drawer">
        <div className="dp-preview-head">
          <span className="dp-preview-head-title">
            <span className="dp-preview-dot" aria-hidden="true" />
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
            <span className="dp-preview-label">Scenario</span>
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
