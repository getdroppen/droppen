# UI audit

The executable half of the `ui-consistency` skill (`.claude/skills/ui-consistency/SKILL.md`).
It renders the real components in a fixture with the app's own Vite/Tailwind
setup, measures computed styles and boxes with Playwright, and captures
light/dark screenshots at desktop and phone widths.

The point is evidence, not a screenshot scrapbook: `className` is not the
rendered result (`cn()` merges, `rem` follows the font-size preference, phones
override form text to 16px). Every claim below is a computed value or a
`getBoundingClientRect()`.

## Run

```sh
pnpm install --frozen-lockfile
pnpm --filter @droppen/e2e exec playwright install chromium   # once
pnpm ui-audit                     # report + screenshots (both fixtures)
pnpm ui-audit --check             # fail on a spec violation (the gate)
pnpm ui-audit --fixture devices   # only the devices page
```

Options:

- `--out <dir>` (default `/tmp/droppen-ui-audit-<date>`)
- `--fixture settings|devices|agents|new-chat|cloud-bar|connection-log|session-opening|no-copy|session-from-copy|welcome|desktop-app|updates|session-list|acp-permission|tool-use|cross-session|mcp-notice|voice|voice-recording|mcp|list|canvas|both` (default `both`)
- `--theme light|dark|both`, `--viewport desktop|mobile|both`
- `--channel chrome` — use a system Chrome instead of the bundled Chromium
- `--url <url>` — measure a running page instead of the fixture (no target
  checks; useful for a local instance, never a production account)
- `--check` — exit 1 on the first target invariant that fails

Outputs in `--out`: `measurements.json`, `report.txt`, and
`settings-<theme>-<viewport>.png`, `select-open-…`, `select-empty-…`, `devices-<theme>-<viewport>.png`, `devices-hover-…`.
A live page measured with `--url` is captured from the top in viewport-sized
steps: `live-<viewport>.png`, `live-<viewport>-2.png`, … . The app scrolls a
container inside a fixed body, so a full-page screenshot is mostly blank below
the fold (the `/security` page came out 1440×20602) and too tall for an image
viewer or a model.
For a UI change, keep the before and after directories and compare the same
state, theme, viewport and scroll position.

## What `--check` enforces

The invariants live in `docs/ui-spec.md`; the runner encodes the ones a machine
can see:

- a visible 2px focus ring on text fields and on the active segmented tab;
- field/trigger heights at the settings scale (32px desktop, 40px phone);
- values at 13px sans (mono only for ids/paths/model ids);
- one control-column width across the settings rows (spread ≤ 1px);
- select: border change on hover, chevron rotated while open, row height,
  selected row visually distinct from a normal one, a check, an empty-state
  sentence; open, V1/V2 on the list as it is on the page (its portal and
  rows) with the first and then the last row highlighted, and those rows and
  the chosen one 2px inside the list on both axes with the list's corner less
  2px (6 = 4 + 2);
- the switches, on and off, at each font size the app offers (87.5–125%): a
  square thumb 2px inside the track on top, bottom and its end, its corner the
  track's less 2px, and V1/V2 on track and thumb;
- V1/V2 on controls and, where a fixture runs them, every visible element:
  each corner on the ladder (0, 2, 3, 4, 5, 6 or 8px) on both axes, a
  percentage taken across the width and down the height, a value that is not
  px or a percentage (a kept `calc()`) reported rather than read as 0; a
  `[data-shape]` element itself may be round when it is a circle or a pill no
  more than 16px across (not its descendants, and never past V2); a box drawn
  inside another's corner, closer to both edges than the outer radius,
  concentric on each axis (the same inset on both, outer radius = inner
  radius + inset, radii as drawn after the browser's overlap scaling; a
  square box flush in a corner that clips it is fine, one inset from it is
  not); no drop shadow except one of the three elevation tokens
  (`--shadow-card`, `--shadow-popover`, the desktop canvas's
  `--shadow-panel`), inset strokes and spread-only rings aside. A terminal's
  own DOM (`.xterm`) is held to V2 only. A check that holds one control to
  the ladder (`cornerProblems(page, selector)`) reads its four corner
  longhands at its drawn size, never the `border-radius` shorthand;
