/*
 * Account quota overview and Settings fallback-notice states (`?fixture=quota`,
 * `&lang=en|zh-CN`, `&theme=light|dark`):
 *
 * 1. Alpha — active bound account with 5h + weekly windows, fresh session
 *    reading (1m ago), expired `/usage` login (hidden on the composer card,
 *    shown faintly in Settings).
 * 2. Beta — weekly-only account (no 5h window) with `/usage` never enabled and
 *    fresh session reading (2m ago), staying quiet on the composer card.
 * 3. Gamma — idle account with no current window data.
 * 4. Delta — aged account (3d ago) with past-reset windows and expired `/usage`
 *    login (amber banner shown once stale, with updated CJK stale wording).
 * 5. Local login — stale `/usage` probe (7d ago), enclosed in its own bordered
 *    card below the active account rather than above it.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import { useTranslation } from "react-i18next";
import { ClaudeQuotaOverview, QuotaGauges } from "@/features/accounts/quota-bits";
import {
  accountUsageState,
  activeWindows,
  usageNotice,
  type AccountQuota,
  type ClaudeQuota,
} from "@/features/accounts/use-accounts";
import { List } from "@/components/ui/list";
import { AccountRow } from "@/features/settings/accounts-section";
import { SETTINGS_GROUP_BOX_CLASS, SettingsSection } from "@/features/settings/layout";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { createClock } from "../fixtures/datasets/common";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { noop, renderAuditApp } from "./harness";

const clock = createClock();

const LOCAL_QUOTA: ClaudeQuota = {
  plan: "Max 20x",
  tier: "default_max_20x",
  updatedAt: clock.daysAgo(7),
  source: "probe",
  windows: [
    createQuotaWindow("5h", 300, 28, clock.daysAgo(6), clock.daysAgo(7)),
    createQuotaWindow("weekly", 10080, 33, clock.hoursFromNow(4 * 24), clock.daysAgo(7)),
  ],
};

const ACCOUNTS: AccountQuota[] = [
  {
    id: "acc-alpha",
    label: "Alpha",
    kind: "oauth_token",
    email: "alpha@example.com",
    usageEnabled: true,
    error: "not_logged_in",
    updatedAt: clock.minutesAgo(1),
    source: "session",
    windows: [
      createQuotaWindow("5h", 300, 28, clock.minutesFromNow(190), clock.minutesAgo(1)),
      createQuotaWindow("weekly", 10080, 41, clock.hoursFromNow(4 * 24), clock.minutesAgo(1)),
    ],
  },
  {
    id: "acc-beta",
    label: "Beta",
    kind: "oauth_token",
    email: "beta@example.com",
    usageEnabled: false,
    updatedAt: clock.minutesAgo(2),
    source: "session",
    windows: [
      createQuotaWindow("weekly", 10080, 33, clock.hoursFromNow(4 * 24), clock.minutesAgo(2)),
      createQuotaWindow("weekly (Fable)", 10080, 15, clock.hoursFromNow(4 * 24), clock.minutesAgo(2)),
    ],
  },
  {
    id: "acc-gamma",
    label: "Gamma",
    kind: "oauth_token",
    email: "gamma@example.com",
    usageEnabled: true,
    updatedAt: null,
    windows: [],
  },
  {
    id: "acc-delta",
    label: "Delta",
    kind: "oauth_token",
    email: "delta@example.com",
    usageEnabled: true,
    error: "not_logged_in",
    updatedAt: clock.daysAgo(3),
    source: "probe",
    windows: [
      createQuotaWindow("5h", 300, 62, clock.daysAgo(2), clock.daysAgo(3)),
      createQuotaWindow("weekly", 10080, 54, clock.daysAgo(1), clock.daysAgo(3)),
    ],
  },
];

function QuotaFixture() {
  const { t } = useTranslation();
  return (
    <div data-fixture-root="" className="@container/settings mx-auto max-w-4xl bg-bg p-4">
      <div className="grid grid-cols-1 gap-4 @min-[48rem]/settings:grid-cols-[20rem_minmax(0,1fr)]">
        <section data-audit-row="composer-popover" className="flex flex-col gap-2">
          <div className="font-mono text-2xs text-muted">Composer quota popover</div>
          <div className="w-80 max-w-full border border-border bg-bg p-2">
            <ClaudeQuotaOverview local={LOCAL_QUOTA} accounts={ACCOUNTS} accountId="acc-alpha" />
          </div>
          <div className="font-mono text-2xs text-muted">Toolbar gauges</div>
          <div className="flex flex-col gap-1 border border-border p-2">
            {ACCOUNTS.map((a) => {
              const live = activeWindows(a.windows);
              return (
                <div key={a.id} className="flex items-center gap-2">
                  <span className="w-12 shrink-0 font-mono text-2xs text-muted">{a.label}</span>
                  {live.length > 0 ? (
                    <QuotaGauges windows={live} />
                  ) : (
                    <span className="font-mono text-[9px] leading-none text-faint">{t("no current data")}</span>
                  )}
                </div>
              );
            })}
          </div>
        </section>

        <section data-audit-row="settings-accounts" className="flex flex-col gap-3">
          <div className="font-mono text-2xs text-muted">Settings account rows</div>
          <div className={SETTINGS_GROUP_BOX_CLASS}>
            <List label="Settings account rows" density="relaxed">
              {ACCOUNTS.map((a) => {
                const live = activeWindows(a.windows);
                const usage = accountUsageState(a.kind, a.usageEnabled, a.error);
                const notice = usageNotice(usage, a.updatedAt, live.length > 0);
                return (
                  <AccountRow
                    key={a.id}
                    account={createAccount({
                      id: a.id,
                      label: a.label,
                      kind: a.kind,
                      email: a.email,
                      usageEnabled: a.usageEnabled,
                    })}
                    provider="claude"
                    isDefault={a.id === "acc-alpha"}
                    usage={usage}
                    notice={notice}
                    onMakeDefault={noop}
                    onEnableUsage={noop}
                    onReauth={noop}
                  />
                );
              })}
            </List>
          </div>
          <SettingsSection title={t("Accounts")}>
            <p className="font-mono text-2xs text-faint">
              {t(
                "Optional: runs `claude auth login` in this account's own config dir so Droppen can refresh its quota while idle. Active sessions report usage on their own. Press verify once the CLI reports you are logged in.",
              )}
            </p>
          </SettingsSection>
        </section>
      </div>
    </div>
  );
}

export async function mountQuota(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const router = createRouter({
    routeTree: createRootRoute(),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  await router.load();
  renderAuditApp(
    <RouterContextProvider router={router}>
      <QuotaFixture />
    </RouterContextProvider>,
    { icons: true },
  );
}
