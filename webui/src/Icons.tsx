import type { ReactNode } from 'react';

const artwork = {
  shield: <path d="M12 2 3.5 5v6q0 7 8.5 11Q20.5 18 20.5 11V5Z M8.5 11l2.7 2.7 4.8-5" />,
  info: <><circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-9v.2"/></>,
  phone: <><rect x="6" y="2.5" width="12" height="19" rx="2"/><path d="M11 18.5h2" /></>,
  nodes: <><rect x="3" y="4" width="18" height="6.5" rx="1.5" /><rect x="3" y="13.5" width="18" height="6.5" rx="1.5" /><path d="M7 7.25h.01M7 16.75h.01" /></>,
  links: <><path d="M9.5 14.5l5-5M8 16l-1.3 1.3a3.5 3.5 0 0 1-5-5l3.5-3.5a3.5 3.5 0 0 1 5 0M16 8l1.3-1.3a3.5 3.5 0 0 1 5 5l-3.5 3.5a3.5 3.5 0 0 1-5 0" /></>,
  events: <><circle cx="12" cy="12" r="9" /><path d="M12 7v5l3 2" /></>,
  settings: <><path d="M4 6h16M4 12h16M4 18h16" /><path className="icon-knob" d="M8 4v4m8 2v4M9 16v4" /></>,
  search: <><circle cx="10.8" cy="10.8" r="5.8" /><path d="m15 15 4.5 4.5" /></>,
  sun: <><circle cx="12" cy="12" r="4" /><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5" /></>,
  moon: <path d="M20.5 15a8.8 8.8 0 0 1-11.5-11.5A8.8 8.8 0 1 0 20.5 15Z" />,
  monitor: <><rect x="3" y="4" width="18" height="13" rx="1.5" /><path d="M9 21h6m-3-4v4" /></>,
  warning: <><path d="M10.5 4.3a1.7 1.7 0 0 1 3 0l8 14A1.7 1.7 0 0 1 20 21H4a1.7 1.7 0 0 1-1.5-2.7l8-14z" /><path d="M12 9v4m0 4h.01" /></>,
  close: <path d="m6 6 12 12M18 6 6 18" />,
  peer: <><rect x="3" y="4" width="18" height="6.5" rx="1.5" /><rect x="3" y="13.5" width="18" height="6.5" rx="1.5" /><path d="M7 7.25h.01M7 16.75h.01" /></>,
  pulse: <path d="M2 12h5l3-7 4 14 3-7h5" />,
  ticket: <path d="M3 6h18v4a2 2 0 0 0 0 4v4H3v-4a2 2 0 0 0 0-4Zm12 2v2m0 4v2" />,
  chevron: <path d="m6 9 6 6 6-6" />,
  chevronRight: <path d="m9 6 6 6-6 6" />,
  copy: <><rect x="9" y="9" width="11" height="11" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></>,
  plus: <path d="M12 5v14M5 12h14" />,
  braid: <path d="M3 6h3c6 0 6 12 12 12h3M3 12h3c6 0 6-6 12-6h3M3 18h3c6 0 6-6 12-6h3" />,
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof artwork;

export function Icon({ name }: { name: IconName }) {
  return (
    <svg aria-hidden="true" focusable="false" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round">
      {artwork[name]}
    </svg>
  );
}
