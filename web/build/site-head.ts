/** A page's own `<head>`, out of the shell's (`index.html`). */

export function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

/** `html` with the one match of `pattern` replaced; anything but one fails the build. */
export function replaceOne(html: string, pattern: RegExp, replacement: string): string {
  const matches = html.match(new RegExp(pattern.source, `${pattern.flags.replace("g", "")}g`))?.length ?? 0;
  if (matches !== 1) throw new Error(`the shell has ${matches} matches for ${pattern}, not one`);
  return html.replace(pattern, () => replacement);
}

/** The `<meta>` whose `key` (`name="…"`, `property="…"`) this is. */
function metaTag(key: string): RegExp {
  return new RegExp(`<meta\\s+${key}\\s+content="[^"]*"\\s*/?>`);
}

function setMeta(html: string, key: string, content: string): string {
  return replaceOne(html, metaTag(key), `<meta ${key} content="${escapeHtml(content)}" />`);
}

export interface PageHead {
  /** The page's address, or `null` for the page of an address that is none. */
  url: string | null;
  title: string;
  description: string;
  /** The page is the site's front: the share card's words stay the shell's own. */
  front: boolean;
}

export function pageHead(shell: string, { url, title, description, front }: PageHead): string {
  let html = replaceOne(shell, /<title>[^<]*<\/title>/, `<title>${escapeHtml(title)}</title>`);
  const own = url !== null ? `<link rel="canonical" href="${escapeHtml(url)}" />` : '<meta name="robots" content="noindex" />';
  html = replaceOne(html, metaTag('name="description"'), `<meta name="description" content="${escapeHtml(description)}" />\n    ${own}`);
  // Nothing to share: with the shell's `og:url`, a card made of this page would stand for the front page.
  if (url === null) return html.replace(/\s*<meta\s+(?:property="og:|name="twitter:)[^>]*>/g, "");
  html = setMeta(html, 'property="og:url"', url);
  if (front) return html;
  html = setMeta(html, 'property="og:title"', title);
  html = setMeta(html, 'property="og:description"', description);
  // Where the shell says these for one more reader of the card, the page's own go there too.
  for (const [key, content] of [['name="twitter:title"', title], ['name="twitter:description"', description]] as const) {
    if (metaTag(key).test(html)) html = setMeta(html, key, content);
  }
  return html;
}
