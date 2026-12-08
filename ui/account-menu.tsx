import './session-rail';
import { createRoot, type Root } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { UserRound, UserPlus, LogOut, ShieldCheck, Settings } from 'lucide-react';
import { UserProfileSidebar, type UserProfileSidebarProps } from '@/components/ui/menu';

const roots = new WeakMap<HTMLElement, Root>();
type MenuInput = {
  user: UserProfileSidebarProps['user'];
  busy: boolean;
  rows: { id: string; email: string; label: string; description: string; active: boolean; disabled: boolean;
    unreadCount: number | null; unreadStale: boolean;
    markAllRead?: (button: HTMLButtonElement) => void;
    select: (button: HTMLButtonElement) => void;
  }[];
  recoveryRequired: boolean;
  onAdd: () => void; onRecover: () => void; onClose: () => void; onLogout: () => void; onSettings: () => void;
};
const bridge = {
  render(container: HTMLElement, props: MenuInput) {
    let root = roots.get(container);
    if (!root) { root = createRoot(container); roots.set(container, root); }
    flushSync(() => root!.render(<UserProfileSidebar user={props.user} busy={props.busy}
      onClose={props.onClose} navItems={[
        { id: 'accounts', label: '账号', icon: <UserRound size={18} />, children: [
        ...props.rows.map(row => ({ id: row.id, icon: <UserRound size={18} />, label: row.label || row.email,
          description: (row.label ? row.email + ' · ' : '') + row.description,
          unreadCount: row.unreadCount, unreadStale: row.unreadStale,
          actions: row.markAllRead ? [{ label: '全部标为已读', description: '将当前账号所有客户端的未读会话标为已读',
            onClick: row.markAllRead }] : undefined,
          current: row.active, disabled: row.disabled, className: 'linger-accounts__row', onClick: row.select })),
        { id: 'add', label: '增加账号', icon: <UserPlus size={18} />, isSeparator: true,
          disabled: props.recoveryRequired, onClick: props.onAdd },
        ...(props.recoveryRequired ? [{ id: 'recover', label: '恢复账号状态', icon: <ShieldCheck size={18} />,
          onClick: props.onRecover }] : [])
        ] },
        { id: 'settings', label: '设置', icon: <Settings size={18} />, onClick: props.onSettings }
      ]} logoutItem={{ label: '退出当前账号', icon: <LogOut size={18} />, onClick: props.onLogout,
        disabled: !props.rows.some(row => row.active) || props.recoveryRequired }} />));
  },
  close(container: HTMLElement) { const root = roots.get(container); if (root) flushSync(() => root.render(null)); }
};
(window as unknown as { LingerAccountMenu: typeof bridge }).LingerAccountMenu = bridge;
