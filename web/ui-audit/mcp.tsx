import { McpServersSection } from "@/features/settings/mcp/mcp-servers-section";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { createMcpData } from "../fixtures/mcp";
import { mountMockMachine, renderAuditApp } from "./harness";

export async function mountMcp(query: URLSearchParams) {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const mode = query.get("mode");
  mountMockMachine((state, clock) => {
    Object.assign(state, createMcpData(clock, mode === "empty" || mode === "error" ? mode : "long"));
  });
  renderAuditApp(
    <div data-fixture-root="" className="@container/settings flex h-full w-full flex-col bg-bg">
      <McpServersSection />
    </div>,
  );
}
