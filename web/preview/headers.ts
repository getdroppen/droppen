/**
 * Static-host security headers and crawler rules for the standalone frontend
 * preview bundle (`web/dist-preview`).
 *
 * The preview runs strictly against in-memory mock data: `connect-src 'self'`
 * blocks every cross-origin request (including any real hub or relay),
 * `script-src 'self'` allows no inline scripts or eval, and both
 * `X-Robots-Tag` and `robots.txt` keep search engines out.
 */

export const PREVIEW_CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self'",
  "worker-src 'self' blob:",
  "manifest-src 'none'",
  "frame-src 'none'",
  "frame-ancestors 'none'",
  "base-uri 'self'",
  "form-action 'self'",
  "object-src 'none'",
].join("; ");

export const PREVIEW_HEADERS_FILE = [
  "/*",
  `  Content-Security-Policy: ${PREVIEW_CSP}`,
  "  X-Robots-Tag: noindex, nofollow",
  "  Permissions-Policy: publickey-credentials-get=(), publickey-credentials-create=()",
  "  Referrer-Policy: no-referrer",
  "  Strict-Transport-Security: max-age=31536000; includeSubDomains",
  "  X-Content-Type-Options: nosniff",
  "",
].join("\n");

export const PREVIEW_ROBOTS_TXT = ["User-agent: *", "Disallow: /", ""].join("\n");
