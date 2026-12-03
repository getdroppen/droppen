import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { TFunction } from "i18next";
import { formatSessionNotice } from "../src/features/sessions/session-notices.ts";
import { ja } from "../src/i18n/ja.ts";
import { zhCN } from "../src/i18n/zh-CN.ts";
import { zhTW } from "../src/i18n/zh-TW.ts";

function makeT(dict?: Record<string, string>): TFunction {
  return ((key: string, opts?: Record<string, unknown>) => {
    const template = dict?.[key] ?? key;
    if (!opts) return template;
    return template.replace(/\{\{(\w+)\}\}/g, (_, k: string) => String(opts[k] ?? ""));
  }) as unknown as TFunction;
}

describe("formatSessionNotice", () => {
  const cases = [
    'Skipped saved permission mode "legacy-danger" on resume because Codex no longer supports it.',
    'Skipped saved permission mode "yolo" on resume because Antigravity no longer offers it.',
    'Skipped saved model "old-model" on resume because Gemini CLI no longer offers it.',
    'Skipped saved effort "xhigh" on resume because Codex does not support it for the active model.',
    "Skipped saved Turbo mode on resume because Plain Agent does not support Turbo.",
    "Could not verify saved settings for Fake Agent on resume; starting with the agent's defaults.",
    "Stopped idle agent after waiting 30 minutes for startup child processes (pid 42: node).",
    "Stopped idle agent after waiting 1 minute for startup child processes (pid 42: node).",
    "Stopped idle agent after waiting 45 seconds for startup child processes (pid 42: node).",
    "Stopped idle agent after waiting 1 second for startup child processes (pid 42: node).",
    "Stopped idle agent after waiting 500ms for startup child processes (pid 42: node).",
  ];

  it("preserves English sentences verbatim", () => {
    const t = makeT();
    for (const raw of cases) {
      assert.equal(formatSessionNotice(raw, t), raw);
    }
  });

  it("localizes all known notice templates and wait durations in zh-CN, zh-TW, and ja", () => {
    for (const [label, dict] of [
      ["zh-CN", zhCN],
      ["zh-TW", zhTW],
      ["ja", ja],
    ] as const) {
      const t = makeT(dict);
      for (const raw of cases) {
        const out = formatSessionNotice(raw, t);
        assert.notEqual(out, raw, `${label} must translate: ${raw}`);
        assert.ok(!out.includes("{{"), `${label} must interpolate all placeholders: ${out}`);
        assert.ok(
          !/\b(minutes?|seconds?)\b|\dms\b/.test(out),
          `${label} must not leave raw English wait units: ${out}`,
        );
      }
    }
  });

  it("returns unknown notices unchanged", () => {
    const t = makeT(zhCN);
    assert.equal(formatSessionNotice("Custom agent message", t), "Custom agent message");
  });
});
