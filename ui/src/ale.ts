// SPDX-License-Identifier: GPL-3.0-or-later
// 2G ALE decoded in the browser (pure parts, unit-tested): the worker's
// transmissions (ale/worker.ts, the web888-ale crate in WebAssembly)
// merged into a list, and what their addresses mean.

/** A transmission so far, as the worker posts it. */
export interface AleTx {
  id: number;
  /** Its start and end, s of audio since the last retune. */
  t: number;
  end: number;
  /** The lowest tone's audio frequency (750 Hz when tuned right). */
  hz: number;
  /** In 2500 Hz (dB). */
  snr: number;
  /** Words sent, and those not readable. */
  words: number;
  lost: number;
  done: boolean;
  /** To a station, a sounding (only who sends), or neither end heard. */
  kind: "call" | "sound" | "part";
  to: string[];
  from: string | null;
  /** Ended with TIS (an answer is welcome) or TWAS. */
  open: boolean | null;
  msg: string[];
  cmd: string[];
  /** The CRC of its message matched. */
  crc: boolean;
  gaps: boolean;
}

export interface AleRun {
  tx: AleTx[];
  now: number;
}

/** A transmission as listed. */
export interface AleMsg extends AleTx {
  /** Unique over retunes: the stream and the worker's id. */
  key: string;
  /** UTC s of its start. */
  utc: number;
  /** The dial (USB) it is on, Hz. */
  rf: number;
  /** Soundings of the same station merged into this line. */
  times: number;
}

/** Transmissions kept. */
export const ALE_KEEP = 200;
/** The lowest tone above the dial (Hz). */
export const ALE_TONE0 = 750;

/** Amateur ALE channels (HFLINK's HFN net: calling, soundings and
 * texts), USB dials in kHz. */
export const ALE_CHANNELS = [1843, 3596, 7102, 10145.5, 14109, 18106, 21096, 24926, 28146];

/** The list after a run, newest first. `dial` is the receiver's, `now`
 * UTC seconds, `gen` the stream. A station sounding again where it did
 * last counts up instead of a new line. */
export function applyAle(prev: AleMsg[], run: AleRun, now: number, dial: number, gen: number): AleMsg[] {
  let list = prev;
  for (const x of run.tx) {
    const key = `${gen}:${x.id}`;
    const m: AleMsg = { ...x, key, utc: now - (run.now - x.t), rf: Math.round(dial + x.hz - ALE_TONE0), times: 1 };
    const i = list.findIndex((o) => o.key === key);
    if (i >= 0) {
      m.times = list[i].times;
      list = list.map((o, j) => (j === i ? m : o));
    } else list = [m, ...list];
    if (m.done) list = merged(list, m);
  }
  return list.slice(0, ALE_KEEP);
}

function merged(list: AleMsg[], m: AleMsg): AleMsg[] {
  if (m.kind !== "sound" || !m.from || m.from.includes("…")) return list;
  const old = list.find((o) => o !== m && o.done && o.kind === "sound" && o.from === m.from && Math.abs(o.rf - m.rf) < 100);
  if (!old) return list;
  return list.filter((o) => o !== old).map((o) => (o === m ? { ...m, times: old.times + m.times } : o));
}

/** Special addresses (A.5.2.4 of the standard): to all, or to any, or to
 * those ending with a letter or two; null: a station's own. */
export function aleGroup(a: string): { who: "all" | "any"; ending: string } | null {
  if (a === "@?@") return { who: "all", ending: "" };
  if (a === "@@?") return { who: "any", ending: "" };
  let m = /^@([A-Z0-9])@$/.exec(a);
  if (m) return { who: "all", ending: m[1] };
  m = /^@@?([A-Z0-9]{1,2})$/.exec(a);
  if (m && a.length === 3) return { who: "any", ending: m[1] };
  return null;
}
