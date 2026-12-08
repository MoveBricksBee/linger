import { UserRound, UserPlus, Settings, LogOut } from 'lucide-react';
import { UserProfileSidebar } from '@/components/ui/menu';

// Visual fixture only. Production actions are connected in account-menu.tsx.
export function UserProfileSidebarDemo() {
  return <div className="linger-account-menu-root" style={{ width: 344 }}>
    <UserProfileSidebar user={{ name: 'Linger 账号', email: 'alex@example.com', avatarUrl: '/avatars/linger-01.svg' }}
      navItems={[
        { id: 'accounts', label: '账号', icon: <UserRound size={18} />, children: [
        { id: 'alex', label: 'alex@example.com', description: '当前使用', current: true, icon: <UserRound size={18} /> },
        { id: 'work', label: '工作账号', description: 'work@example.com · 已保存登录态', icon: <UserRound size={18} /> },
        { label: '增加账号', icon: <UserPlus size={18} />, isSeparator: true }] },
        { label: '设置', icon: <Settings size={18} /> }
      ]}
      logoutItem={{ label: '退出当前账号', icon: <LogOut size={18} />, onClick: () => {} }} />
  </div>;
}
