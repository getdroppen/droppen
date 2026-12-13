import { createRoot } from "react-dom/client";
import { ListShowcase } from "../preview/list-showcase";
import "../preview/preview.css";

export function mountList() {
  createRoot(document.getElementById("root")!).render(
    <div data-fixture-root="" className="h-full min-w-0">
      <ListShowcase lang="en" />
    </div>,
  );
}
