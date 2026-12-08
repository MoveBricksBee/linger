import { type RefObject, useEffect } from "react";

export function useDismiss(
  enabled: boolean,
  dismiss: () => void,
  root: RefObject<HTMLElement | null>,
) {
  useEffect(() => {
    if (!enabled) return;
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) dismiss();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, [enabled, dismiss, root]);
}
