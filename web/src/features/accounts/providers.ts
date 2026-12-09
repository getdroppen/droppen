import type { components } from "@/api/schema";
import { PROVIDER_NAME } from "@/lib/provider-name";

type AccountList = components["schemas"]["AccountList"];
type AccountProvider = components["schemas"]["AccountProvider"];
type LocalLogin = components["schemas"]["LocalLogin"];
type Quota = components["schemas"]["Quota"];
type SessionSource = components["schemas"]["Source"];

export type QuotaDoubt = "login_expired" | "unavailable" | "stale" | "unknown" | null;

/** Ordered list of first-class account-managed CLI providers. */
export const CLI_PROVIDERS: readonly AccountProvider[] = ["claude", "codex", "agy"];

/** Type guard for first-class account-managed CLI providers (`claude` | `codex` | `agy`). */
export function isCliProvider(value: string | null | undefined): value is AccountProvider {
  return value === "claude" || value === "codex" || value === "agy";
}

/** Whether `source` publishes its model/effort/permission catalog dynamically from the live agent. */
export function isDynamicCatalogSource(source: SessionSource): source is "acp" | "agy" {
  return source === "acp" || source === "agy";
}

export interface ProviderSpec {
  id: AccountProvider;
  name: string;
  hasRotation: boolean;
  hasAutoCompact: boolean;
  isDynamicCatalog: boolean;
  defaultId: (list: AccountList | undefined) => string | null;
  localLogin: (list: AccountList | undefined) => LocalLogin | null;
  localDir: (settings: { claudeDir?: string; codexDir?: string } | undefined) => string | undefined;
  localQuota: (quota: Quota | undefined) => NonNullable<Quota["claude"]> | NonNullable<Quota["agy"]> | null;
}

/** Single frontend descriptor table for first-class CLI providers. */
export const PROVIDER_SPEC: Record<AccountProvider, ProviderSpec> = {
  claude: {
    id: "claude",
    name: PROVIDER_NAME.claude,
    hasRotation: true,
    hasAutoCompact: true,
    isDynamicCatalog: false,
    defaultId: (list) => list?.defaultAccountId ?? null,
    localLogin: (list) => list?.local?.claude ?? null,
    localDir: (settings) => settings?.claudeDir,
    localQuota: (quota) => quota?.claude ?? null,
  },
  codex: {
    id: "codex",
    name: PROVIDER_NAME.codex,
    hasRotation: false,
    hasAutoCompact: false,
    isDynamicCatalog: false,
    defaultId: (list) => list?.defaultCodexAccountId ?? null,
    localLogin: (list) => list?.local?.codex ?? null,
    localDir: (settings) => settings?.codexDir,
    localQuota: () => null,
  },
  agy: {
    id: "agy",
    name: PROVIDER_NAME.agy,
    hasRotation: true,
    hasAutoCompact: false,
    isDynamicCatalog: true,
    defaultId: (list) => list?.defaultAgyAccountId ?? null,
    localLogin: (list) => list?.local?.agy ?? null,
    localDir: () => "~/.gemini/antigravity-cli",
    localQuota: (quota) => quota?.agy ?? null,
  },
};

/** Shared human-readable tooltip label for a `quotaDoubt(...)` state. */
export function quotaDoubtLabel(doubt: QuotaDoubt, t: (key: string) => string): string | null {
  switch (doubt) {
    case "login_expired":
      return t("usage login expired");
    case "unavailable":
      return t("usage unavailable");
    case "stale":
      return t("stale");
    case "unknown":
      return t("age unknown");
    default:
      return null;
  }
}
