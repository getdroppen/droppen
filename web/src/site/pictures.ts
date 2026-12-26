/**
 * On a picture the page fetches at once. The page is drawn for the light
 * theme's pictures, and which theme shows is only known in the browser: drawn
 * as they are, a dark page would fetch both. So each is drawn `lazy` — a
 * hidden one is then never fetched — and marked, and `main.tsx` puts it back
 * as React takes the page over.
 */
export const EAGER_ATTR = "data-eager";
