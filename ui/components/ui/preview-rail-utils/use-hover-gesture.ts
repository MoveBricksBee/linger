import { type PointerEvent } from "react";

const isHover = (event: PointerEvent<HTMLElement>) =>
  event.pointerType === "mouse" || (event.pointerType === "pen" && event.buttons === 0);

export function useHoverGesture() {
  return { enter: isHover, leave: (event: PointerEvent<HTMLElement>) => event.pointerType !== "touch" };
}
