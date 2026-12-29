import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach, vi } from 'vitest';

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

HTMLElement.prototype.showPopover = function () {};
HTMLElement.prototype.hidePopover = function () {};
Element.prototype.getAnimations = () => [];
Element.prototype.scrollIntoView = function () {};
Element.prototype.checkVisibility = function () {
  return this.closest('[hidden], [inert]') === null;
};
Element.prototype.getClientRects = function () {
  const rect = this.getBoundingClientRect();
  return Object.assign(this.checkVisibility() ? [rect] : [], {
    item: (index: number) => index === 0 && this.checkVisibility() ? rect : null,
  });
};
document.elementFromPoint = () => null;
document.elementsFromPoint = () => [];
globalThis.CSS ??= {} as typeof CSS;
CSS.supports ??= () => false;
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};
document.head.append(Object.assign(document.createElement('style'), {
  textContent: '[popover]:not([hidden]) { display: block !important }',
}));
