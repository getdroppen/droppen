/**
 * Synthetic `window.__droppenDesktop` bridge for previewing Desktop app
 * settings (`Settings → Desktop app`) and the `/updates` view without running
 * Tauri or touching real OS login items / update services.
 */
import type { UpdateStatus } from "@/app/desktop-update";
import type { DesktopSettingsState } from "@/lib/desktop-app";

export type DesktopUpdatePreset =
  | "ready"
  | "downloading"
  | "idle"
  | "translocated"
  | "package"
  | "problem-signature";

export interface MockDesktopBridgeObject {
  startAtLogin?: boolean;
  trayHost?: boolean;
  settingsState?: () => DesktopSettingsState;
  openInBrowser?: () => void;
  setStartAtLogin?: (on: boolean) => void;
  openLoginItems?: () => void;
  refreshDesktopSettings?: () => void;
  updateState?: () => UpdateStatus;
  checkForUpdates?: () => void;
  restartToUpdate?: () => void;
}

declare global {
  interface Window {
    __droppenDesktop?: MockDesktopBridgeObject;
  }
}

export interface MockDesktopOptions {
  readonly startAtLogin?: boolean;
  readonly trayHost?: boolean;
  readonly settingsState?: DesktopSettingsState;
  readonly updatePreset?: DesktopUpdatePreset;
}

export interface MockDesktopHandle {
  readonly preset: () => DesktopUpdatePreset;
  setUpdatePreset(preset: DesktopUpdatePreset): void;
  setSettingsState(next: DesktopSettingsState): void;
  dispose(): void;
}

const RELEASE_NOTES = {
  version: "0.2.154",
  english: [
    "### What changed in 0.2.154",
    "- Standalone frontend preview with typed in-memory fixtures.",
    "- Faster session transcript search jump across paginated history.",
    "- Clearer account quota staleness and login-expiry notices.",
  ].join("\n"),
  chinese: [
    "### 0.2.154 更新内容",
    "- 新增纯前端预览模式与强类型合成数据集。",
    "- 优化长历史分页中的搜索跳转速度。",
    "- 优化账号额度过期与登录失效提醒。",
  ].join("\n"),
};

export function createDesktopUpdateStatus(
  preset: DesktopUpdatePreset,
  nowIso: string = new Date().toISOString(),
): UpdateStatus {
  const base: UpdateStatus = {
    current: "0.2.153",
    state: "idle",
    release: null,
    percent: null,
    place: "updatable",
    lastChecked: nowIso,
    problem: null,
    notes: null,
  };
  switch (preset) {
    case "ready":
      return {
        ...base,
        state: "ready",
        release: { version: "0.2.154", notes: RELEASE_NOTES.english },
        percent: 100,
        notes: RELEASE_NOTES,
      };
    case "downloading":
      return {
        ...base,
        state: "downloading",
        release: { version: "0.2.154", notes: RELEASE_NOTES.english },
        percent: 64,
        notes: RELEASE_NOTES,
      };
    case "idle":
      return base;
    case "translocated":
      return {
        ...base,
        place: "translocated",
        lastChecked: null,
      };
    case "package":
      return {
        ...base,
        place: "package",
        lastChecked: null,
      };
    case "problem-signature":
      return {
        ...base,
        state: "idle",
        problem: "signature",
      };
  }
}

export function installMockDesktopBridge(options: MockDesktopOptions = {}): MockDesktopHandle {
  let settings: DesktopSettingsState = options.settingsState ?? {
    checked: true,
    enabled: true,
    note: "needsApproval",
  };
  let activePreset: DesktopUpdatePreset = options.updatePreset ?? "ready";
  let update: UpdateStatus = createDesktopUpdateStatus(activePreset);
  const timers = new Set<ReturnType<typeof setTimeout>>();

  const dispatch = (name: "droppen:settings" | "droppen:update") => {
    if (typeof window !== "undefined") {
      window.dispatchEvent(new Event(name));
    }
  };

  const setUpdatePreset = (preset: DesktopUpdatePreset) => {
    activePreset = preset;
    update = createDesktopUpdateStatus(preset);
    dispatch("droppen:update");
  };

  const setSettingsState = (next: DesktopSettingsState) => {
    settings = next;
    dispatch("droppen:settings");
  };

  const bridge: MockDesktopBridgeObject = {
    startAtLogin: options.startAtLogin ?? true,
    trayHost: options.trayHost ?? true,
    settingsState: () => settings,
    openInBrowser: () => undefined,
    setStartAtLogin: (on: boolean) => {
      settings = { ...settings, checked: on, note: null };
      dispatch("droppen:settings");
    },
    openLoginItems: () => {
      settings = { ...settings, note: null };
      dispatch("droppen:settings");
    },
    refreshDesktopSettings: () => {
      dispatch("droppen:settings");
    },
    updateState: () => update,
    checkForUpdates: () => {
      update = { ...update, state: "checking", problem: null };
      dispatch("droppen:update");
      const timer = setTimeout(() => {
        timers.delete(timer);
        update = createDesktopUpdateStatus(activePreset === "idle" ? "ready" : activePreset);
        dispatch("droppen:update");
      }, 320);
      timers.add(timer);
    },
    restartToUpdate: () => {
      update = { ...update, state: "restarting" };
      dispatch("droppen:update");
    },
  };

  if (typeof window !== "undefined") {
    window.__droppenDesktop = bridge;
    dispatch("droppen:settings");
    dispatch("droppen:update");
  }

  return {
    preset: () => activePreset,
    setUpdatePreset,
    setSettingsState,
    dispose: () => {
      for (const timer of timers) clearTimeout(timer);
      timers.clear();
      if (typeof window !== "undefined" && window.__droppenDesktop === bridge) {
        delete window.__droppenDesktop;
        dispatch("droppen:settings");
        dispatch("droppen:update");
      }
    },
  };
}
