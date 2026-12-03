/**
 * `phosphorTrim()` — strip unused icon weights from `@phosphor-icons/react`
 * at build time, and guard every call site in `src/` against using a weight
 * that was stripped.
 *
 * Every Phosphor icon ships all six weights (`thin`, `light`, `regular`,
 * `bold`, `fill`, `duotone`) inside `dist/defs/<Name>.es.js`, so roughly 84%
 * of the icon bytes in the bundle are outlines the UI never renders
 * (`src/lib/icon.ts` sets `regular` app-wide). Removing the unused entries
 * from each icon's `Map` keeps only the allowlisted weights, and auditing
 * `src/` at build start guarantees no future change can silently render a
 * blank icon by requesting a stripped weight.
 */
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import ts from "typescript";
import type { Plugin } from "vite";

export type PhosphorWeight = "thin" | "light" | "regular" | "bold" | "fill" | "duotone";

/** Weights kept on every Phosphor icon. */
export const DEFAULT_PHOSPHOR_WEIGHTS: readonly PhosphorWeight[] = ["regular"];

/**
 * Per-icon extra weights kept in addition to {@link DEFAULT_PHOSPHOR_WEIGHTS}.
 * Keys are the canonical Phosphor def names (without the `Icon` suffix, e.g.
 * `WindowsLogo` for `WindowsLogoIcon`).
 */
export const EXTRA_PHOSPHOR_WEIGHTS: Readonly<Record<string, readonly PhosphorWeight[]>> = {
  WindowsLogo: ["fill"],
};

const PHOSPHOR_PKG = "@phosphor-icons/react";
const DEF_FILE = /\/@phosphor-icons\/react\/dist\/defs\/([A-Za-z0-9_-]+)(?:\.es)?\.(?:mjs|js)(?:\?|$)/;

/** Canonical def name for an imported Phosphor icon component (`WindowsLogoIcon` → `WindowsLogo`). */
export function canonicalIconName(exportedName: string): string {
  return exportedName.endsWith("Icon") && exportedName.length > 4 ? exportedName.slice(0, -4) : exportedName;
}

/** The weights kept for `iconName` (canonical def name or `*Icon` component name). */
export function allowedWeightsFor(iconName: string): ReadonlySet<PhosphorWeight> {
  const canonical = canonicalIconName(iconName);
  const extra = EXTRA_PHOSPHOR_WEIGHTS[canonical] ?? [];
  return new Set<PhosphorWeight>([...DEFAULT_PHOSPHOR_WEIGHTS, ...extra]);
}

export interface TrimResult {
  code: string;
  kept: string[];
  removed: string[];
}

/**
 * Trim a `@phosphor-icons/react/dist/defs/<Name>.es.js` module so its weight
 * `Map` keeps only `allowed`. Throws if the module no longer matches the
 * expected `new Map([[weight, …], …])` shape or if any allowed weight is
 * missing — failing loudly rather than silently emitting an empty icon.
 */
export function trimPhosphorDef(
  code: string,
  iconName: string,
  allowed: ReadonlySet<string> = allowedWeightsFor(iconName),
): TrimResult {
  const sf = ts.createSourceFile(`${iconName}.es.js`, code, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  let targetArray: ts.ArrayLiteralExpression | null = null;

  const findMap = (node: ts.Node): void => {
    if (targetArray) return;
    if (
      ts.isNewExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.text === "Map" &&
      node.arguments?.length === 1 &&
      ts.isArrayLiteralExpression(node.arguments[0]!)
    ) {
      targetArray = node.arguments[0]!;
      return;
    }
    ts.forEachChild(node, findMap);
  };
  findMap(sf);

  if (!targetArray) {
    throw new Error(`[phosphor-trim] ${iconName}: expected new Map([...]) in Phosphor def module`);
  }

  const arr = targetArray as ts.ArrayLiteralExpression;
  const keptSlices: string[] = [];
  const kept: string[] = [];
  const removed: string[] = [];

  for (const el of arr.elements) {
    if (!ts.isArrayLiteralExpression(el) || el.elements.length !== 2 || !ts.isStringLiteral(el.elements[0]!)) {
      throw new Error(`[phosphor-trim] ${iconName}: unexpected entry in Phosphor weight Map`);
    }
    const weight = el.elements[0]!.text;
    if (allowed.has(weight)) {
      kept.push(weight);
      keptSlices.push(code.slice(el.getStart(sf), el.getEnd()));
    } else {
      removed.push(weight);
    }
  }

  const missing = [...allowed].filter((w) => !kept.includes(w));
  if (missing.length > 0) {
    throw new Error(`[phosphor-trim] ${iconName}: allowlisted weight(s) not found in def: ${missing.join(", ")}`);
  }

  const trimmed = `${code.slice(0, arr.getStart(sf))}[${keptSlices.join(",")}]${code.slice(arr.getEnd())}`;
  return { code: trimmed, kept, removed };
}

/** Extract a static string literal from a JSX attribute value, or `null` when dynamic/missing. */
function staticJsxString(initializer: ts.JsxAttributeValue | undefined): string | null {
  if (!initializer) return null;
  if (ts.isStringLiteral(initializer)) return initializer.text;
  if (ts.isJsxExpression(initializer) && initializer.expression) {
    const expr = unwrapExpression(initializer.expression);
    if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) return expr.text;
  }
  return null;
}

