// A phone's layout is the same pane tree shown `solo`: the routed view alone,
// at full size, the other panes mounted and hidden. Going solo and back, as
// the window crosses the breakpoint, builds nothing anew: the routed view's
// composer is the same field, with its text, selection and focus; a pane
// beside it is hidden (and told so), then shown again, mounted once.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootVoiceTest } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { PaneTreeView } = await import("../src/app/pane-tree-view.js");
const { paneTreeApi } = await import("../src/app/pane-tree.js");
const { usePaneTreeVisible } = await import("../src/lib/pane-visibility.js");
type PaneNode = import("../src/app/pane-tree.js").PaneNode;

const main = { type: "leaf" as const, id: "main", content: { kind: "main" as const } };
const beside = { type: "leaf" as const, id: "files", content: { kind: "files" as const } };
const split: PaneNode = { type: "split", id: "s", direction: "row", ratio: 0.5, children: [beside, main] };

let mounts = 0;
let besideShown: boolean | null = null;
function Beside() {
  React.useEffect(() => void mounts++, []);
  besideShown = usePaneTreeVisible();
  return <span data-beside="">the other pane</span>;
}

let setSolo: (solo: boolean) => void = () => undefined;
function Tree({ root }: { root: PaneNode }) {
  const [solo, set] = React.useState(false);
  setSolo = set;
  const api = React.useMemo(() => paneTreeApi({ root, focusedId: "main" }, () => undefined), [root]);
  return <PaneTreeView api={api} solo={solo} renderLeaf={(leaf) => (leaf.id === "main" ? <voice.Composer name="a" initial="draft OLD suffix" /> : <Beside />)} />;
}

const hiddenUp = (node: Element | null) => {
  for (let at = node; at; at = at.parentElement) if (at.classList.contains("hidden")) return true;
  return false;
};

for (const [name, root] of [["unsplit", main as PaneNode], ["beside another pane", split]] as const) {
  test(`${name}: going solo and back keeps the routed view's composer — the same field, its text, selection and focus`, async (t) => {
    mounts = 0;
    voice.microphone();
    const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <Tree root={root} />);
    t.after(() => page.unmount());
    const field = voice.field()!;
    await React.act(async () => {
      field.focus();
      field.setSelectionRange(6, 9);
    });
    for (const solo of [true, false, true]) {
      await React.act(async () => setSolo(solo));
      assert.ok(voice.field() === field, `the same field (solo ${solo})`);
      assert.ok(document.activeElement === field, "still focused");
      assert.deepEqual([field.selectionStart, field.selectionEnd], [6, 9]);
      assert.equal(field.value, "draft OLD suffix");
      assert.equal(document.querySelector('[data-pane-id="main"]')?.hasAttribute("data-pane-solo"), solo);
      if (root === split) {
        const other = document.querySelector("[data-beside]");
        assert.ok(other, "the other pane stays mounted");
        assert.equal(hiddenUp(other), solo, "hidden while solo");
        assert.equal(besideShown, !solo, "and told so");
        assert.equal(mounts, 1, "mounted once");
      }
    }
  });
}
