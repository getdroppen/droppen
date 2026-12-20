/**
 * `phosphorTrim()` — strip unused icon weights from `@phosphor-icons/react`
 * at build time, fall back to `regular` at runtime if an unbundled weight is
 * ever requested, and audit `src/` at build start for disallowed weights.
 *
 * Every Phosphor icon ships all six weights (`thin`, `light`, `regular`,
 * `bold`, `fill`, `duotone`) inside `dist/defs/<Name>.es.js`, so roughly 84%
 * of the icon bytes in the bundle are outlines the UI never renders
 * (`src/lib/icon.ts` sets `regular` app-wide). Removing the unused entries
 * from each icon's `Map` keeps only the allowlisted weights; wrapping the
 * trimmed `Map` so `.get()` falls back to `regular` ensures an unexpected
 * weight degrades cleanly instead of rendering an empty `<svg>` (falling back
 * silently without a runtime warning if a call site slips past static audit),
 * while the build-time AST audit flags stripped or dynamic weights across JSX,
 * `IconContext`, and `createElement`/`jsx` call sites.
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
  Folder: ["fill"],
  WindowsLogo: ["fill"],
};

const PHOSPHOR_PKG = "@phosphor-icons/react";
const DEF_FILE = /\/@phosphor-icons\/react\/dist\/defs\/([A-Za-z0-9_-]+)(?:\.es)?\.(?:mjs|js)(?:\?|$)/;
const ALL_PHOSPHOR_WEIGHTS: ReadonlySet<string> = new Set<PhosphorWeight>(["thin", "light", "regular", "bold", "fill", "duotone"]);
/** Component identifier or property name that looks like a passed-through icon (`Icon`, `NavIcon`, `item.Icon`). */
const ICON_LIKE_NAME = /^(?:[A-Z][A-Za-z0-9]*)?Icon$/;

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
  let targetNewMap: ts.NewExpression | null = null;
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
      targetNewMap = node;
      targetArray = node.arguments[0]!;
      return;
    }
    ts.forEachChild(node, findMap);
  };
  findMap(sf);

  if (!targetArray || !targetNewMap) {
    throw new Error(`[phosphor-trim] ${iconName}: expected new Map([...]) in Phosphor def module`);
  }

  const newMapExpr = targetNewMap as ts.NewExpression;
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

  const fallbackWeight = DEFAULT_PHOSPHOR_WEIGHTS[0] ?? "regular";
  const wrappedMap = `((m)=>(m.get=(k)=>Map.prototype.get.call(m,k)??Map.prototype.get.call(m,${JSON.stringify(fallbackWeight)}),m))(new Map([${keptSlices.join(",")}]))`;
  const trimmed = `${code.slice(0, newMapExpr.getStart(sf))}${wrappedMap}${code.slice(newMapExpr.getEnd())}`;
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

  for (const stmt of sf.statements) {
    if (!ts.isImportDeclaration(stmt) || !ts.isStringLiteral(stmt.moduleSpecifier)) continue;
    const mod = stmt.moduleSpecifier.text;
    if (mod !== PHOSPHOR_PKG) continue;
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

  const staticStringValue = (expr: ts.Expression): string | null => {
    const unwrapped = unwrapExpression(expr);
    if (ts.isStringLiteral(unwrapped) || ts.isNoSubstitutionTemplateLiteral(unwrapped)) return unwrapped.text;
    return null;
  };

  const resolvePhosphorTarget = (expr: ts.Expression): { canonical: string | null; isKnownPhosphor: boolean } => {
    const unwrapped = unwrapExpression(expr);
    if (ts.isIdentifier(unwrapped) && phosphorIcons.has(unwrapped.text)) {
      return { canonical: phosphorIcons.get(unwrapped.text)!, isKnownPhosphor: true };
    }
    if (
      ts.isPropertyAccessExpression(unwrapped) &&
      ts.isIdentifier(unwrapped.expression) &&
      phosphorNamespaces.has(unwrapped.expression.text)
    ) {
      return { canonical: canonicalIconName(unwrapped.name.text), isKnownPhosphor: true };
    }
    return { canonical: null, isKnownPhosphor: false };
  };

  const isIconContextProvider = (expr: ts.Expression): boolean => {
    const unwrapped = unwrapExpression(expr);
    // React 19 `<IconContext value={...}>`
    if (ts.isIdentifier(unwrapped) && iconContextNames.has(unwrapped.text)) return true;
    // Classic `<IconContext.Provider value={...}>`
    if (
      ts.isPropertyAccessExpression(unwrapped) &&
      ts.isIdentifier(unwrapped.expression) &&
      iconContextNames.has(unwrapped.expression.text) &&
      unwrapped.name.text === "Provider"
    ) {
      return true;
    }
    return false;
  };

  const checkContextValueExpr = (valExpr: ts.Expression, ownerNode: ts.Node, label: string) => {
    const val = unwrapExpression(valExpr);
    // `ICON_CONTEXT` is validated in `lib/icon.ts`; inline objects must only use DEFAULT_PHOSPHOR_WEIGHTS.
    if (ts.isIdentifier(val) && val.text === "ICON_CONTEXT") return;
    if (ts.isObjectLiteralExpression(val)) {
      for (const p of val.properties) {
        if (ts.isSpreadAssignment(p)) {
          violations.push(`${loc(p)}: ${label} spreads dynamic properties into context value that cannot be checked against trimmed Phosphor weights`);
          continue;
        }
        if (
          ts.isPropertyAssignment(p) &&
          ((ts.isIdentifier(p.name) && p.name.text === "weight") || (ts.isStringLiteral(p.name) && p.name.text === "weight"))
        ) {
          const text = staticStringValue(p.initializer);
          if (text !== null && defaultAllowed.has(text)) continue;
          violations.push(`${loc(p)}: ${label} sets a non-default Phosphor weight (allowed globally: ${DEFAULT_PHOSPHOR_WEIGHTS.join(", ")})`);
        } else if (ts.isShorthandPropertyAssignment(p) && p.name.text === "weight") {
          violations.push(`${loc(p)}: ${label} sets a dynamic Phosphor weight (allowed globally: ${DEFAULT_PHOSPHOR_WEIGHTS.join(", ")})`);
        }
      }
      return;
    }
    violations.push(`${loc(ownerNode)}: ${label} uses a dynamic value that cannot be checked against trimmed Phosphor weights`);
  };

  const isIconLikeTag = (expr: ts.Expression): boolean => {
    const unwrapped = unwrapExpression(expr);
    if (ts.isIdentifier(unwrapped)) return ICON_LIKE_NAME.test(unwrapped.text);
    if (ts.isPropertyAccessExpression(unwrapped)) return ICON_LIKE_NAME.test(unwrapped.name.text);
    return false;
  };

  const checkWeightValue = (
    value: string | null,
    canonical: string | null,
    isKnownPhosphor: boolean,
    tagLabel: string,
    propNode: ts.Node,
  ) => {
    if (value === null) {
      // Dynamic `weight={expr}` is strictly rejected on known Phosphor icons;
      // unknown non-Phosphor components may accept arbitrary domain `weight`
      // values, and any unforeseen icon wrapper degrades via the runtime fallback.
      if (!isKnownPhosphor) return;
      violations.push(
        `${loc(propNode)}: <${tagLabel} weight={...}> uses a dynamic Phosphor weight; use a static allowlisted weight or add it to EXTRA_PHOSPHOR_WEIGHTS in build/phosphor-trim.ts`,
      );
      return;
    }
    if (!isKnownPhosphor && !ALL_PHOSPHOR_WEIGHTS.has(value)) return;
    const allowed = canonical ? allowedWeightsFor(canonical) : defaultAllowed;
    if (!allowed.has(value as PhosphorWeight)) {
      violations.push(
        `${loc(propNode)}: <${tagLabel} weight="${value}"> is stripped at build time (allowed: ${[...allowed].join(", ")}); add it to EXTRA_PHOSPHOR_WEIGHTS in build/phosphor-trim.ts`,
      );
    }
  };

  const checkPropsObject = (
    propsExpr: ts.Expression,
    canonical: string | null,
    isKnownPhosphor: boolean,
    tagLabel: string,
  ) => {
    const props = unwrapExpression(propsExpr);
    if (props.kind === ts.SyntaxKind.NullKeyword || (ts.isIdentifier(props) && props.text === "undefined")) return;
    if (!ts.isObjectLiteralExpression(props)) {
      if (isKnownPhosphor) {
        violations.push(
          `${loc(props)}: ${tagLabel} receives a dynamic props object that may override weight; pass explicit props or a trailing allowlisted weight`,
        );
      }
      return;
    }
    // Track whether a spread is safely overridden by a later explicit `weight` property.
    let spreadAfterExplicit: ts.Node | null = null;
    for (const p of props.properties) {
      if (ts.isSpreadAssignment(p)) {
        if (isKnownPhosphor) spreadAfterExplicit = p;
        continue;
      }
      if (
        ts.isPropertyAssignment(p) &&
        ((ts.isIdentifier(p.name) && p.name.text === "weight") || (ts.isStringLiteral(p.name) && p.name.text === "weight"))
      ) {
        spreadAfterExplicit = null;
        checkWeightValue(staticStringValue(p.initializer), canonical, isKnownPhosphor, tagLabel, p);
      } else if (ts.isShorthandPropertyAssignment(p) && p.name.text === "weight") {
        spreadAfterExplicit = null;
        checkWeightValue(null, canonical, isKnownPhosphor, tagLabel, p);
      }
    }
    if (spreadAfterExplicit) {
      violations.push(
        `${loc(spreadAfterExplicit)}: ${tagLabel} spreads props that could override weight; place an explicit allowlisted weight after the spread`,
      );
    }
  };

  const checkElement = (tagName: ts.JsxTagNameExpression, attributes: ts.JsxAttributes, node: ts.Node) => {
    if (ts.isJsxNamespacedName(tagName)) return;
    const tagText = tagName.getText(sf);
    // Check `<IconContext.Provider value={...}>` and React 19 `<IconContext value={...}>`
    if (isIconContextProvider(tagName)) {
      for (const prop of attributes.properties) {
        if (ts.isJsxSpreadAttribute(prop)) {
          violations.push(`${loc(prop)}: ${tagText} spreads dynamic attributes that cannot be checked against trimmed Phosphor weights`);
          continue;
        }
        if (prop.name.getText(sf) !== "value") continue;
        if (!prop.initializer || !ts.isJsxExpression(prop.initializer) || !prop.initializer.expression) continue;
        checkContextValueExpr(prop.initializer.expression, prop, tagText);
      }
      return;
    }

    const { canonical, isKnownPhosphor } = resolvePhosphorTarget(tagName);
    // Audit known Phosphor icon imports strictly, plus icon-named wrapper/member
    // tags (`<Icon>`, `<item.Icon>`) for stripped Phosphor weight literals, without
    // false-positiving on unrelated UI components like `<Text weight="semibold">`
    // or `<Bar weight={w}>`.
    if (!isKnownPhosphor && !isIconLikeTag(tagName)) return;

    // Track whether a spread on a known Phosphor icon is followed by an explicit weight override.
    let unguardedSpread: ts.JsxSpreadAttribute | null = null;
    for (const prop of attributes.properties) {
      if (ts.isJsxSpreadAttribute(prop)) {
        if (isKnownPhosphor) {
          const spreadExpr = unwrapExpression(prop.expression);
          if (ts.isObjectLiteralExpression(spreadExpr)) {
            checkPropsObject(spreadExpr, canonical, true, tagText);
          } else {
            unguardedSpread = prop;
          }
        }
        continue;
      }
      if (prop.name.getText(sf) !== "weight") continue;
      unguardedSpread = null;
      checkWeightValue(staticJsxString(prop.initializer), canonical, isKnownPhosphor, tagText, prop);
    }
    if (unguardedSpread) {
      violations.push(
        `${loc(unguardedSpread)}: <${tagText} {...}> spreads props onto a Phosphor icon without a trailing allowlisted weight`,
      );
    }
    void node;
  };

  const checkCreateElementCall = (call: ts.CallExpression) => {
    const callee = unwrapExpression(call.expression);
    const isFactory =
      (ts.isIdentifier(callee) && (callee.text === "createElement" || callee.text === "jsx" || callee.text === "jsxs" || callee.text === "jsxDEV")) ||
      (ts.isPropertyAccessExpression(callee) && callee.name.text === "createElement");
    if (!isFactory || call.arguments.length < 2) return;
    const target = call.arguments[0]!;
    const propsArg = call.arguments[1]!;
    if (ts.isSpreadElement(target) || ts.isSpreadElement(propsArg)) return;
    const tagText = target.getText(sf);

    if (isIconContextProvider(target)) {
      const props = unwrapExpression(propsArg);
      if (ts.isObjectLiteralExpression(props)) {
        for (const p of props.properties) {
          if (ts.isPropertyAssignment(p) && ((ts.isIdentifier(p.name) && p.name.text === "value") || (ts.isStringLiteral(p.name) && p.name.text === "value"))) {
            checkContextValueExpr(p.initializer, p, tagText);
          }
        }
      } else {
        violations.push(`${loc(propsArg)}: ${tagText} uses dynamic props in createElement`);
      }
      return;
    }

    const { canonical, isKnownPhosphor } = resolvePhosphorTarget(target);
    if (!isKnownPhosphor && !isIconLikeTag(target)) return;
    checkPropsObject(propsArg, canonical, isKnownPhosphor, tagText);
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
    } else if (ts.isCallExpression(node)) {
      checkCreateElementCall(node);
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
