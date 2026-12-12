import { useSyncExternalStore } from 'react';
import type { Route } from './store';

const ROUTES: Route[] = ['stats', 'keyboard', 'mouse', 'trajectory', 'gamepad', 'data', 'apps', 'settings'];

export function parseRoute(): Route {
  const h = (location.hash || '').replace(/^#\/?/, '').split('?')[0];
  return (ROUTES as string[]).includes(h) ? (h as Route) : 'stats';
}

function subscribe(onChange: () => void): () => void {
  window.addEventListener('hashchange', onChange);
  return () => window.removeEventListener('hashchange', onChange);
}

/** hash 路由（#/stats 等），与原型一致；不引 router 库。 */
export function useHashRoute(): Route {
  return useSyncExternalStore(subscribe, parseRoute, () => 'stats' as Route);
}

export function ensureDefaultHash(): void {
  if (location.hash) return;
  try {
    history.replaceState(null, '', '#/stats');
  } catch {
    location.hash = '#/stats';
  }
}
