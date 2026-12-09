import { useTranslation } from "react-i18next";
import { LazyChunk } from "@/components/lazy-boundary";

/**
 * The terminal, loaded when one is first shown rather than with the app.
 *
 * xterm is ~450 kB of script — on a weak link a second or more of the cold
 * start — and most visits never open a terminal. The pane's own chunk is
 * fetched the first time one mounts, and the browser keeps it from then on.
 */
const load = () => import("./xterm-pane").then((m) => ({ default: m.XtermPane }));

export function XtermPane(props: { id: string; visible: boolean }) {
  const { t } = useTranslation();
  return <LazyChunk load={load} errorLabel={t("the terminal could not be loaded")} props={props} />;
}
