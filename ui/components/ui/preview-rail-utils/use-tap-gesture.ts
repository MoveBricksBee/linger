import { type PointerEvent, useRef } from "react";

export function useTapGesture<T>() {
  const gesture = useRef<{ pointerType: string; state: T } | null>(null);
  return {
    start(event: PointerEvent<HTMLElement>, state: T) {
      gesture.current = event.isPrimary && event.button === 0 ? { pointerType: event.pointerType, state } : null;
    },
    drop() { gesture.current = null; },
    take() {
      const value = gesture.current;
      gesture.current = null;
      return value;
    },
  };
}
