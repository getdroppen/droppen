import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";

/*
 * Marks come from Lobe Icons (`@lobehub/icons-static-svg`, MIT, `icons.lobehub.com`)
 * and belong to their makers. `tone: "ink"` draws in the page's ink — dark on the
 * light sheet, light on the dark; `brand` keeps the colours of the library's
 * `-color.svg` file.
 */

type AgentIcon = {
  slug: string;
  tone: "ink" | "brand";
};

export type Agent = {
  name: string;
  icon: AgentIcon;
};

/**
 * The agents with direct provider or built-in ACP preset support in Droppen.
 * Ordered so the two agents the headline names come first.
 */
export const AGENTS: readonly Agent[] = [
  { name: "Claude Code", icon: { slug: "claudecode", tone: "brand" } },
  { name: "Codex", icon: { slug: "codex", tone: "ink" } },
  { name: "Antigravity", icon: { slug: "antigravity", tone: "brand" } },
  { name: "OpenCode", icon: { slug: "opencode", tone: "ink" } },
];

/**
 * The library files the hero draws, read at build time. The set is spelled out
 * rather than globbed: a glob over the package would pull all ~1000 marks into
 * the landing chunk. Each entry names one file of `@lobehub/icons-static-svg`
 * and imports it raw, so Vite bundles exactly these.
 *
 * Vite replaces the call at build time; outside Vite (the render tests run the
 * sources directly) there is no such function and the field is empty. The map's
 * key is the file name, which `markFiles` matches `<slug>.svg` against.
 */
function bundledMarks(): Record<string, string> {
  try {
    return import.meta.glob<string>(
      [
        "../../../node_modules/@lobehub/icons-static-svg/icons/claudecode-color.svg",
        "../../../node_modules/@lobehub/icons-static-svg/icons/codex.svg",
        "../../../node_modules/@lobehub/icons-static-svg/icons/antigravity-color.svg",
        "../../../node_modules/@lobehub/icons-static-svg/icons/opencode.svg",
      ],
      { query: "?raw", import: "default", eager: true },
    );
  } catch {
    return {};
  }
}

function markFiles(icons: readonly AgentIcon[], files: Record<string, string> = bundledMarks()): Map<string, string> {
  const byName = new Map(Object.entries(files).map(([path, svg]) => [path.slice(path.lastIndexOf("/") + 1), svg] as const));
  const marks = new Map<string, string>();
  for (const icon of icons) {
    for (const file of [`${icon.slug}-color.svg`, `${icon.slug}.svg`]) {
      const svg = byName.get(file);
      if (svg) {
        marks.set(`${icon.slug}:${icon.tone}`, svg);
        break;
      }
    }
  }
  return marks;
}

/** The `<svg>`'s own markup inside `svg`, with its `width`/`height` taken out so CSS sizes it. */
function innerMarkup(svg: string): { viewBox: string; body: string } {
  const open = /<svg\b([^>]*)>/.exec(svg);
  const viewBox = /viewBox="([^"]+)"/.exec(open?.[1] ?? "")?.[1] ?? "0 0 24 24";
  const body = svg
    .slice((open?.index ?? 0) + (open?.[0].length ?? 0))
    .replace(/<\/svg>\s*$/, "")
    // the file's own <title> is the tool's name, which the copy already says
    .replace(/<title\b[^>]*>[\s\S]*?<\/title>/g, "")
    .trim();
  return { viewBox, body };
}

/** One drawn agent: its mark alongside its name. */
export type AgentPiece = {
  name: string;
  icon: AgentIcon;
  index: number;
  mark: { viewBox: string; body: string };
};

/** Every agent whose mark is bundled, in display order. */
export function agentPieces(): AgentPiece[] {
  const files = markFiles(AGENTS.map((agent) => agent.icon));
  return AGENTS.map((agent, index) => {
    const svg = files.get(`${agent.icon.slug}:${agent.icon.tone}`);
    return svg ? { ...agent, index, mark: innerMarkup(svg) } : null;
  }).filter((piece) => piece !== null);
}

/** The piece's own SVG, sized by its parent (`size-*`). */
export function AgentGlyph({ piece, className }: { piece: AgentPiece; className?: string }) {
  return (
    <svg
      aria-hidden="true"
      focusable="false"
      viewBox={piece.mark.viewBox}
      // An ink mark takes the page's ink in both themes (`currentColor`). No filter: in the
      // dark theme the mark is already white, and inverting it would turn it black.
      className={cn("block size-full", piece.icon?.tone === "ink" && "[&_path]:fill-current", className)}
      // biome-ignore lint/security/noDangerouslySetInnerHtml: bundled static SVG mark
      dangerouslySetInnerHTML={{ __html: piece.mark.body }}
    />
  );
}

/** Inline strip naming the supported coding agents and their marks under the hero action. */
export function SupportedAgents() {
  const { t } = useTranslation();
  const byName = new Map(agentPieces().map((piece) => [piece.name, piece] as const));
  return (
    <p
      data-testid="hero-agents"
      className="mt-8 flex max-w-[38rem] flex-wrap items-center justify-center gap-x-4 gap-y-2 border-t border-border pt-5 text-xs leading-5 text-muted max-md:mt-7 max-md:pt-4"
    >
      {AGENTS.map((agent) => {
        const piece = byName.get(agent.name);
        return (
          <span key={agent.name} className="inline-flex items-center gap-1.5 whitespace-nowrap text-fg">
            {piece && (
              <span data-allow-color="" className="block size-3.5 shrink-0">
                <AgentGlyph piece={piece} />
              </span>
            )}
            <span>{agent.name}</span>
          </span>
        );
      })}
      <span className="whitespace-nowrap">{t("and other ACP agents")}</span>
    </p>
  );
}
