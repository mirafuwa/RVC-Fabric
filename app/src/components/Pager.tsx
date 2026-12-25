import type { ComponentProps } from "react";
import { Pager as SharedPager } from "mirafuwa-ui";

export { pageList } from "mirafuwa-ui";

export function Pager({ className = "mt-6", ...props }: ComponentProps<typeof SharedPager>) {
  return <SharedPager className={className} {...props} />;
}
