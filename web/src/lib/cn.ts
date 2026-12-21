import { createCn } from "cn/engine";
import tables from "./cn-tables";

/**
 * Class-name merger backed by precompiled tables (`pnpm --filter @droppen/web gen:cn`)
 * registering the custom font-size tokens (`text-ui`, `text-transcript`) from `cn.config.mjs`.
 */
export const cn = createCn(tables);