function unwrapExpression(expr: ts.Expression): ts.Expression {
  let cur = expr;
  while (ts.isParenthesizedExpression(cur) || ts.isAsExpression(cur) || ts.isSatisfiesExpression(cur)) {
    cur = cur.expression;
  }
  return cur;
}

/**
 * Inspect a single TypeScript/TSX file for Phosphor icon `weight` props or
 * context overrides that are not covered by {@link DEFAULT_PHOSPHOR_WEIGHTS}
 * and {@link EXTRA_PHOSPHOR_WEIGHTS}.
 */
export function auditPhosphorSource(fileLabel: string, source: string): string[] {
  const kind = fileLabel.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  const sf = ts.createSourceFile(fileLabel, source, ts.ScriptTarget.Latest, true, kind);
  const violations: string[] = [];

  // Map local identifier → canonical def name for named imports from @phosphor-icons/react.
  const phosphorIcons = new Map<string, string>();
  const phosphorNamespaces = new Set<string>();
  const iconContextNames = new Set<string>();
  let importsPhosphor = false;

  for (const stmt of sf.statements) {
    if (!ts.isImportDeclaration(stmt) || !ts.isStringLiteral(stmt.moduleSpecifier)) continue;
    const mod = stmt.moduleSpecifier.text;
    if (mod !== PHOSPHOR_PKG) continue;
    importsPhosphor = true;
    const clause = stmt.importClause;
    if (!clause?.namedBindings) continue;
    if (ts.isNamespaceImport(clause.namedBindings)) {
      phosphorNamespaces.add(clause.namedBindings.name.text);
    } else if (ts.isNamedImports(clause.namedBindings)) {
      for (const spec of clause.namedBindings.elements) {
        if (spec.isTypeOnly || clause.isTypeOnly) continue;
        const exported = spec.propertyName?.text ?? spec.name.text;
        const local = spec.name.text;
        if (exported === "IconContext") iconContextNames.add(local);
        else phosphorIcons.set(local, canonicalIconName(exported));
      }
    }
  }

  const loc = (node: ts.Node) => {
    const { line } = sf.getLineAndCharacterOfPosition(node.getStart(sf));
    return `${fileLabel}:${line + 1}`;
  };

  const defaultAllowed = new Set<string>(DEFAULT_PHOSPHOR_WEIGHTS);

  // Guard `src/lib/icon.ts` `ICON_WEIGHT` so the global default cannot drift off the allowlist.
  const isIconConvention = /(?:^|\/)lib\/icon\.ts$/.test(fileLabel);

  const checkElement = (tagName: ts.JsxTagNameExpression, attributes: ts.JsxAttributes, node: ts.Node) => {
    // Check `<IconContext.Provider value={{ weight: ... }}>`
    if (ts.isPropertyAccessExpression(tagName) && ts.isIdentifier(tagName.expression) && iconContextNames.has(tagName.expression.text) && tagName.name.text === "Provider") {
      for (const prop of attributes.properties) {
        if (!ts.isJsxAttribute(prop) || prop.name.getText(sf) !== "value") continue;
        if (!prop.initializer || !ts.isJsxExpression(prop.initializer) || !prop.initializer.expression) continue;
        const val = unwrapExpression(prop.initializer.expression);
        // `ICON_CONTEXT` is validated in `lib/icon.ts`; inline objects must only use DEFAULT_PHOSPHOR_WEIGHTS.
        if (ts.isIdentifier(val) && val.text === "ICON_CONTEXT") continue;
        if (ts.isObjectLiteralExpression(val)) {
          const weightProp = val.properties.find(
            (p): p is ts.PropertyAssignment => ts.isPropertyAssignment(p) && ((ts.isIdentifier(p.name) && p.name.text === "weight") || (ts.isStringLiteral(p.name) && p.name.text === "weight")),
          );
          if (!weightProp) continue;
          const expr = unwrapExpression(weightProp.initializer);
          if ((ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) && defaultAllowed.has(expr.text)) continue;
          violations.push(`${loc(weightProp)}: IconContext.Provider sets a non-default Phosphor weight (allowed globally: ${DEFAULT_PHOSPHOR_WEIGHTS.join(", ")})`);
        } else {
          violations.push(`${loc(prop)}: IconContext.Provider uses a dynamic value that cannot be checked against trimmed Phosphor weights`);
        }
      }
      return;
    }

    // Resolve whether this JSX tag is a Phosphor icon (direct import, namespace import, or dynamic component with a weight prop).
    let canonical: string | null = null;
    let isKnownPhosphor = false;
    if (ts.isIdentifier(tagName) && phosphorIcons.has(tagName.text)) {
      canonical = phosphorIcons.get(tagName.text)!;
      isKnownPhosphor = true;
    } else if (ts.isPropertyAccessExpression(tagName) && ts.isIdentifier(tagName.expression) && phosphorNamespaces.has(tagName.expression.text)) {
      canonical = canonicalIconName(tagName.name.text);
      isKnownPhosphor = true;
    }

    // Also guard `<Icon weight=... />` when a component variable/prop is given a `weight` prop in a file that references Phosphor or IconComponent.
    const isCapitalizedComponent = ts.isIdentifier(tagName) && /^[A-Z]/.test(tagName.text);
    const shouldCheckWeight = isKnownPhosphor || (isCapitalizedComponent && (importsPhosphor || source.includes("IconComponent")));
    if (!shouldCheckWeight) return;

    for (const prop of attributes.properties) {
      if (!ts.isJsxAttribute(prop) || prop.name.getText(sf) !== "weight") continue;
      const value = staticJsxString(prop.initializer);
      if (value === null) {
        violations.push(
          `${loc(prop)}: <${tagName.getText(sf)} weight={...}> uses a dynamic Phosphor weight; use a static allowlisted weight or add it to EXTRA_PHOSPHOR_WEIGHTS in build/phosphor-trim.ts`,
        );
        continue;
      }
      const allowed = canonical ? allowedWeightsFor(canonical) : defaultAllowed;
      if (!allowed.has(value as PhosphorWeight)) {
        violations.push(
          `${loc(prop)}: <${tagName.getText(sf)} weight="${value}"> is stripped at build time (allowed: ${[...allowed].join(", ")}); add it to EXTRA_PHOSPHOR_WEIGHTS in build/phosphor-trim.ts`,
        );
      }
    }
    void node;
  };

  const visit = (node: ts.Node): void => {
    if (isIconConvention && ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.name.text === "ICON_WEIGHT") {
      const init = node.initializer ? unwrapExpression(node.initializer) : null;
      if (!init || (!ts.isStringLiteral(init) && !ts.isNoSubstitutionTemplateLiteral(init)) || !defaultAllowed.has(init.text)) {
        violations.push(`${loc(node)}: ICON_WEIGHT must be one of DEFAULT_PHOSPHOR_WEIGHTS (${DEFAULT_PHOSPHOR_WEIGHTS.join(", ")})`);
      }
    }
    if (ts.isJsxSelfClosingElement(node)) {
      checkElement(node.tagName, node.attributes, node);
    } else if (ts.isJsxOpeningElement(node)) {
      checkElement(node.tagName, node.attributes, node);
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return violations;
}

function walkSourceFiles(dir: string, out: string[] = []): string[] {
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, ent.name);
    if (ent.isDirectory()) walkSourceFiles(full, out);
    else if (/\.(?:ts|tsx)$/.test(ent.name)) out.push(full);
  }
  return out;
}

