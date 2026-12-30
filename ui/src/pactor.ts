// SPDX-License-Identifier: GPL-3.0-or-later
// Who calls whom on PACTOR, heard in the browser (pure parts, unit-tested):
// the worker's calls (pactor/worker.ts, the web888-pactor crate in
// WebAssembly) merged into a list. What stations send isn't decoded.

/** A call, as the worker posts it: once when it is read, and again with its
 * caller when somebody has answered. */
export interface PactorHeard {
  /** Its start, and the end of what was heard last: s of audio since the
   * last retune. */
  t: number;
  end: number;
  /** The middle of its tones in the audio (Hz). */
  hz: number;
  /** In 2500 Hz (dB). */
  snr: number;
  /** A call, one in the robust mode, or a station that says it is free. */
  kind: "call" | "robust" | "free";
  /** The station called; not heard itself. */
  to: string | null;
  /** The station on the air, once known. */
  from: string | null;
}

export interface PactorRun {
  calls: PactorHeard[];
  now: number;
}

/** A call as listed; the same one later on is the same line. */
export interface PactorCall {
  key: string;
  kind: PactorHeard["kind"];
  to: string | null;
  from: string | null;
  /** UTC s of its latest start, and the middle of its tones (Hz). */
  utc: number;
  rf: number;
  snr: number;
  /** How many times it has been made. */
  times: number;
}

/** Calls kept. */
export const PACTOR_KEEP = 200;

/** The list after a run, the latest first. `dial` is the receiver's, `side`
 * the sideband's sign, `now` UTC seconds. */
export function applyPactor(prev: PactorCall[], run: PactorRun, now: number, dial: number, side: number): PactorCall[] {
  let out = prev;
  for (const h of run.calls) {
    const rf = dial + side * h.hz;
    const utc = now - (run.now - h.t);
    const near = (c: PactorCall) => c.kind === h.kind && c.to === h.to && Math.abs(c.rf - rf) < 200;
    // its caller has become known: that line; else the same call again
    const same = out.find((c) => near(c) && Math.abs(c.utc - utc) < 2);
    const old = same ?? out.find((c) => near(c) && c.from === h.from);
    const c: PactorCall = {
      key: old?.key ?? `${h.to ?? ""} ${h.from ?? ""} ${rf} ${utc}`,
      kind: h.kind,
      to: h.to,
      from: h.from ?? same?.from ?? null,
      utc,
      rf,
      snr: h.snr,
      times: (old?.times ?? 0) + (same ? 0 : 1),
    };
    // (the same call by the same station, from an earlier line)
    const twin = same && out.find((o) => o !== same && near(o) && o.from === c.from);
    if (twin) c.times += twin.times;
    out = [c, ...out.filter((o) => o !== old && o !== twin)];
  }
  return out.slice(0, PACTOR_KEEP);
}
