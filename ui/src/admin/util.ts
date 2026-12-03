// SPDX-License-Identifier: GPL-3.0-or-later
// Small helpers the admin pages share.

import { useEffect, useRef } from "preact/hooks";

/** Call `f` now and every `ms` while mounted. */
export function usePoll(f: () => Promise<void>, ms: number) {
  const ref = useRef(f);
  ref.current = f;
  useEffect(() => {
    let stop = false;
    let timer: number | undefined;
    const run = async () => {
      await ref.current().catch(() => {});
      if (!stop) timer = window.setTimeout(run, ms);
    };
    void run();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [ms]);
}

/** How long ago a Unix time was: "12 s", "5 min", "2 h 3 min". */
export function ago(unixS: number): string {
  const s = Math.max(0, Date.now() / 1000 - unixS);
  if (s < 60) return `${s.toFixed(0)} s`;
  if (s < 3600) return `${(s / 60).toFixed(0)} min`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}

/** Cards packed without holes: `.cards` is a grid of small rows
 * (`grid-auto-rows` in style.css) and each card spans as many as its
 * height needs, so a short card no longer leaves the rest of its row
 * empty. The order stays the source's, row by row; cards that change
 * height (polled pages) are measured again. Watches everything under
 * `root`. Returns the cleanup. */
export function packCards(root: HTMLElement): () => void {
  const ROW = 4; // px: grid-auto-rows
  const gap = (c: HTMLElement) => parseFloat(getComputedStyle(c.parentElement!).columnGap) || 12;
  const place = (c: HTMLElement) => {
    const h = c.getBoundingClientRect().height;
    c.style.gridRowEnd = `span ${Math.max(1, Math.ceil((h + gap(c)) / ROW))}`;
  };
  const ro = new ResizeObserver((es) => es.forEach((e) => place(e.target as HTMLElement)));
  const seen = new WeakSet<Element>();
  const scan = () =>
    root.querySelectorAll<HTMLElement>(".cards > *").forEach((c) => {
      if (seen.has(c)) return;
      seen.add(c);
      ro.observe(c);
      place(c);
    });
  const mo = new MutationObserver(scan);
  mo.observe(root, { childList: true, subtree: true });
  scan();
  return () => {
    mo.disconnect();
    ro.disconnect();
  };
}
