import { useMachineNavigate } from "@/app/machine-route";
import { editorSearch, type EditorTarget } from "./schedule-address";

/** Go to the form, on a new task or on one there is; back comes back here. */
export function useOpenEditor(): (target: EditorTarget) => void {
  const navigate = useMachineNavigate();
  return (target) => void navigate({ to: "/settings", search: editorSearch(target) });
}
