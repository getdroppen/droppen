import { ChatsCircleIcon, GearIcon } from "@phosphor-icons/react";
import { createRoot } from "react-dom/client";
import { NAV_ITEM_CLASS } from "@/app/rail-item";
import { RailHint } from "@/components/ui/rail-hint";

/** The rail's hover hints (`components/ui/rail-hint.tsx`) on two of its entries, as the desktop rail draws them. */
export function mountRailHint() {
  createRoot(document.getElementById("root")!).render(
    <nav data-fixture-root="" className="flex h-full shrink-0 flex-col items-center gap-1 border-r border-border bg-panel py-2 md:w-11">
      {[
        { label: "Sessions", Icon: ChatsCircleIcon },
        { label: "Settings", Icon: GearIcon },
      ].map(({ label, Icon }) => (
        <RailHint key={label} label={label} render={<button type="button" aria-label={label} className={NAV_ITEM_CLASS} />}>
          <Icon className="size-4" />
        </RailHint>
      ))}
    </nav>,
  );
}
