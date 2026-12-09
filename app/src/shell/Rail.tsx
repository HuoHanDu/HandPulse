import type { ReactNode } from 'react';
import { useApp, type Route } from '../app/store';
import { useForegroundEnabled } from '../app/foregroundSetting';

const ITEMS: Array<{ route: Route; label: string; path: ReactNode; requiresForeground?: boolean }> = [
  {
    route: 'keyboard',
    label: '键盘使用',
    path: (
      <>
        <rect x="2.5" y="6.5" width="19" height="11" rx="1.8" />
        <path d="M6 10h.01M9 10h.01M12 10h.01M15 10h.01M18 10h.01M6 13.5h.01M18 13.5h.01M9 13.5h9" />
      </>
    )
  },
  {
    route: 'mouse',
    label: '鼠标使用',
    path: (
      <>
        <rect x="7.5" y="2.5" width="9" height="19" rx="4.5" />
        <path d="M12 3v8M7.5 11h9" />
      </>
    )
  },
  {
    route: 'trajectory',
    label: '轨迹',
    path: (
      <>
        <path d="M3.5 18.6c2.6-.6 3.4-5.1 5.4-7.3 1.9-2.1 3.6-1.2 5.2 1.1 1.5 2.2 3.1 2.6 4.4.6 1.1-1.7 1.6-3.2 2-4.6" />
        <circle cx="5.1" cy="16.6" r="1.2" />
        <circle cx="18.4" cy="13" r="1.2" />
      </>
    )
  },
  {
    route: 'gamepad',
    label: '手柄使用',
    path: (
      <>
        <path d="M7.5 8.5h9a5 5 0 0 1 4.8 6.4l-.9 3a3 3 0 0 1-5.2 1.1L13.8 17h-3.6l-1.4 2a3 3 0 0 1-5.2-1.1l-.9-3A5 5 0 0 1 7.5 8.5Z" />
        <path d="M7 12v3M5.5 13.5h3M16 12.5h.01M18 14h.01" />
      </>
    )
  },
  {
    route: 'stats',
    label: '数据展示',
    path: <path d="M4 19V11M9.3 19V5M14.7 19v-6M20 19V9" />
  },
  {
    route: 'data',
    label: '数据浏览',
    path: (
      <>
        <rect x="3.5" y="4" width="17" height="16" rx="2" />
        <path d="M3.5 9h17M8 4v16M13 9v11" />
      </>
    )
  },
  {
    route: 'apps',
    label: '前台应用',
    requiresForeground: true,
    path: (
      <>
        <rect x="3.5" y="4.5" width="7" height="7" rx="1.2" />
        <rect x="13.5" y="4.5" width="7" height="7" rx="1.2" />
        <rect x="3.5" y="14.5" width="7" height="5" rx="1.2" />
        <rect x="13.5" y="14.5" width="7" height="5" rx="1.2" />
      </>
    )
  },
  {
    route: 'settings',
    label: '设置',
    path: (
      <>
        <circle cx="12" cy="12" r="3" />
        <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
      </>
    )
  }
];

export function Rail() {
  const { state } = useApp();
  const foregroundEnabled = useForegroundEnabled();
  const items = ITEMS.filter(item => item.route !== 'settings' && (!item.requiresForeground || foregroundEnabled));
  const settings = ITEMS.find(item => item.route === 'settings');

  const renderItem = (item: typeof ITEMS[number]) => (
    <a
      key={item.route}
      className="rail-btn"
      href={'#/' + item.route}
      data-r={item.route}
      aria-label={item.label}
      title={item.label}
      aria-current={state.route === item.route ? 'page' : undefined}
    >
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
        {item.path}
      </svg>
    </a>
  );

  return (
    <nav className="rail" aria-label="主导航">
      <div className="rail-list">
        {items.map(renderItem)}
      </div>
      {settings && (
        <div className="rail-list rail-list-bottom">
          {renderItem(settings)}
        </div>
      )}
    </nav>
  );
}
