import { useEffect, useState } from 'react';

export type Scheme = 'system' | 'light' | 'dark';

export const SCHEMES: { value: Scheme; label: string }[] = [
  { value: 'system', label: '跟随系统' },
  { value: 'dark', label: '暗色仪表' },
  { value: 'light', label: '暖纸仪表' },
];

const STORAGE_KEY = 'braid-color-scheme';

function normalize(value: string | null): Scheme {
  return value === 'light' || value === 'dark' ? value : 'system';
}

function readScheme(): Scheme {
  try {
    return normalize(localStorage.getItem(STORAGE_KEY));
  } catch {
    return 'system';
  }
}

function applyScheme(scheme: Scheme): void {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]');
  if (meta) meta.content = scheme === 'system' ? 'light dark' : scheme;
  if (scheme === 'system') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = scheme;
}

export function useScheme() {
  const [scheme, setScheme] = useState(readScheme);

  useEffect(() => {
    applyScheme(readScheme());
    const sync = (event: StorageEvent) => {
      if (event.key !== STORAGE_KEY && event.key !== null) return;
      const value = normalize(event.newValue);
      applyScheme(value);
      setScheme(value);
    };
    window.addEventListener('storage', sync);
    return () => window.removeEventListener('storage', sync);
  }, []);

  function changeScheme(value: Scheme) {
    applyScheme(value);
    setScheme(value);
    try {
      localStorage.setItem(STORAGE_KEY, value);
    } catch {
      // The preference still applies in this tab when storage is unavailable.
    }
  }

  return { scheme, changeScheme };
}