- V5 by value and alpha: a colour on a see-through token's RGB (hover,
  selection, the layer lines) counts only at that token's alpha, gray or not
  (the dark theme's are white); an opaque token may be worn at any opacity.

The `canvas` fixture (`list`, `solo`, `split`; at 1225, 1280 and 1440 on
desktop, 390 on a phone) adds: every view's canvas 8px in on each side, its
four 6px corners clipping, the `bg` surface, exactly one 1px `border-strong`
ring and the `shadow-panel` elevation, with `app` in the gap; 8px from the
rail when there is no list; the list's grip as tall as the canvas and inside
the gap; in a split one canvas per pane, 17px between neighbours, seams with
nothing drawn at rest and no registration marks, and each pane's state frame
and focus corners on its square cell, outside its canvas and cut by no round
clip; the input rail's `+1M`, `+99K` and `+10K` at least 6px inside the
canvas's left edge and clear of the rows' cards; no canvas wider inside than
out (`scrollWidth > clientWidth` fails); and on a phone, no inset, corner,
ring or shadow.

The `devices` fixture adds: two or more card columns at desktop, one 1px card
frame, 16px card padding, a card at least 88px tall, a hover that changes the
frame and underlines the name, no row-wide background fill on hover, and — at
phone width — one column of 56px rows with no card frame.

The `session-list` fixture (the sidebar grouped by directory, with every row
state, subagents open and the open session's row current) adds: the headings
in the order their work was started; exactly one current row; and V1/V2 on
every row, heading, badge and state edge, at rest and with a working row under
the pointer. Outputs `session-list-<theme>-<viewport>.png` and
`session-list-hover-…`.

The `cloud-bar` fixture adds, for each state of the cloud bar's connection
(the refusals included), in English, zh-CN, zh-TW and ja: a 28px strip with
the real device switcher drawn, as for an account of two devices (the fixture
runs under a router and puts a shell with two devices in the registry's
slot); words for every state but live, which shows the path indicator; the
English words themselves; neither the words nor the device's name truncated
(no ellipsis) at either width, each state drawn at its widest (two-digit
countdowns, the longest relay city); and, between tries, a countdown that is
a `<button>` with an `aria-label` and the 2px focus ring, never says "0 s",
and stays whole inside the strip. Outputs `cloud-bar-<theme>-<viewport>.png`
(every state, as tall as the fixture) and `cloud-bar-<lang>-…` for each other
language, one `cloud-bar-<state>-…` per state and `cloud-bar-focus-…`; each
state's free space in the strip is in `measurements.json`.

Its catch-up states (`&states=catch-up`: the offline copy catching up from the
hub — the session list, sessions 3/7, and sessions 3/7 · 42 %, the longest —
drawn the same way and held to the same checks) add, in the same four
languages: the catch-up's words themselves, whole (no ellipsis) at either
width, where they belong — in the offline notice after the copy's time at
desktop width and on a line of their own at phone width; with no notice, in
the strip after its words at desktop width and on a line of their own under
the strip at phone width — with a tooltip for the counts, and the retry
countdown beside them whole. Outputs `cloud-bar-catch-up-<theme>-<viewport>.png`
and `cloud-bar-catch-up-<lang>-…` for each other language, and, in English and
zh-CN, one `cloud-bar-catch-up-<state>[-zh-CN]-…` per state with what is under
the strip; each state's free space after the words is in `measurements.json`.

The `connection-log` fixture (the connection log, `features/cloud/connection-log.tsx`,
open over 「这台设备」's rows with a weak network's few minutes in it, the page
before a reload first, on a fixed clock) adds, in English, zh-CN, zh-TW and
ja: the shared dialog widened for a log and inside the viewport with its 16px
margin at either width; the segmented views at 32px, their words whole and
word for word; the three actions at 28px, whole and inside the dialog (the
toolbar wraps on a phone); every line mono at 11px, wrapping inside the list
with no sideways scroll, at the newest line (within 1px of the end, or the
last line's foot in view); with the font files held back, the newest line
still in view once the webfont lands and rewraps the lines, a reader who
scrolled up left where they are when the fonts change again, the list
following the newest again once that reader comes back down in one step and
the lines grow, and no font listener left once the log closes; each page of the log
under a line of its own; V1/V2 corners and shadows; colour only on a
level marked as a signal (the neutral tokens, the ink included, are not
colour); and, closed (`&view=setting`), the row under 「这台设备」 on the
direct-connection row's edges with its 28px action (36px on touch). Outputs
`connection-log[-<lang>]-<theme>-<viewport>.png` and
`connection-log-setting-<theme>-<viewport>.png`. The cloud-bar fixture draws
the strip's connection-log icon (from 640 px up) and the path card's link.

The `session-opening` fixture (a session being opened with nothing to show
yet, `features/sessions/session-opening.tsx`: connecting, waiting for the
server's answer, the offline copy downloading from the hub with its pages and
without, retrying after `closed`) adds, in English, zh-CN, zh-TW and ja: the
spinner in the middle of the view, where it always was; one line under it
saying the stage's words (checked word for word in every language), mono at
11px, whole (no ellipsis, no clip) inside the view's 24px padding at either
width; the thin bar, 2px and square, filled to its share, only for the
copy's pages; and nothing below the view. Outputs
`session-opening-<theme>-<viewport>.png` and `session-opening-<lang>-…` for
each other language, and, in English and zh-CN, one
`session-opening-<state>[-zh-CN]-…` per stage, with the spinner held still;
each stage's free space beside its line is in `measurements.json`.

The `no-copy` fixture is the foot of a session with no copy on this device yet:
the session composer's box, read-only, its placeholder the reason the offline
copy gives — the device offline (only when the hub says so), or only the copy
missing (online, or not said yet). In English, zh-CN, zh-TW and ja: the words
themselves, the box disabled with its 1px frame (its corner on the ladder, no
shadow but a token's), and the reason whole
in the box at either width, no line of it cut off (a phone sets form text at
16px, and the longest take two lines there). Outputs `no-copy-<theme>-<viewport>.png` and
`no-copy-<lang>-…` for each other language, the fixture alone.

The `session-from-copy` fixture (droppen.app on the machine itself opening a
session from the device's copy of it, `features/sessions/feed-from-copy.ts`:
the real session view, routed as the app routes it, while the machine has not
answered yet) adds, in English and zh-CN: the copy's transcript drawn from its
first item to its last; over it the banner that says it is the copy saved on
this device, in its existing words, mono at 11px and whole (no ellipsis, no
clip) at either width; no loading line anywhere; and under it the composer
waiting for the machine's state, its box editable and saying it is loading
the session (#571's words), its send button disabled. Nothing only that state
can say is shown meanwhile: the composer's row holds attach and send alone (no
model, effort or permission, which would be the defaults, nothing to pick, no
quota, which would be the local login's, and no context), and the header names
no account and no agent name (the copy's row holds one, of a CLI since gone).
Then the same session once the machine has answered
(`&state=live`): no banner, the box free, and the session's own model, effort,
permission, account quota and context in the row and its account in the
header, with the name its running CLI goes by on a chip in the metadata row:
20px, its corner on the ladder, mono 11px, the name whole, titled with what
the name is for (in
English and zh-CN). How far the composer's top edge, its row and the header's metadata
moved between the two is in `measurements.json` (`session-from-copy-shift`).
And the same session with the machine away (`&state=offline`): the page on
the copy through cloud mode's switching transport and the offline transport,
the transcript the copy serves, the composer read-only with the copy's reason
in its existing words, and again nothing only the machine's state can say —
no model, effort or permission (they would be the static fallback list's),
no quota (the local login's) and no context in the row, no mark there and
nothing to press or open, and no account and no agent name in the header.
Outputs `session-from-copy[-live|-offline][-zh-CN]-<theme>-<viewport>.png`.

The `acp-permission` fixture (the session composer's pickers,
`features/sessions/composer-controls.tsx`) checks, in English and zh-CN, that
an effort rung and a permission mode read the same in every language: the
closed chips and every row of the open lists say the identifier itself (`low` …
`ultra`, `acceptEdits` … `bypassPermissions`) for a Claude Code session
(`&source=claude`), and an Antigravity session's say the agent's own labels,
then "Turbo" with what it does in the page's words. The lists keep their row
height and width; a bypass and Turbo are drawn in the danger colour. Outputs
`acp-permission-{default,turbo}[-zh-CN][-open]-<theme>-<viewport>.png` and
`acp-permission-claude-{plan,bypassPermissions}[-zh-CN][-effort-open|-permission-open]-<theme>-<viewport>.png`.

The `cross-session` fixture (`web/ui-audit/cross-session.tsx`) draws messages
from other sessions and Droppen's receipts, flat and in bubbles, with a
session list and peeks of its own. It checks V1–V5 and no horizontal overflow
over the transcript and over a sender's open card; that no message from
another session is signed USER and each has its own bubble; and the card: on a
desktop the sender's name is a link that opens its card on hover and on
keyboard focus, on a phone a tap on the name opens it with the way into the
session, Escape closes it, and it stays inside the viewport. Outputs
`cross-session-<theme>-<viewport>.png` and `cross-session-card-<theme>-<viewport>.png`.

The `mcp-notice` fixture (`web/ui-audit/mcp-notice.tsx`) draws a session's
lines about the extra MCP servers it runs without, between ordinary turns, in
both transcript styles. It checks that each is a warn signal naming its
servers, V1/V2 corners and shadows, with nothing overflowing, and writes
`mcp-notice-<theme>-<viewport>.png`, plus `mcp-notice-<lang>-light-desktop.png`
for each language the app ships.

The `mcp` fixture mounts MCP servers against the synthetic preview data.
It checks all four languages, the enabled failure count, long details,
the row menu, and the empty list with its add and import actions.
It writes `mcp-<state>-<lang>-<theme>-<viewport>.png`.

The `rail-hint` fixture (desktop only: a phone has no hover) draws two rail
entries with their hover hint (`components/ui/rail-hint.tsx`): no hint at
rest, then, on hover, the entry's label on the pop surface with its 1px line,
a 6px corner, the popover shadow and V1/V2. Outputs
`rail-hint-<theme>-desktop.png`.

The `list` fixture reuses the synthetic `list-showcase` preview. It measures
V1–V5 on the rows, details, list states and portalled menu, V7 on buttons,
switches and menu items, and V10 on visible primary actions. V14 covers both
densities, separators, shared columns and empty slots, focus outlines during
keyboard navigation and overflow with long details open. Run
`pnpm ui-audit --fixture list --check` to capture
`list-{rows,expanded,menu}-<theme>-<viewport>.png`.

The `voice` fixture (`web/ui-audit/voice.tsx`) draws Settings › Voice input's
real provider list with four synthetic providers (a default, one without a
key, a custom OpenAI-compatible address, one more), alone and with the form
open to add and to edit, in each language the app ships. It checks V1–V5 over
the list and the open dialog, 28px actions, 32px fields (40px on a phone),
one default, the provider without a key flagged as a warn signal, a key field
that is a password field and opens empty, no untranslated add button and no
horizontal overflow, and writes `voice-<form>[-<lang>]-<theme>-<viewport>.png`
(`<form>` is `list`, `add` or `edit`).

The `voice-recording` fixture (`web/ui-audit/voice-recording.tsx`) draws the
composer's recording modal with no microphone, in each state (asking for the
microphone, recording, the last 15 s, transcribing, a failure, the microphone
refused) and each language the app ships; the waveform takes a fixed 4 s of a
synthetic voice. It checks V1–V4 over the dialog and its backdrop, a centred
dialog at most 26rem wide on a desktop and a full-width bottom sheet with a
44px header and a 36px × on a phone, the footer's two 44px sans 14px / 500
buttons (cancel or close on the left, stop or record again filling the rest,
with the focus), the 64px waveform across the content (blank while the
microphone is asked for), the 12px status and hint lines and the mono 14px
time, the last 15 s as a warn signal, no sideways clipping and no English
footer on a translated page; and, with less motion asked for, the 8px level
bar instead of the waveform. It writes
`voice-recording-<state>[-<lang>]-<theme>-<viewport>.png` and
`voice-recording-reduced-<theme>-<viewport>.png`.

The fixture deliberately exercises the target state, so on a revision that
still has the old controls these checks fail. That is the point: run it before
and after, and do not merge with a failing check.

## The fixture

`web/ui-audit/main.tsx` has two fixtures:

- `settings` imports the real `SelectField`, `Input`, `Tabs`, `Button`,
  `Switch` and `Checkbox` and reproduces the settings-row composition.
- `devices` imports the real `DeviceRow` and `SectionHead` and renders five
  fixed views (this host, an online host, an offline host with a copy, a
  browser, one waiting for approval) in the real card grid.

Neither is a product page and neither makes requests.

- `web/src/index.css` excludes it with `@source not "../ui-audit"`: the fixture
  must never change the production stylesheet or its hash. Every class in the
  fixture therefore has to be one that already occurs in `web/src`; copy the
  strings from the real page.
- When a change touches a surface the fixture does not render, extend the
  fixture first (the real composition, same classes, `data-audit-row` for a
  row), then audit. A page that cannot be composed without the app context can
  be measured with `--url` against a local instance.

## Evidence level

Fixture = the real components and the real JSX composition, with no API,
router, machine context or live data. It proves component and row geometry,
computed typography, and interaction states. It does not prove a live page's
data-dependent layout (long names, empty lists, many devices) — those need a
state fixture or a local instance.
