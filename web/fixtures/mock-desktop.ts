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
  | "checking"
  | "installing"
  | "restarting"
  | "long-notes"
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

const DESKTOP_BRIDGE_KEY = "__droppenDesktop";

/**
 * Module-local accessor for `window.__droppenDesktop` so fixture types never
 * augment the global `Window` interface shared with `web/src`.
 */
function readDesktopBridge(target: object): unknown {
  return Reflect.get(target, DESKTOP_BRIDGE_KEY);
}

function writeDesktopBridge(target: object, bridge: MockDesktopBridgeObject): void {
  Reflect.set(target, DESKTOP_BRIDGE_KEY, bridge);
}

function clearDesktopBridge(target: object): void {
  Reflect.deleteProperty(target, DESKTOP_BRIDGE_KEY);
}

export interface MockDesktopOptions {
  readonly startAtLogin?: boolean;
  readonly trayHost?: boolean;
  readonly settingsState?: DesktopSettingsState;
  readonly updatePreset?: DesktopUpdatePreset;
  /** Target event host (defaults to `window` in browsers; injectable in Node tests). */
  readonly target?: EventTarget;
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
    "### Workspace and previews",
    "- Release 0.2.154 adds a standalone frontend preview with typed in-memory fixtures.",
    "- Faster session transcript search jump across paginated history.",
    "- Clearer account quota staleness and login-expiry notices.",
    "- `droppen agent status` says whether this device is in an account.",
    "",
    "To see which version is installed:",
    "",
    "```sh",
    "droppen --version",
    "```",
  ].join("\n"),
  chinese: [
    "### 工作区与预览",
    "- 0.2.154 新增纯前端预览模式与强类型合成数据集。",
    "- 优化长历史分页中的搜索跳转速度。",
    "- 优化账号额度过期与登录失效提醒。",
    "- `droppen agent status` 会说明这台设备是否已加入账号。",
    "",
    "查看已安装的版本：",
    "",
    "```sh",
    "droppen --version",
    "```",
  ].join("\n"),
};

const CURRENT_RELEASE_NOTES = {
  version: "0.2.153",
  english: [
    "### Settings",
    "- Framed single-column layout across settings categories.",
    "- Faster startup when restoring multi-device workspaces.",
    "- `droppen status` prints the active listener address.",
  ].join("\n"),
  chinese: [
    "### 设置",
    "- 设置页各分类统一为单列分组框样式。",
    "- 优化多设备工作区恢复时的启动速度。",
    "- `droppen status` 会输出当前监听地址。",
  ].join("\n"),
};

const LONG_RELEASE_NOTES = {
  version: "0.2.154",
  english: [
    "### Highlights",
    "- Single-column framed groups on the updates page, matching the settings layout at every viewport width.",
    "- Right-aligned update actions with clear primary and secondary hierarchy.",
    "- Automatic language detection for bilingual release notes with instant switching.",
    "",
    "### Workspace and sessions",
    "- Faster session transcript search jump across paginated history with stable scroll anchoring.",
    "- Directory grouping keeps group headers ordered by the latest session start time.",
    "- Improved keyboard navigation across split panes and narrow viewports.",
    "- Fixed an edge case where reconnect banners overlapped long directory paths on 390px screens.",
    "",
    "### Devices and sync",
    "- Clearer account quota staleness and login-expiry notices in device settings.",
    "- `droppen agent status` says whether this device is in an account and reports the current relay latency.",
    "- Reduced background reconnect backoff jitter after wake from sleep.",
    "",
    "> Sessions continue running in the background while the desktop app restarts to apply a verified update.",
    "",
    "### Command line",
    "To check the installed version or verify the running service:",
    "",
    "```sh",
    "droppen --version",
    "droppen status --json",
    "```",
    "",
    "See the full changelog on [GitHub](https://github.com/getdroppen/droppen/releases/tag/v0.2.154).",
  ].join("\n"),
  chinese: [
    "### 主要更新",
    "- 更新页改为单列分组框样式，在桌面与手机宽度下与设置页保持一致。",
    "- 操作按钮右对齐，保持主操作与次操作的层级分工。",
    "- 双语发布说明按当前语言自动展示，并支持即时切换。",
    "",
    "### 工作区与会话",
    "- 优化长历史分页中的搜索跳转速度并保持滚动锚点稳定。",
    "- 按目录分组时，分组头按组内最新开始会话的时间排序。",
    "- 改善分屏窗格与窄屏下的键盘导航体验。",
    "- 修复 390px 窄屏下重连提示与长目录路径重叠的问题。",
    "",
    "### 设备与同步",
    "- 优化账号额度过期与登录失效提醒。",
    "- `droppen agent status` 会说明这台设备是否已加入账号并报告当前中继延迟。",
    "- 减少系统休眠唤醒后的后台重连抖动。",
    "",
    "> 桌面端重启以安装已校验的更新期间，已有会话会继续在后台运行。",
    "",
    "### 命令行",
    "查看已安装版本或检查服务状态：",
    "",
    "```sh",
    "droppen --version",
    "droppen status --json",
    "```",
    "",
    "在 [GitHub](https://github.com/getdroppen/droppen/releases/tag/v0.2.154) 查看完整变更记录。",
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
      return {
        ...base,
        notes: CURRENT_RELEASE_NOTES,
      };
    case "checking":
      return {
        ...base,
        state: "checking",
        notes: CURRENT_RELEASE_NOTES,
      };
    case "installing":
      return {
        ...base,
        state: "installing",
        release: { version: "0.2.154", notes: RELEASE_NOTES.english },
        notes: RELEASE_NOTES,
      };
    case "restarting":
      return {
        ...base,
        state: "restarting",
        release: { version: "0.2.154", notes: RELEASE_NOTES.english },
        notes: RELEASE_NOTES,
      };
    case "long-notes":
      return {
        ...base,
        state: "ready",
        release: { version: "0.2.154", notes: LONG_RELEASE_NOTES.english },
        percent: 100,
        notes: LONG_RELEASE_NOTES,
      };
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
        notes: CURRENT_RELEASE_NOTES,
      };
  }
}

export function installMockDesktopBridge(options: MockDesktopOptions = {}): MockDesktopHandle {
  const host: EventTarget | undefined = options.target ?? (typeof window !== "undefined" ? window : undefined);
  let settings: DesktopSettingsState = options.settingsState ?? {
    checked: true,
    enabled: true,
    note: "needsApproval",
  };
  let activePreset: DesktopUpdatePreset = options.updatePreset ?? "ready";
  let update: UpdateStatus = createDesktopUpdateStatus(activePreset);
  const timers = new Set<ReturnType<typeof setTimeout>>();

  const dispatch = (name: "droppen:settings" | "droppen:update") => {
    host?.dispatchEvent(new Event(name));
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

  if (host) {
    writeDesktopBridge(host, bridge);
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
      if (host && readDesktopBridge(host) === bridge) {
        clearDesktopBridge(host);
        dispatch("droppen:settings");
        dispatch("droppen:update");
      }
    },
  };
}
