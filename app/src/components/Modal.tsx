import { type ComponentProps } from "react";
import { ModalLayer, usePageActive } from "mirafuwa-ui";

export function Modal(props: ComponentProps<typeof ModalLayer>) {
  const active = usePageActive();
  return active ? <ModalLayer {...props} /> : null;
}
