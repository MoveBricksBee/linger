import { motion, useReducedMotion } from "motion/react";
import { createPortal } from "react-dom";
import {
  type MouseEvent,
  type PointerEvent,
  type ReactNode,
  useCallback,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { EASE_OUT, SPRING_LAYOUT } from "@/components/ui/preview-rail-utils/ease";
import { useDismiss } from "@/components/ui/preview-rail-utils/use-dismiss";
import { useHoverGesture } from "@/components/ui/preview-rail-utils/use-hover-gesture";
import { useTapGesture } from "@/components/ui/preview-rail-utils/use-tap-gesture";
import { cn } from "@/lib/utils";

export interface PreviewRailItem {
  id: string;
  label: string;
  ariaLabel?: string;
  description?: ReactNode;
  href?: string;
  target?: "_blank" | "_self" | "_parent" | "_top";
  rel?: string;
}

export interface PreviewRailProps {
  items: PreviewRailItem[];
  label?: string;
  orientation?: "vertical" | "horizontal";
  activeId?: string;
  defaultActiveId?: string;
  onActiveChange?: (id: string) => void;
  onItemSelect?: (item: PreviewRailItem) => void;
  renderPreview?: (item: PreviewRailItem) => ReactNode;
  renderIndicator?: (item: PreviewRailItem) => ReactNode;
  itemAttributes?: (item: PreviewRailItem) => { className?: string; [name: `data-${string}`]: string | undefined };
  showPreview?: boolean;
  previewSide?: "before" | "after";
  highlightActive?: boolean;
  keepActiveTickSize?: boolean;
  idleTickScale?: number;
  itemSize?: number;
  children?: ReactNode;
  className?: string;
  railClassName?: string;
  previewContainerClassName?: string;
  previewClassName?: string;
  /** Render the preview outside a clipped or scrollable rail. */
  previewPortal?: HTMLElement;
  disableMotion?: boolean;
}

function DefaultPreview({ item }: { item: PreviewRailItem }) {
  return (
    <div data-slot="preview-rail-card" className="rounded-2xl border border-solid border-border bg-card p-4 shadow-sm">
      <p data-slot="preview-rail-title" className="font-medium text-card-foreground">
        {item.label}
      </p>
      {item.description ? (
        <div data-slot="preview-rail-description" className="mt-1 text-sm leading-6 text-muted-foreground">
          {item.description}
        </div>
      ) : null}
    </div>
  );
}

export function PreviewRail({
  items,
  label = "Section navigation",
  orientation = "vertical",
  activeId,
  defaultActiveId,
  onActiveChange,
  onItemSelect,
  renderPreview,
  renderIndicator,
  itemAttributes,
  showPreview = true,
  previewSide = "after",
  highlightActive = false,
  keepActiveTickSize = false,
  idleTickScale = 0.25,
  itemSize = 24,
  children,
  className,
  railClassName,
  previewContainerClassName,
  previewClassName,
  previewPortal,
  disableMotion,
}: PreviewRailProps) {
  const uid = useId();
  const prefersReducedMotion = useReducedMotion();
  const reduce = prefersReducedMotion || disableMotion;
  const rootRef = useRef<HTMLDivElement>(null);
  const railRef = useRef<HTMLElement>(null);
  const floatingRef = useRef<HTMLDivElement>(null);
  const [internalActiveId, setInternalActiveId] = useState(defaultActiveId ?? items[0]?.id ?? "");
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  // Touch and keyboard previews have separate lifetimes from hover.
  const [pinnedId, setPinnedId] = useState<string | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const tap = useTapGesture<boolean>();
  const hover = useHoverGesture();

  const clearPinned = useCallback(() => setPinnedId(null), []);
  useDismiss(pinnedId !== null, clearPinned, rootRef);

  const selectedId = activeId ?? (
    items.some((item) => item.id === internalActiveId) ? internalActiveId : items[0]?.id
  );
  const previewIndex = items.findIndex((item) => item.id === (hoveredId ?? pinnedId ?? focusedId));
  const previewItem = items[previewIndex];
  const highlightedId = previewItem?.id ?? (highlightActive ? selectedId : undefined);
  const highlightedIndex = items.findIndex((item) => item.id === highlightedId);
  const rowTemplate = items.length ? `repeat(${items.length}, ${itemSize}px)` : undefined;
  const isHorizontal = orientation === "horizontal";

  useLayoutEffect(() => {
    if (!previewPortal || !showPreview || previewIndex < 0) return;
    const floating = floatingRef.current;
    const anchor = railRef.current?.children[previewIndex];
    const root = rootRef.current;
    if (!floating || !anchor || !root) return;

    // Position in viewport coordinates so the preview can clear both sidebar
    // overflow and the list's scroll clipping.
    const viewport = root.parentElement ?? root;
    const placePreview = () => {
      const bounds = anchor.getBoundingClientRect();
      const clip = viewport.getBoundingClientRect();
      const { offsetWidth: width, offsetHeight: height } = floating;
      const gap = 8;
      const x = isHorizontal
        ? bounds.left + (bounds.width - width) / 2
        : previewSide === "before" ? bounds.left - width - gap : bounds.right + gap;
      const y = isHorizontal
        ? bounds.top - height - gap
        : bounds.top + (bounds.height - height) / 2;
      floating.style.left = `${Math.max(gap, Math.min(x, innerWidth - width - gap))}px`;
      floating.style.top = `${Math.max(gap, Math.min(y, innerHeight - height - gap))}px`;
      floating.style.visibility = bounds.bottom <= Math.max(0, clip.top) ||
        bounds.top >= Math.min(innerHeight, clip.bottom) ? "hidden" : "visible";
    };
    placePreview();
    const observer = new ResizeObserver(placePreview);
    observer.observe(floating);
    observer.observe(viewport);
    window.addEventListener("scroll", placePreview, true);
    window.addEventListener("resize", placePreview);
    return () => {
      observer.disconnect();
      window.removeEventListener("scroll", placePreview, true);
      window.removeEventListener("resize", placePreview);
    };
  }, [previewPortal, showPreview, previewIndex, isHorizontal, previewSide]);

  const card = previewItem && (
    <motion.div layoutId={reduce || previewPortal ? undefined : `preview-rail-card-${uid}`}
      transition={SPRING_LAYOUT}
    >
      <motion.div
        key={previewItem.id}
        initial={reduce ? false : { opacity: 0, y: 4, filter: "blur(6px)" }}
        animate={{ opacity: 1, y: 0, filter: "blur(0px)" }}
        transition={{ duration: reduce ? 0 : 0.18, ease: EASE_OUT }}
      >
        {renderPreview ? renderPreview(previewItem) : <DefaultPreview item={previewItem} />}
      </motion.div>
    </motion.div>
  );

  return (
    <motion.div
      layoutRoot
      ref={rootRef}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) {
          setFocusedId(null);
          setPinnedId(null);
        }
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          setHoveredId(null);
          setFocusedId(null);
          setPinnedId(null);
        }
      }}
      className={cn(
        "isolate relative flex w-full overflow-visible",
        isHorizontal ? "min-h-64 flex-col items-center justify-center" : "min-h-80",
        className,
      )}
    >
      <nav
        ref={railRef}
        aria-label={label}
        onPointerLeave={(event) => {
          if (hover.leave(event)) setHoveredId(null);
        }}
        style={isHorizontal ? { gridTemplateColumns: rowTemplate } : { gridTemplateRows: rowTemplate }}
        className={cn(
          "relative z-10 grid shrink-0",
          isHorizontal ? "h-12 w-fit max-w-full self-center justify-center" : "w-12 content-center",
          railClassName,
        )}
      >
        {items.map((item, index) => {
          const selected = item.id === selectedId;
          const highlighted = item.id === highlightedId;
          const distance = highlightedIndex < 0 ? Infinity : Math.abs(index - highlightedIndex);
          const scale = keepActiveTickSize && selected
            ? idleTickScale
            : Math.max(idleTickScale, [1, 0.68, 0.44][distance] ?? idleTickScale);
          const { className: itemClassName, ...attributes } = itemAttributes?.(item) ?? {};
          const shared = {
            ...attributes,
            "data-slot": "preview-rail-item",
            "aria-label": item.ariaLabel ?? item.label,
            onPointerEnter(event: PointerEvent<HTMLElement>) {
              if (hover.enter(event)) setHoveredId(item.id);
            },
            onPointerDown(event: PointerEvent<HTMLElement>) {
              tap.start(event, pinnedId === item.id);
              if (event.pointerType !== "mouse") setHoveredId(null);
              setFocusedId(null);
            },
            onPointerCancel: tap.drop,
            onKeyDown: tap.drop,
            onFocus(event: React.FocusEvent<HTMLElement>) {
              if (event.currentTarget.matches(":focus-visible")) {
                setHoveredId(null);
                setPinnedId(null);
                setFocusedId(item.id);
              } else {
                setFocusedId(null);
              }
            },
            onClick(event: MouseEvent<HTMLElement>) {
              const gesture = tap.take();
              if (event.detail !== 0 && gesture && gesture.pointerType !== "mouse") {
                setPinnedId(item.id);
                // Let a first tap preview a link before a second tap follows it.
                if (item.href && showPreview && !gesture.state) {
                  event.preventDefault();
                  return;
                }
              }
              if (activeId === undefined) setInternalActiveId(item.id);
              onActiveChange?.(item.id);
              onItemSelect?.(item);
            },
            style: isHorizontal ? { width: itemSize } : { height: itemSize },
            className: cn(
              "relative flex text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background",
              isHorizontal ? "h-12 w-6 items-end justify-center" : "h-6 w-12 items-center",
              highlighted && "text-foreground",
              itemClassName,
            ),
          };
          const content = (
            <>
              <motion.span
                data-slot="preview-rail-tick"
                aria-hidden="true"
                initial={false}
                animate={isHorizontal ? { scaleY: scale } : { scaleX: scale }}
                transition={reduce ? { duration: 0 } : SPRING_LAYOUT}
                className={cn("block bg-current", isHorizontal ? "h-12 w-0.5 origin-bottom" : "h-0.5 w-full origin-left")}
              />
              {renderIndicator?.(item)}
            </>
          );

          return item.href ? (
            <a key={item.id} {...shared} href={item.href} target={item.target}
              rel={item.rel ?? (item.target === "_blank" ? "noreferrer noopener" : undefined)}
              aria-current={selected ? "page" : undefined}
            >
              {content}
            </a>
          ) : (
            <button key={item.id} {...shared} type="button" aria-current={selected ? "location" : undefined}>
              {content}
            </button>
          );
        })}
      </nav>

      {showPreview && (previewPortal ? createPortal(
        card && (
          <div aria-hidden="true" className={previewContainerClassName}>
            <div ref={floatingRef} className={cn("pointer-events-none fixed z-50 w-72 max-w-[calc(100vw-16px)]", previewClassName)}>
              {card}
            </div>
          </div>
        ), previewPortal,
      ) : card && (
        <div
          aria-hidden="true"
          style={isHorizontal ? { gridTemplateColumns: rowTemplate } : { gridTemplateRows: rowTemplate }}
          className={cn(
            "pointer-events-none absolute z-50 grid",
            isHorizontal
              ? "top-1/2 left-1/2 h-5 w-fit max-w-full -translate-x-1/2 -translate-y-1/2 justify-center"
              : previewSide === "before"
                ? "inset-y-0 right-16 left-4 content-center"
                : "inset-y-0 right-4 left-16 content-center",
            previewContainerClassName,
          )}
        >
          <div
            style={isHorizontal ? { gridColumn: previewIndex + 1, width: itemSize } : { gridRow: previewIndex + 1, height: itemSize }}
            className={cn("relative flex items-center", isHorizontal && "justify-center")}
          >
            <div className={cn(
              isHorizontal ? "absolute bottom-12 left-1/2 w-72 -translate-x-1/2" : "w-full max-w-sm",
              !isHorizontal && previewSide === "before" && "ml-auto",
              previewClassName,
            )}>
              {card}
            </div>
          </div>
        </div>
      ))}

      {children ? <div className="min-h-0 min-w-0 flex-1">{children}</div> : null}
    </motion.div>
  );
}

export default PreviewRail;
