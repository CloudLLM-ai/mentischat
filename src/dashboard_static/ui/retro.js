// The display switches and the menu keys of every dashboard page.
//
// Loaded in <head> without `defer`, so the CRT and Motion choices are on <html>
// before the first paint (no flash of scanlines on a page that has them off).
// The choices are remembered by the browser under the same keys as
// mentisdb.com and the MentisDB dashboard (`mentis-crt`, `mentis-motion`,
// "on" or "off"), so one choice holds across the family. With nothing stored,
// Motion follows the system's reduced-motion setting, which the style sheet
// also honours on its own. Served without the PIN: it holds no data.
'use strict';
(() => {
  const root = document.documentElement;
  const KEYS = { crt: 'mentis-crt', motion: 'mentis-motion' };
  const stored = name => {
    try {
      const value = localStorage.getItem(KEYS[name]);
      return value === 'on' || value === 'off' ? value : null;
    } catch (_) { return null; }
  };
  const reducedMotion = () => {
    try { return matchMedia('(prefers-reduced-motion: reduce)').matches; } catch (_) { return false; }
  };
  root.dataset.crt = stored('crt') || 'on';
  root.dataset.motion = stored('motion') || (reducedMotion() ? 'off' : 'on');

  // Each [data-display] button flips its switch, shows it with aria-pressed,
  // and remembers it.
  function wireSwitches() {
    document.querySelectorAll('[data-display]').forEach(button => {
      const name = button.dataset.display;
      if (!KEYS[name]) return;
      const show = () => button.setAttribute('aria-pressed', String(root.dataset[name] !== 'off'));
      show();
      button.addEventListener('click', () => {
        root.dataset[name] = root.dataset[name] === 'off' ? 'on' : 'off';
        try { localStorage.setItem(KEYS[name], root.dataset[name]); } catch (_) {}
        show();
      });
    });
  }

  // Menus and lists take the arrow keys: Up and Down move the focus to the
  // previous or next item of the same list (wrapping), Home and End to the
  // first and last, and Enter opens a row that is not a link.
  const ITEMS = '.nav-links a, tr.clickable, .log-list li[tabindex]';
  document.addEventListener('keydown', event => {
    const at = document.activeElement;
    if (!at || !at.matches || !at.matches(ITEMS)) return;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.key === 'Enter') {
      if (at.tagName !== 'A') { event.preventDefault(); at.click(); }
      return;
    }
    const stops = Array.from(at.parentElement ? at.parentElement.children : []).filter(n => n.matches(ITEMS));
    const here = stops.indexOf(at);
    const next = { ArrowUp: here - 1, ArrowDown: here + 1, Home: 0, End: stops.length - 1 }[event.key];
    if (next === undefined || !stops.length) return;
    event.preventDefault();
    stops[(next + stops.length) % stops.length].focus();
  });

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', wireSwitches);
  else wireSwitches();
})();