/** Audit every TypeScript/TSX source file under `srcDir` for disallowed Phosphor weights. */
export function auditPhosphorWeights(srcDir: string): string[] {
  const violations: string[] = [];
  for (const file of walkSourceFiles(srcDir).sort()) {
    const label = relative(srcDir, file).replace(/\\/g, "/");
    violations.push(...auditPhosphorSource(label, readFileSync(file, "utf8")));
  }
  return violations;
}

/** Vite build plugin: verify `src/` Phosphor weight usage and strip unused weights from Phosphor defs. */
export function phosphorTrim(options: { srcDir?: string } = {}): Plugin {
  let root = process.cwd();
  let trimmedCount = 0;
  return {
    name: "droppen-phosphor-trim",
    apply: "build",
    enforce: "pre",
    configResolved(config) {
      root = config.root;
    },
    buildStart() {
      trimmedCount = 0;
      const srcDir = options.srcDir ?? join(root, "src");
      const violations = auditPhosphorWeights(srcDir);
      if (violations.length > 0) {
        this.error(
          `[phosphor-trim] Disallowed or dynamic Phosphor icon weight(s) found:\n  - ${violations.join("\n  - ")}`,
        );
      }
    },
    transform(code, id) {
      const match = DEF_FILE.exec(id);
      if (!match) return null;
      const iconName = match[1]!;
      const { code: trimmed } = trimPhosphorDef(code, iconName);
      trimmedCount++;
      return { code: trimmed, map: null };
    },
    generateBundle() {
      if (trimmedCount === 0) {
        this.error(
          "[phosphor-trim] 0 Phosphor icon defs were trimmed — @phosphor-icons/react dist layout may have changed",
        );
      }
    },
  };
}
