import { flushSync } from "react-dom";
import { createRoot, type Root } from "react-dom/client";
import { PreviewRail } from "@/components/ui/preview-rail";

type SessionRailItem = {
  id: string;
  label: string;
  status: string;
  indicator: "replying" | "unread" | "";
  unread: boolean;
};

const roots = new WeakMap<HTMLElement, Root>();
const bridge = {
  render(container: HTMLElement, items: SessionRailItem[], activeId: string, select: (id: string) => void) {
    let root = roots.get(container);
    if (!root) {
      root = createRoot(container);
      roots.set(container, root);
    }
    const byId = new Map(items.map((item) => [item.id, item]));
    // Commit before Vue's nextTick scroll-to-session can look for the row.
    flushSync(() => root.render(
      <PreviewRail
        items={items.map((item) => {
          const status = item.unread ? `${item.status} · 未读` : item.status;
          return { ...item, description: status, ariaLabel: `${item.label}，${status}` };
        })}
        label="收起的会话列表"
        activeId={activeId}
        onActiveChange={select}
        keepActiveTickSize
        idleTickScale={0.25}
        itemSize={14}
        disableMotion={document.documentElement.dataset.perf === "max"}
        className="my-auto min-h-0 flex-none"
        railClassName="w-full"
        itemAttributes={(item) => ({ "data-session-id": item.id, className: "linger-session-rail-item w-full" })}
        renderIndicator={(item) => {
          if (item.id === activeId) return null;
          const indicator = byId.get(item.id)?.indicator;
          return indicator && <span aria-hidden="true" className="linger-session-rail-dot" data-status={indicator} />;
        }}
        previewPortal={document.body}
        previewContainerClassName="linger-preview-rail-root"
        previewClassName="linger-session-rail-preview z-[55] w-64"
      />,
    ));
  },
  unmount(container: HTMLElement) {
    roots.get(container)?.unmount();
    roots.delete(container);
  },
};

(window as unknown as { LingerSessionRail: typeof bridge }).LingerSessionRail = bridge;
