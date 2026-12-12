import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import * as React from "react";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { List, ListRow, ListState } = await import("../src/components/ui/list.js");
const { Switch } = await import("../src/components/ui/switch.js");
const { Button } = await import("../src/components/ui/button.js");
const { DropdownMenu, DropdownMenuTrigger, DropdownMenuContent, DropdownMenuItem } =
  await import("../src/components/ui/dropdown-menu.js");

let root: ReturnType<typeof createRoot> | undefined;

afterEach(async () => {
  await act(async () => root?.unmount());
  root = undefined;
});
after(() => window.close());

async function render(node: React.ReactNode) {
  root ??= createRoot(container);
  await act(async () => root?.render(node));
}

function get(selector: string, parent: ParentNode = container) {
  const element = parent.querySelector<HTMLElement>(selector);
  assert.ok(element, selector);
  return element;
}

async function press(key: string) {
  const target = document.activeElement!;
  for (const type of ["keydown", "keyup"]) {
    await act(async () => {
      target.dispatchEvent(new KeyboardEvent(type, { key, bubbles: true, cancelable: true }));
    });
  }
  await act(async () => void await new Promise((resolve) => setTimeout(resolve, 25)));
}

test("only the title occupies a cell when optional slots are absent", async () => {
  await render(
    <List label="Examples" density="compact">
      <ListRow title="A" />
      <ListRow title="B" leading={false} badges={null} secondary="" status={false} details={null} actions={[]} />
    </List>,
  );
  const rows = get('ul[aria-label="Examples"][data-density="compact"]').children;
  assert.equal(rows.length, 2);
  for (const row of rows) {
    assert.equal(row.tagName, "LI");
    assert.equal(row.tabIndex, -1);
    assert.equal(row.children.length, 1);
    const summary = get("[data-list-summary]", row);
    assert.equal(summary.childElementCount, 1);
    assert.ok(summary.firstElementChild?.hasAttribute("data-list-main"));
    assert.equal(row.querySelectorAll("button").length, 0);
  }
});

test("pending, empty and failed states replace the list and each other", async () => {
  let retries = 0;
  for (const kind of ["loading", "error", "empty", null] as const) {
    const retry = <Button onClick={() => retries++}>Retry</Button>;
    await render(
      <List label="Servers" state={kind && <ListState kind={kind} action={kind === "error" && retry}>{kind}</ListState>}>
        <ListRow title="A" />
      </List>,
    );
    assert.equal(container.querySelectorAll("li").length, kind ? 0 : 1);
    assert.equal(container.querySelectorAll("ul").length, kind ? 0 : 1);
    assert.equal(container.querySelectorAll("[data-list-state]").length, kind ? 1 : 0);
    assert.equal(!!container.querySelector('[aria-busy="true"] svg'), kind === "loading");
    assert.equal(!!container.querySelector("button"), kind === "error");
    if (kind) assert.equal(get(kind === "error" ? '[role="alert"]' : '[role="status"]').textContent, kind);
    if (kind === "error") await act(async () => get("button").click());
  }
  assert.equal(retries, 1);
});

test("saved row errors stay silent on load and only a caller's local status reports a retry", async () => {
  function Servers() {
    const [retried, setRetried] = React.useState(false);
    return (
      <List label="Servers">
        <ListRow
          title="A"
          error={!retried && "Timed out"}
          status={<span role="status">{retried ? "Ready" : null}</span>}
          actions={<Button onClick={() => setRetried(true)}>Retry</Button>}
        />
        <ListRow title="B" error="Unavailable" />
      </List>
    );
  }
  await render(<List label="Servers" state={<ListState kind="loading">Loading</ListState>} />);
  await render(<Servers />);
  const errors = () => [...container.querySelectorAll('[data-signal="failed"]')].map((el) => el.textContent);
  const live = () => [...container.querySelectorAll('[role="alert"], [role="status"], [aria-live]')];
  assert.deepEqual(errors(), ["Timed out", "Unavailable"]);
  assert.equal(live().length, 1);
  const result = get('[role="status"]');
  assert.equal(result.textContent, "");
  await act(async () => get("button").click());
  assert.deepEqual(errors(), ["Unavailable"]);
  assert.equal(live().length, 1);
  assert.ok(live()[0] === result);
  assert.equal(result.textContent, "Ready");
});

