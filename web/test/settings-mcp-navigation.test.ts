import assert from "node:assert/strict";
import test from "node:test";
import { AGENTS_PROVIDERS, targetProvider } from "../src/features/settings/agents/agents-tabs";
import { SECTION_LABEL, sectionsFor, settingsSection } from "../src/features/settings/sections";

test("MCP follows agents and accounts in the shared browser, cloud and desktop menus", () => {
  for (const cloud of [true, false]) {
    for (const desktop of [true, false]) {
      const ids = sectionsFor(cloud, desktop);
      assert.deepEqual(ids.slice(0, 4), ["general", "accounts", "mcp", "voice"]);
      assert.equal(ids.filter((id) => id === "mcp").length, 1);
      assert.equal(ids.includes("desktop app"), desktop);
      assert.equal(ids.includes("plugins"), !cloud);
    }
  }
  assert.equal(SECTION_LABEL.mcp, "MCP servers");
  assert.deepEqual(AGENTS_PROVIDERS, ["claude", "codex", "agy", "acp", "chat"]);
  assert.equal(targetProvider({ provider: "mcp" }), null);
  assert.equal(targetProvider({ tab: "mcp" }), null);
});

test("new and legacy MCP links resolve before selecting the view, preserving unrelated sections", () => {
  for (const cloud of [true, false]) {
    assert.equal(settingsSection({ section: "mcp" }, cloud), "mcp");
    assert.equal(settingsSection({ section: "accounts", provider: "mcp" }, cloud), "mcp");
    assert.equal(settingsSection({ provider: "mcp" }, cloud), "mcp");
    assert.equal(settingsSection({ section: "voice", provider: "mcp" }, cloud), "voice");
    assert.equal(settingsSection({ section: "security", provider: "mcp" }, cloud), "access");
    assert.equal(settingsSection({ section: "Droppen" }, cloud), "access");
    assert.equal(settingsSection({ section: "accounts", provider: "acp" }, cloud), "accounts");
    assert.equal(settingsSection({ provider: "chat" }, cloud), undefined);
    assert.equal(settingsSection({ section: "plugins", provider: "mcp" }, cloud), cloud ? undefined : "plugins");
  }
});
