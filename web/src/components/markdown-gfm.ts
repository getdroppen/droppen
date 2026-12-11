import type { Options } from "react-markdown";
import remarkGfm from "remark-gfm";

/**
 * GitHub-flavoured Markdown as every Markdown view in the app reads it:
 * tables, task lists, autolinks, footnotes and `~~struck~~` text, but not a
 * single tilde. remark-gfm strikes `~text~` by default, so a sentence with
 * two ranges in it (`20 hours~7 days … 12~15 days`) drew everything between
 * the two tildes struck through. A lone `~` is "about" or "to" far more often
 * than it is a strikethrough.
 */
export const gfm: NonNullable<Options["remarkPlugins"]>[number] = [remarkGfm, { singleTilde: false }];
