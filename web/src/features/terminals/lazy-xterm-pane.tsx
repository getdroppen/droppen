/**
 * Re-export the terminal pane from its historical lazy-wrapper path.
 *
 * The dynamic `import()` boundary lives inside `xterm-pane.tsx` on
 * `./xterm-kit` (which bundles only `@xterm/*` into `vendor-xterm`), so the
 * chunk fetched on first terminal open keeps a stable hash across app
 * deployments instead of rehashing whenever the main bundle changes.
 */
export { XtermPane } from "./xterm-pane";
