/*
 * Real `SettingsView` audit fixture (`?fixture=settings-view`): mounts the
 * production `SettingsView` inside a memory router, with two writable mock
 * machines (so the header `DevicePicker` renders) and a mock desktop bridge
 * (so all 8 categories, including Desktop app, are present).
 *
 * Accepts `&section=<id>`, `&schedule=<id>`, `&lang=<lang>`, `&theme=light|dark`,
 * and `&schedules=absent` for a device from before `/api/schedules`.
 */
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { SettingsView } from "@/features/settings/settings-view";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import { closeMachine, openMachine, openMachines, setShell, type MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { constantStore } from "@/lib/machines/store";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common";
import { createMultiDeviceSettingsState, MULTI_DEVICE_TARGETS } from "../fixtures/datasets/settings-multi-device";
import { installMockDesktopBridge } from "../fixtures/mock-desktop";
import { createMockServer } from "../fixtures/mock-transport";
import { clearLocalStorageSafely, renderAuditApp } from "./harness";

function makeDriver(key: MachineKey, name: string, readOnly = false): MachineDriver {
  return {
    info: constantStore<MachineInfo>({
      key,
      name,
      state: "online",
      since: 0,
      canManage: !readOnly,
      live: "live",
      ...(readOnly ? { readOnly: true } : {}),
    }),
    ensureLive: () => undefined,
    dispose: () => undefined,
  };
}

export async function mountSettingsView(query: URLSearchParams): Promise<void> {
  clearLocalStorageSafely();
  for (const key of openMachines()) {
    closeMachine(key, { evenTheHome: true });
  }
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");

  installMockDesktopBridge({
    startAtLogin: true,
    trayHost: true,
    settingsState: { checked: true, enabled: true, note: null },
  });

  const clock = createClock(FIXED_NOW_MS);
  const primaryState = createMultiDeviceSettingsState(clock, MULTI_DEVICE_TARGETS.primary.name);
  if (query.get("schedules") === "absent") primaryState.schedulesRoute = "absent";
  const primaryServer = createMockServer(
    primaryState,
    { machineKey: MULTI_DEVICE_TARGETS.primary.key, machineName: MULTI_DEVICE_TARGETS.primary.name, replyDelayMs: 0, reconnectHoldMs: Infinity },
  );
  const secondaryServer = createMockServer(
    createMultiDeviceSettingsState(clock, MULTI_DEVICE_TARGETS.secondary.name),
    { machineKey: MULTI_DEVICE_TARGETS.secondary.key, machineName: MULTI_DEVICE_TARGETS.secondary.name, replyDelayMs: 0, reconnectHoldMs: Infinity },
  );

  openMachine(LOCAL, primaryServer.transport, makeDriver(LOCAL, "local-gateway", true));
  openMachine(
    MULTI_DEVICE_TARGETS.primary.key,
    primaryServer.transport,
    makeDriver(MULTI_DEVICE_TARGETS.primary.key, MULTI_DEVICE_TARGETS.primary.name),
  );
  openMachine(
    MULTI_DEVICE_TARGETS.secondary.key,
    secondaryServer.transport,
    makeDriver(MULTI_DEVICE_TARGETS.secondary.key, MULTI_DEVICE_TARGETS.secondary.name),
  );
  setShell("gateway", MULTI_DEVICE_TARGETS.primary.key);

  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const settingsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "settings",
    component: SettingsView,
  });
  const machineSettingsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "m/$machine/settings",
    component: SettingsView,
  });
  const updatesRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "updates",
    component: () => null,
  });

  const requestedSection = query.get("section");
  const requestedSchedule = query.get("schedule");
  const initialEntry = requestedSection
    ? `/settings?section=${encodeURIComponent(requestedSection)}${requestedSchedule ? `&schedule=${encodeURIComponent(requestedSchedule)}` : ""}`
    : "/settings";

  const routes = createRouter({
    routeTree: rootRoute.addChildren([settingsRoute, machineSettingsRoute, updatesRoute]),
    history: createMemoryHistory({ initialEntries: [initialEntry] }),
  });
  await routes.load();

  renderAuditApp(
    <div data-fixture-root="" data-settings-view-fixture="" className="flex h-full min-h-0 min-w-0 flex-1 md:bg-app">
      <nav aria-hidden="true" className="w-11 shrink-0 bg-app max-md:hidden" />
      <div className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">
        <RouterProvider router={routes} />
      </div>
    </div>,
    { machine: MULTI_DEVICE_TARGETS.primary.key, icons: true, globalFeed: true },
  );
}
