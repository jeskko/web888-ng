// SPDX-License-Identifier: GPL-3.0-or-later
// The decoder panels' rows over a retune. Pure, unit-tested.

let retired = 0;

/** The rows to keep when a skimmer starts over on another stream: those
 * already quiet, for their last moments, under ids of their own (below
 * 0). The skimmer counts its signals from 1 again, and a new station's
 * text must not go on an old one's row. Id 0 (none) stays. */
export function retire<T extends { id: number }>(rows: T[]): T[] {
  return rows.map((x) => (x.id > 0 ? { ...x, id: -++retired } : x));
}
