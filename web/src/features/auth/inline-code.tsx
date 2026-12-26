import type { ReactNode } from "react";

/**
 * Sentinel substituted for `{{command}}` during translation so splitting on
 * the translation's backticks never breaks if the command path itself contains
 * a backtick.
 */
export const INLINE_COMMAND_TOKEN = "\uE000";

const DEFAULT_CODE_CLASS =
  "rounded-xs bg-fg/10 px-1 py-px font-mono text-muted [box-decoration-break:slice] [overflow-wrap:anywhere]";

/**
 * Render a translated sentence whose inline CLI commands are wrapped in
 * backticks, styling each span as monospace `<code>` without raw backticks.
 */
export function renderInlineCommands(
  template: string,
  command?: string,
  codeClassName = DEFAULT_CODE_CLASS,
): ReactNode {
  const fill = (s: string) => (command === undefined ? s : s.replaceAll(INLINE_COMMAND_TOKEN, command));
  const parts = template.split(/`([^`]+)`/g);
  if (parts.length === 1) return fill(template);
  return parts.map((part, index) =>
    index % 2 === 1 ? (
      <code key={index} className={codeClassName}>
        {fill(part)}
      </code>
    ) : part ? (
      fill(part)
    ) : null,
  );
}
