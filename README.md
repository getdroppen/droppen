# PR #832 — AGY ACP profiles: before / after

PR: https://github.com/getdroppen/droppen/pull/832

- Before production source: `10d9003b8` (main).
- After production source: `76f5d1791` (main integrated into the PR).
- Both use the identical `web/ui-audit/acp-profiles.tsx` harness from the after revision, mounted against each revision's real components. Only the harness and its entry-point wiring are added to the before checkout; production source is untouched.
- Synthetic AGY agent, profile labels, draft, directories and models; no real credentials, account sessions, or model requests.
- Language: zh-CN. Themes: light and dark. Actual CSS viewports: desktop 1440×1000 and mobile 390×844; device scale factor 1. Same scene and document scroll position for each comparison.
- Settings shows the real AGY details dialog. New-session shows the real new-session route; the same seeded profile ID is ignored by the old code and selected by the new code.
- 16 comparison screenshots (two scenes × two themes × two viewports × before/after), plus two after-only interaction screenshots for the picker and login command.
- Captured with Ego Lite and visually inspected. `metrics.json` records viewport sizes and zero document-level horizontal overflow for all comparison images.
- `visual-audit.json` runs the repository's unchanged V1–V5 DOM inspector through the browser. No new findings: the existing red agent-delete button is reported in settings on both revisions; all new profile controls and new-session scenes have no additional findings. This is targeted evidence, not a claim that the complete UI-audit suite ran locally.

Open each matching `before-<scene>-<theme>-<viewport>.png` and `after-<scene>-<theme>-<viewport>.png` side by side. The PR embeds immutable SHA-pinned image URLs.