test("disclosures independently control stable, unique detail regions", async () => {
  await render(
    <List label="Servers">
      <ListRow title="A" details="One" detailsLabel="Details for A" error="Timed out" />
      <ListRow title="B" details="Two" defaultExpanded />
    </List>,
  );
  const a = get('button[aria-label="Details for A"]');
  const b = get("button[aria-labelledby]");
  assert.equal(document.getElementById(b.getAttribute("aria-labelledby")!)?.textContent, "B");
  const details = (button: HTMLElement) => document.getElementById(button.getAttribute("aria-controls")!)!;
  const first = details(a);
  const second = details(b);
  assert.notEqual(first.id, second.id);
  assert.equal(first.textContent, "One");
  assert.equal(second.textContent, "Two");
  assert.ok(!get('[data-signal="failed"]').closest("[hidden]"));
  function check(one: boolean, two: boolean) {
    for (const [button, region, expanded] of [[a, first, one], [b, second, two]] as const) {
      assert.equal(button.getAttribute("aria-expanded"), String(expanded));
      assert.ok(details(button) === region);
      assert.equal(region.hidden, !expanded);
    }
  }
  check(false, true);
  a.focus();
  await act(async () => a.click());
  assert.ok(document.activeElement === a);
  check(true, true);
  await act(async () => b.click());
  check(true, false);
});

test("a controlled disclosure waits for the caller's value", async () => {
  const changes: boolean[] = [];
  const view = (expanded: boolean) => (
    <List label="Servers">
      <ListRow title="A" details="One" expanded={expanded} onExpandedChange={(open) => changes.push(open)} />
    </List>
  );
  await render(view(false));
  await act(async () => get("button").click());
  assert.deepEqual(changes, [true]);
  assert.equal(get("button").getAttribute("aria-expanded"), "false");
  await render(view(true));
  assert.equal(get("button").getAttribute("aria-expanded"), "true");
});

test("Tab order follows disclosure, switch, action, menu, then visible details. Escape returns focus", async () => {
  let toggled = false;
  let tested = false;
  await render(
    <List label="Servers">
      <ListRow
        title="A"
        detailsLabel="Details"
        details={<Button>Copy</Button>}
        toggle={<Switch label="Enable" labelHidden on={false} onChange={(on) => { toggled = on; }} />}
        actions={
          <>
            <Button onClick={() => { tested = true; }}>Test</Button>
            <DropdownMenu>
              <DropdownMenuTrigger aria-label="More" />
              <DropdownMenuContent>
                <DropdownMenuItem>Edit</DropdownMenuItem>
                <DropdownMenuItem>Remove</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </>
        }
      />
    </List>,
  );
  // jsdom has no Tab default action. The browser audit also drives physical Tab presses.
  const order = () => [...container.querySelectorAll("button")]
    .filter((el) => !el.closest("[hidden]") && !el.disabled && el.tabIndex === 0)
    .map((el) => el.getAttribute("aria-label") ?? el.textContent);
  const controls = ["Details", "Enable", "Test", "More"];
  assert.deepEqual(order(), controls);
  const disclosure = get('[aria-label="Details"]');
  await act(async () => get('[role="switch"]').click());
  await act(async () => get("[data-list-actions] > button").click());
  assert.ok(toggled && tested);
  assert.equal(disclosure.getAttribute("aria-expanded"), "false");
  const trigger = get('[aria-label="More"]');
  trigger.focus();
  await press("ArrowDown");
  assert.equal(trigger.getAttribute("aria-expanded"), "true");
  assert.equal(document.activeElement?.textContent, "Edit");
  await press("ArrowDown");
  assert.equal(document.activeElement?.textContent, "Remove");
  await press("Escape");
  assert.ok(document.activeElement === trigger);
  assert.equal(disclosure.getAttribute("aria-expanded"), "false");
  await act(async () => disclosure.click());
  assert.deepEqual(order(), [...controls, "Copy"]);
});
