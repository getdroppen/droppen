import type { Plugin } from "vite";

/**
 * KaTeX's stylesheet offers each of its twenty fonts as woff2, woff and ttf.
 * Every browser the app runs in takes woff2, so the other forty would be
 * files the build emits, the server embeds and the worker hashes, and no page
 * ever fetches. Before `vite:css`, so the fonts it no longer names are never
 * emitted.
 */
export function katexWoff2Only(): Plugin {
  return {
    name: "rh-katex-woff2-only",
    apply: "build",
    enforce: "pre",
    transform(code, id) {
      if (!/\/katex\/dist\/katex(?:\.min)?\.css(?:\?|$)/.test(id)) return null;
      return code.replace(/,\s*url\([^)]*\.(?:woff|ttf)\)\s*format\("(?:woff|truetype)"\)/g, "");
    },
  };
}
