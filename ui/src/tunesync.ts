// SPDX-License-Identifier: GPL-3.0-or-later
// Tuning faster than the server answers: its `state` for an earlier
// `tune` arrives after we have tuned on, and would put the dial back
// (the phone's wheel sends one per click). Frequencies we sent in the
// last two seconds are remembered; a state that carries one of them
// (not the newest) is an old answer, and the dial keeps the newest.
// Pure, unit-tested.

const KEEP_MS = 2000;

export class TuneSync {
  private sent: { hz: number; at: number }[] = [];

  /** We sent a tune to `hz`. */
  note(hz: number, now: number): void {
    this.sent = this.sent.filter((s) => now - s.at < KEEP_MS);
    this.sent.push({ hz, at: now });
  }

  /** The frequency to show when the server's state says `hz`. */
  settle(hz: number, now: number): number {
    this.sent = this.sent.filter((s) => now - s.at < KEEP_MS);
    const newest = this.sent[this.sent.length - 1];
    if (!newest || hz === newest.hz) return hz;
    return this.sent.some((s) => s.hz === hz) ? newest.hz : hz;
  }
}

/** A view: where the waterfall is centred and how far it is zoomed. */
export interface ViewPos {
  center_hz: number;
  decim: number;
}

const same = (a: ViewPos, b: ViewPos) => a.decim === b.decim && Math.abs(a.center_hz - b.center_hz) < 0.5;

/** The same for the view: dragging the waterfall sends a view every
 * 100 ms, and the answer to an earlier one put the view (and the
 * frequency ribbon) back for a moment. A state that carries a view we
 * sent in the last two seconds keeps the view shown, which is the
 * newest; one we didn't send (the server clamped it, or another tab of
 * ours) goes through. */
export class ViewSync {
  private sent: { v: ViewPos; at: number }[] = [];

  /** We sent view `v`. */
  note(v: ViewPos, now: number): void {
    this.sent = this.sent.filter((s) => now - s.at < KEEP_MS);
    this.sent.push({ v: { center_hz: v.center_hz, decim: v.decim }, at: now });
  }

  /** The view to show when the server's state says `got` and the page
   * shows `shown`. */
  settle<T extends ViewPos>(got: T, shown: T | undefined, now: number): T {
    this.sent = this.sent.filter((s) => now - s.at < KEEP_MS);
    if (!shown || same(got, shown)) return got;
    return this.sent.some((s) => same(s.v, got)) ? shown : got;
  }
}
