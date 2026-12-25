import type { ComponentProps } from "react";
import { Collapse as SharedCollapse } from "mirafuwa-ui";
export { LeavingContext, useLeaving, Leave } from "mirafuwa-ui";

export function Collapse(props: ComponentProps<typeof SharedCollapse>) {
  return <SharedCollapse ms={280} {...props} />;
}
