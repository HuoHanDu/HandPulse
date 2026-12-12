import { useState, type ReactNode } from 'react';

interface Props {
  title: string;
  subtitle?: string;
  badge?: string;
  headerRight?: ReactNode;
  defaultOpen?: boolean;
  storageKey?: string;
  className?: string;
  children: ReactNode;
}

function readInitial(storageKey: string | undefined, defaultOpen: boolean): boolean {
  if (!storageKey) return defaultOpen;
  try {
    const raw = window.localStorage.getItem(storageKey);
    if (raw === '1') return true;
    if (raw === '0') return false;
  } catch {
    // 忽略本地存储异常
  }
  return defaultOpen;
}

export function CollapsibleCard({
  title,
  subtitle,
  badge,
  headerRight,
  defaultOpen = true,
  storageKey,
  className = '',
  children
}: Props) {
  const [open, setOpen] = useState<boolean>(() => readInitial(storageKey, defaultOpen));

  const toggle = () => {
    setOpen((prev) => {
      const next = !prev;
      if (storageKey) {
        try {
          window.localStorage.setItem(storageKey, next ? '1' : '0');
        } catch {
          // 忽略本地存储异常
        }
      }
      return next;
    });
  };

  return (
    <section className={`hp-card hp-collapsible ${open ? 'is-open' : 'is-collapsed'} ${className}`}>
      <div className="hp-collapsible-head">
        <button
          type="button"
          className="hp-collapsible-toggle"
          aria-expanded={open}
          onClick={toggle}
        >
          <span className="hp-chevron" aria-hidden="true">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="6 9 12 15 18 9" />
            </svg>
          </span>
          <span className="hp-collapsible-title">{title}</span>
          {badge && <span className="hp-collapsible-badge">{badge}</span>}
          {subtitle && <span className="hp-collapsible-sub">{subtitle}</span>}
        </button>
        {open && headerRight && <div className="hp-collapsible-right">{headerRight}</div>}
      </div>
      {open && <div className="hp-collapsible-body">{children}</div>}
    </section>
  );
}
