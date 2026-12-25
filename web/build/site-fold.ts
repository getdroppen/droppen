/**
 * One page out of many drawings of it (`src/site/reader.ts`): the parts that
 * depend on the reader are drawn once for each value, side by side, each
 * naming the values it is for; the rest of the page is there once.
 *
 * Which parts those are is not listed anywhere. The build draws the page for
 * every value and compares, so a page that comes to depend on something in
 * one more place is folded there too. Then it checks its own work: whatever
 * the reader, taking the others' parts out must leave exactly the page as
 * drawn for that reader. A page that differs in a way this cannot fold fails
 * the build.
 */
import type { Dimension, Reader } from "../src/site/reader";

export interface Folding {
  /** Every value of each dimension; the first is the page's own. */
  values: Readonly<Record<Dimension, readonly string[]>>;
  /** The attribute that names the values an element is for, and how it names one. */
  attr: string;
  token(dimension: Dimension, value: string): string;
  /** Takes out of a page what is not for this reader. */
  settle(root: ParentNode, reader: Reader): void;
  /** `html` as a detached element's content. */
  parse(html: string): Element;
  /**
   * Elements to fold whole when anything inside them differs: one whose
   * children are styled by their place (`:first-child`, `:last-child`), which
   * another reader's copy beside them would take.
   */
  whole: readonly string[];
  /** Attributes that may differ without the page looking any different, by the elements they are on. */
  ignored: Readonly<Record<string, readonly string[]>>;
}

type Path = number[];

function elementAt(root: Node, path: Path): Element {
  let node = root;
  for (const index of path) node = node.childNodes[index]!;
  return node as Element;
}

function pathOf(root: Node, el: Node): Path {
  const path: Path = [];
  for (let node = el; node !== root; node = node.parentNode!) path.unshift([...node.parentNode!.childNodes].indexOf(node as ChildNode));
  return path;
}

/** Whether the two elements are the same tag with the same attributes. */
function sameTag(a: Element, b: Element): boolean {
  if (a.tagName !== b.tagName || a.attributes.length !== b.attributes.length) return false;
  return [...a.attributes].every((attribute) => b.getAttribute(attribute.name) === attribute.value);
}

/** The elements of `a` that are not as they are in `b`, outermost first and none inside another. */
export function differing(a: Element, b: Element, whole: readonly string[] = []): Element[] {
  if (a.outerHTML === b.outerHTML) return [];
  const found: Element[] = [];
  const visit = (x: Element, y: Element) => {
    const xs = [...x.childNodes];
    const ys = [...y.childNodes];
    const alike = xs.length === ys.length && xs.every((node, i) => node.nodeType === ys[i]!.nodeType && (node.nodeType === 1 || node.nodeValue === ys[i]!.nodeValue));
    if (!sameTag(x, y) || !alike) {
      found.push(x);
      return;
    }
    xs.forEach((node, i) => {
      if (node.nodeType === 1 && (node as Element).outerHTML !== (ys[i] as Element).outerHTML) visit(node as Element, ys[i] as Element);
    });
  };
  visit(a, b);
  const lifted = found.map((el) => whole.map((selector) => el.closest(selector)).find((outer) => outer && a.contains(outer)) ?? el);
  return [...new Set(lifted)].filter((el, _, all) => !all.some((other) => other !== el && other.contains(el)));
}

function each(values: Folding["values"], dimensions: readonly Dimension[]): Record<string, string>[] {
  return dimensions.reduce<Record<string, string>[]>((out, dimension) => out.flatMap((reader) => values[dimension].map((value) => ({ ...reader, [dimension]: value }))), [{}]);
}

/** The page `draw` draws, for every reader at once. `name` is for the errors. */
export function fold(name: string, draw: (reader: Reader) => string, base: Reader, folding: Folding): string {
  const { attr, ignored, parse, settle, token, values, whole } = folding;
  const comparable = (root: Element) => {
    for (const [selector, attributes] of Object.entries(ignored)) {
      for (const el of root.querySelectorAll(selector)) for (const attribute of attributes) el.removeAttribute(attribute);
    }
    return root;
  };
  const drawn = (reader: Reader) => comparable(parse(draw(reader)));
  const page = parse(draw(base));
  if (page.querySelector(`[${attr}]`)) throw new Error(`${name}: the page itself uses ${attr}`);
  const plain = drawn(base);
  const taken: Element[] = [];
  const parts: { el: Element; copies: Element[] }[] = [];
  const mattering: Dimension[] = [];
  for (const dimension of Object.keys(values) as Dimension[]) {
    const pages = values[dimension].map((value) => ({ value, root: drawn({ ...base, [dimension]: value }) }));
    const paths = new Map<string, Path>();
    for (const { root } of pages) for (const el of differing(plain, root, whole)) paths.set(pathOf(plain, el).join("."), pathOf(plain, el));
    if (paths.size === 0) continue;
    mattering.push(dimension);
    // A part inside another value's larger part goes with it.
    const outermost = [...paths].filter(([key]) => ![...paths.keys()].some((other) => other !== key && `${key}.`.startsWith(`${other}.`)));
    for (const [key, path] of outermost) {
      if (path.length === 0) throw new Error(`${name}: the whole page depends on the reader's ${dimension}`);
      const el = elementAt(page, path);
      if (taken.some((other) => other === el || other.contains(el) || el.contains(other))) throw new Error(`${name}: the part at ${key} depends on more than the reader's ${dimension}`);
      taken.push(el);
      const byHtml = new Map<string, { copy: Element; tokens: string[] }>();
      for (const { value, root } of pages) {
        const copy = elementAt(root, path);
        const same = byHtml.get(copy.outerHTML);
        if (same) same.tokens.push(token(dimension, value));
        else byHtml.set(copy.outerHTML, { copy, tokens: [token(dimension, value)] });
      }
      parts.push({
        el,
        copies: [...byHtml.values()].map(({ copy, tokens }) => {
          const own = page.ownerDocument.importNode(copy, true);
          own.setAttribute(attr, tokens.join(" "));
          return own;
        }),
      });
    }
  }
  for (const { el, copies } of parts) el.replaceWith(...copies);

  // Two of a reader's settings may matter only together: then neither was seen to, and the page must not differ for them.
  const first = new Map<string, string>();
  for (const some of each(values, Object.keys(values) as Dimension[])) {
    const html = draw({ ...base, ...some } as Reader);
    const key = mattering.map((dimension) => some[dimension]).join(" ");
    const other = first.get(key);
    if (other === undefined) first.set(key, html);
    else if (other !== html && comparable(parse(other)).innerHTML !== comparable(parse(html)).innerHTML) throw new Error(`${name}: the page for ${JSON.stringify(some)} depends on more than the reader's ${mattering.join(", ") || "nothing"}`);
  }
  for (const some of each(values, mattering)) {
    const reader = { ...base, ...some } as Reader;
    const settled = page.cloneNode(true) as Element;
    settle(settled, reader);
    if (comparable(settled).innerHTML !== drawn(reader).innerHTML) throw new Error(`${name}: the page for ${JSON.stringify(some)} is not what is left of the one for every reader`);
  }
  return page.innerHTML;
}
