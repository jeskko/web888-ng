// SPDX-License-Identifier: GPL-3.0-or-later
// The phone's panel between the waterfall and the dock: which one shows,
// and how tall (pure, unit-tested; the page is ctl/mpanels.tsx).

export type PanelSize = "low" | "large";

/** The least left of the waterfall, and the least of a panel (px). */
export const VIEW_MIN = 120;
export const PANEL_MIN = 120;

/** The panel to show, of those `on`: one just turned on (not in `before`),
 * else the one shown last, else the first. */
export function shownPanel(on: string[], before: string[], last: string): string | null {
  const fresh = on.filter((l) => !before.includes(l));
  if (fresh.length) return fresh.includes(last) ? last : fresh[0];
  return on.includes(last) ? last : (on[0] ?? null);
}

/** A panel's height as a share of the `room` (px; 0: not known) it has
 * with the waterfall, within limits. */
export function panelHeight(share: number, room: number): number {
  const lo = room > 0 ? PANEL_MIN / room : 0.15;
  const hi = room > 0 ? 1 - VIEW_MIN / room : 0.85;
  return hi < lo ? 0.5 : Math.min(hi, Math.max(lo, share));
}
