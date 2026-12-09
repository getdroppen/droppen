import { Tabs as BaseTabs } from "@base-ui/react/tabs";
import { cn } from "@/lib/cn";

export const Tabs = BaseTabs.Root;
export const TabsPanel = BaseTabs.Panel;

export function TabsList({ className, ...props }: React.ComponentProps<typeof BaseTabs.List>) {
  return (
    <BaseTabs.List
      className={cn("flex h-8 items-stretch border border-border-strong bg-bg", className)}
      {...props}
    />
  );
}

export function TabsTab({ className, ...props }: React.ComponentProps<typeof BaseTabs.Tab>) {
  return (
    <BaseTabs.Tab
      className={cn(
        "flex flex-1 items-center justify-center border-r border-border px-3 text-[13px] font-medium text-muted last:border-r-0",
        "select-none hover:text-fg",
        "data-[active]:border-fg data-[active]:bg-fg data-[active]:text-bg",
        className,
      )}
      {...props}
    />
  );
}
