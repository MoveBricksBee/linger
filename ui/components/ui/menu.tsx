import * as React from 'react';
import { motion, useReducedMotion, type Variants } from 'motion/react';
import { ChevronRight, Check, X } from 'lucide-react';
import { cn } from '@/lib/utils';

export interface NavItem {
  id?: string;
  icon: React.ReactNode;
  label: string;
  href?: string;
  isSeparator?: boolean;
  description?: string;
  current?: boolean;
  unreadCount?: number | null;
  unreadStale?: boolean;
  disabled?: boolean;
  className?: string;
  children?: NavItem[];
  onClick?: (button: HTMLButtonElement) => void;
  actions?: { label: string; description?: string; onClick: (button: HTMLButtonElement) => void }[];
}
export interface UserProfile { name: string; email: string; avatarUrl: string }
export interface UserProfileSidebarProps {
  user: UserProfile;
  navItems: NavItem[];
  logoutItem: { icon: React.ReactNode; label: string; onClick: () => void; disabled?: boolean };
  className?: string;
  onClose?: () => void;
  busy?: boolean;
}
const sidebarVariants: Variants = {
  hidden: { opacity: 0 },
  visible: { opacity: 1, transition: { staggerChildren: 0.045 } }
};
const itemVariants: Variants = {
  hidden: { opacity: 0, x: -10 },
  visible: { opacity: 1, x: 0, transition: { type: 'spring', stiffness: 240, damping: 25 } }
};
function ProfileMenuItem({ item, busy }: { item: NavItem; busy?: boolean }) {
  const [open, setOpen] = React.useState(false);
  const branch = React.useRef<HTMLDivElement>(null);
  const panel = React.useRef<HTMLDivElement>(null);
  const trigger = React.useRef<HTMLButtonElement>(null);
  const timer = React.useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const id = React.useId();
  const [placement, setPlacement] = React.useState<React.CSSProperties>({});
  const cancelClose = () => { clearTimeout(timer.current); };
  React.useEffect(() => () => clearTimeout(timer.current), []);
  React.useLayoutEffect(() => {
    if (!open || !branch.current || !panel.current) return;
    const place = () => {
      if (!branch.current || !panel.current) return;
      const r = branch.current.getBoundingClientRect();
      const width = Math.min(240, innerWidth - 24), height = panel.current.offsetHeight;
      const edge = branch.current.closest('.account-profile')?.getBoundingClientRect().right || r.right;
      const left = edge + width + 8 <= innerWidth - 12 ? edge + 8 - r.left : Math.max(12, innerWidth - width - 12) - r.left;
      const top = Math.max(12, Math.min(r.bottom - height, innerHeight - height - 12)) - r.top;
      setPlacement({ left, top, width });
    };
    place(); window.addEventListener('resize', place);
    const observer = new ResizeObserver(place); observer.observe(panel.current);
    return () => { window.removeEventListener('resize', place); observer.disconnect(); };
  }, [open]);
  const classes = 'account-menu-link group flex w-full items-center gap-3 rounded-lg px-2 py-2 text-left text-sm text-muted-foreground hover:bg-accent hover:text-accent-foreground';
  return <div ref={branch} className={cn('account-menu-branch', item.isSeparator && 'account-group-start', item.className)}
    onMouseEnter={() => { cancelClose(); if (item.children) setOpen(true); }}
    onMouseLeave={() => { cancelClose(); timer.current = setTimeout(() => { if (!branch.current?.contains(document.activeElement)) setOpen(false); }, 180); }}
    onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setOpen(false); }}
    onKeyDown={e => {
      if (!item.children) return;
      if (e.key === 'ArrowRight') {
        e.preventDefault(); e.stopPropagation(); setOpen(true);
        requestAnimationFrame(() => panel.current?.querySelector<HTMLButtonElement>('button:not([disabled])')?.focus());
      } else if (open && (e.key === 'ArrowLeft' || e.key === 'Escape')) {
        e.preventDefault(); e.stopPropagation(); setOpen(false); trigger.current?.focus();
      }
    }}>
    {item.href ? <a href={item.href} className={classes}>{item.icon}<span>{item.label}</span><ChevronRight className="ml-auto h-4 w-4" /></a>
      : <button type="button" ref={trigger} data-account-select={item.id} data-account-submenu-trigger={item.children ? '' : undefined}
        aria-current={item.current ? 'true' : undefined} aria-expanded={item.children ? open : undefined} aria-controls={item.children ? id : undefined}
        disabled={item.disabled || busy} onClick={e => item.children ? setOpen(true) : item.onClick?.(e.currentTarget)} className={classes}>
        <span className="flex h-5 w-5 shrink-0 items-center">{item.icon}</span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5"><span className="truncate font-medium" title={item.label}>{item.label}</span>
          {item.description && <small className="truncate text-xs text-muted-foreground">{item.description}</small>}</span>
        {item.unreadCount !== undefined && <span data-account-unread={item.id}
          className={cn('account-unread', !!item.unreadCount && 'has-unread')}
          aria-live={item.current && !item.unreadStale ? 'polite' : undefined}
          title={item.unreadCount === null ? '未读数量尚未同步' : `${item.unreadStale ? '上次同步' : '当前'}有 ${item.unreadCount} 个未读会话`}>
          {item.unreadCount === null ? '未同步' : `${item.unreadStale ? '上次 ' : ''}${item.unreadCount > 99 ? '99+' : item.unreadCount} 未读`}
        </span>}
        {item.current ? <Check className="account-current h-4 w-4 shrink-0" /> : <ChevronRight className="h-4 w-4 shrink-0 opacity-50" />}
      </button>}
    {!!item.actions?.length && <div className="account-row-actions">
      {item.actions.map(action => <button type="button" key={action.label} disabled={busy || item.disabled}
        aria-description={action.description} title={action.description}
        onClick={e => action.onClick(e.currentTarget)}>{action.label}</button>)}
    </div>}
    {open && item.children && <div ref={panel} id={id} data-account-submenu className="account-submenu" style={placement} aria-label="账号列表">
      <p className="px-3 pb-2 pt-1 text-xs text-muted-foreground">已保存账号</p>
      {item.children.map((child, index) => <ProfileMenuItem key={child.id || index} item={child} busy={busy} />)}
    </div>}
  </div>;
}
export const UserProfileSidebar = React.forwardRef<HTMLElement, UserProfileSidebarProps>(
  ({ user, navItems, logoutItem, className, onClose, busy }, ref) => {
    const reduced = useReducedMotion();
    return (
      <motion.aside ref={ref}
        className={cn('account-profile flex w-full flex-col rounded-xl border bg-card p-2 text-card-foreground', className)}
        initial={reduced ? false : 'hidden'} animate="visible" variants={sidebarVariants}
        aria-label="账号菜单" aria-busy={busy}>
        <motion.div variants={reduced ? undefined : itemVariants} className="relative flex items-center gap-2 p-2 pr-7">
          <img src={user.avatarUrl} alt="" className="h-8 w-8 shrink-0 rounded-full object-cover"
            onError={e => { if (e.currentTarget.getAttribute('src') !== '/avatars/linger-01.svg') e.currentTarget.src = '/avatars/linger-01.svg'; }} />
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="truncate text-sm font-semibold">{user.name}</span>
            <span className="truncate text-[11px] text-muted-foreground" title={user.email} role="status">{busy ? '正在处理账号操作…' : user.email}</span>
          </div>
          {onClose && <button type="button" data-close aria-label="关闭账号菜单" title="关闭"
            disabled={busy} onClick={onClose} className="account-icon-button absolute right-0 top-0 text-muted-foreground"><X size={16} /></button>}
        </motion.div>
        <motion.div variants={reduced ? undefined : itemVariants} className="my-2 border-t border-border" />
        <nav className="account-profile-nav space-y-1" aria-label="个人菜单">
          {navItems.map((item, index) => (
            <motion.div key={item.id || index} variants={reduced ? undefined : itemVariants}
              className="account-profile-item">
              <ProfileMenuItem item={item} busy={busy} />
            </motion.div>
          ))}
        </nav>
        <motion.div variants={reduced ? undefined : itemVariants} className="mt-2 border-t border-border pt-2">
          <button type="button" data-profile-logout onClick={logoutItem.onClick} disabled={logoutItem.disabled || busy}
            className="account-menu-link flex w-full items-center gap-3 rounded-lg px-2 py-2 text-left text-sm font-medium text-destructive hover:bg-accent">
            <span className="flex h-5 w-5 shrink-0 items-center">{logoutItem.icon}</span><span>{logoutItem.label}</span>
          </button>
        </motion.div>
      </motion.aside>
    );
  }
);
UserProfileSidebar.displayName = 'UserProfileSidebar';
