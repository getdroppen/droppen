/**
 * Shared synthetic constants and deterministic timestamp helpers for fixtures.
 * Every hostname, path, username, and email here is strictly fictional.
 */

export const SYNTHETIC_HOST = {
  hostname: "studio-mac",
  platform: "darwin",
  nodeVersion: "v22.23.3",
  serverVersion: "0.2.153+preview",
  homeDir: "/Users/alex",
  tempDirs: ["/tmp", "/private/tmp"],
  claudeDir: "/Users/alex/.claude",
  claudeManagedDir: "/Users/alex/.local/share/remote-hand/instances/droppen-app/claude/projects",
  codexDir: "/Users/alex/.codex",
  instance: "preview",
  serverId: "srv-preview-studio-mac",
} as const;

export const SYNTHETIC_USER = {
  username: "alex",
  primaryEmail: "alex@example.test",
  teamEmail: "team@example.test",
  backupEmail: "backup@example.test",
} as const;

export const SYNTHETIC_PROJECTS = {
  shopApi: "/Users/alex/code/shop-api",
  webApp: "/Users/alex/code/web-app",
  docsSite: "/Users/alex/code/docs-site",
} as const;

/** Fixed reference clock for deterministic tests (2026-10-15T14:30:00.000Z). */
export const FIXED_NOW_MS = Date.UTC(2026, 9, 15, 14, 30, 0);

/**
 * Canonical i18n keys matching `offlineMessages()` in
 * `web/src/features/cloud/hub-shell.ts`. Translated via `i18next.t()` at
 * emission time so offline banners, composer placeholders, and 503 hints
 * follow the active preview language.
 */
export const OFFLINE_COPY_SEND_BLOCK_REASON = "the device is offline — this is a read-only copy";
export const OFFLINE_NO_COPY_SEND_BLOCK_REASON =
  "the device is offline, and there is no copy of this session here yet";
export const OFFLINE_UNAVAILABLE_HINT = "the device is offline — this needs it to be online";

export interface Clock {
  readonly now: number;
  isoOffset(deltaMs: number): string;
  minutesAgo(minutes: number): string;
  hoursAgo(hours: number): string;
  daysAgo(days: number): string;
  minutesFromNow(minutes: number): string;
  hoursFromNow(hours: number): string;
}

export function createClock(now: number = Date.now()): Clock {
  const isoOffset = (deltaMs: number) => new Date(now + deltaMs).toISOString();
  return {
    now,
    isoOffset,
    minutesAgo: (minutes) => isoOffset(-minutes * 60_000),
    hoursAgo: (hours) => isoOffset(-hours * 3_600_000),
    daysAgo: (days) => isoOffset(-days * 86_400_000),
    minutesFromNow: (minutes) => isoOffset(minutes * 60_000),
    hoursFromNow: (hours) => isoOffset(hours * 3_600_000),
  };
}
