/** A page's own `<head>`, out of the shell's (`index.html`). */

export function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function unescapeHtml(text: string): string {
  return text.replace(/&quot;/g, '"').replace(/&gt;/g, ">").replace(/&lt;/g, "<").replace(/&amp;/g, "&");
}

/** The one match of `pattern` in `html`; anything but one fails the build. */
function matchOne(html: string, pattern: RegExp): string {
  const matches = html.match(new RegExp(pattern.source, `${pattern.flags.replace("g", "")}g`)) ?? [];
  if (matches.length !== 1) throw new Error(`the shell has ${matches.length} matches for ${pattern}, not one`);
  return matches[0]!;
}

/** `html` with the one match of `pattern` replaced; anything but one fails the build. */
export function replaceOne(html: string, pattern: RegExp, replacement: string): string {
  matchOne(html, pattern);
  return html.replace(pattern, () => replacement);
}

/** The `<meta>` whose `key` (`name="…"`, `property="…"`) this is. */
function metaTag(key: string): RegExp {
  return new RegExp(`<meta\\s+${key}\\s+content="[^"]*"\\s*/?>`);
}

function setMeta(html: string, key: string, content: string): string {
  return replaceOne(html, metaTag(key), `<meta ${key} content="${escapeHtml(content)}" />`);
}

/** What the shell says for a link to the site, which is its front page's title and description too (`siteMeta` in `features/landing/site-hooks.ts`). */
export function shareCard(shell: string): { title: string; description: string } {
  const said = (key: string) => unescapeHtml(/content="([^"]*)"/.exec(matchOne(shell, metaTag(key)))![1]!);
  return { title: said('property="og:title"'), description: said('property="og:description"') };
}

export interface PageHead {
  /** The page's address, or `null` for the page of an address that is none. */
  url: string | null;
  title: string;
  description: string;
}

export function pageHead(shell: string, { url, title, description }: PageHead): string {
  let html = replaceOne(shell, /<title>[^<]*<\/title>/, `<title>${escapeHtml(title)}</title>`);
  const own = url !== null ? `<link rel="canonical" href="${escapeHtml(url)}" />` : '<meta name="robots" content="noindex" />';
  html = replaceOne(html, metaTag('name="description"'), `<meta name="description" content="${escapeHtml(description)}" />\n    ${own}`);
  // Nothing to share: with the shell's `og:url`, a card made of this page would stand for the front page.
  if (url === null) return html.replace(/\s*<meta\s+(?:property="og:|name="twitter:)[^>]*>/g, "");
  html = setMeta(html, 'property="og:url"', url);
  html = setMeta(html, 'property="og:title"', title);
  html = setMeta(html, 'property="og:description"', description);
  // Where the shell says these for one more reader of the card, the page's own go there too.
  for (const [key, content] of [['name="twitter:title"', title], ['name="twitter:description"', description]] as const) {
    if (metaTag(key).test(html)) html = setMeta(html, key, content);
  }
  return html;
}
