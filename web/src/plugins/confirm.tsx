/**
 * `host.ui.confirm` — a yes/no question in the app's own dialog, as a promise.
 *
 * Plugins used to call `window.confirm`, which a desktop webview may not
 * implement and which looks like nothing else in the app. The dialog is the
 * app's own (`components/confirm-dialog.tsx`), which the app's own questions
 * use too; questions queue, a second one waiting for the first to be answered.
 */
export { ConfirmHost, requestConfirm, type ConfirmOptions } from "@/components/confirm-dialog";
