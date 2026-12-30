// SPDX-License-Identifier: GPL-3.0-or-later
// What stations on VARA and packet radio send, for tests (pure parts,
// unit-tested): only while "Show data" is ticked, which the receiver's owner
// has to allow (`[limits] show_data`). It stays in this page: it is not
// kept, not sent anywhere and in no list of stations.

export interface DataFrame {
  key: number;
  utc: number;
  rf: number;
  /** Who sent it and to whom, where it says. */
  from: string | null;
  to: string | null;
  /** The frame's type or level. */
  what: string;
  bytes: number;
  compressed: boolean;
  /** It was, and `data` is its text. */
  expanded: boolean;
  /** What it carries, in hex. */
  data: string;
}

/** Frames kept while shown. */
export const DATA_KEEP = 100;

let keys = 0;

/** The latest first. */
export function addData(prev: DataFrame[], add: Omit<DataFrame, "key">[]): DataFrame[] {
  if (add.length === 0) return prev;
  return [...add.map((f) => ({ ...f, key: ++keys })).reverse(), ...prev].slice(0, DATA_KEEP);
}

/** The bytes as text where they can be read as such, else in hex. */
export function readable(data: string): { text: string; hex: boolean } {
  const pairs = data.match(/../g) ?? [];
  const b = Uint8Array.from(pairs, (p) => parseInt(p, 16));
  let s: string;
  // what a letter beyond ASCII counts: random bytes are full of them, but
  // are hardly ever good UTF-8
  let letter = 1;
  try {
    s = new TextDecoder("utf-8", { fatal: true }).decode(b);
  } catch {
    s = new TextDecoder("windows-1252").decode(b);
    letter = 0.5;
  }
  s = s.replace(/\r\n?/g, "\n");
  // (control and format characters: also those that turn the text's direction)
  const odd = /[^\P{C}\n\t]/gu;
  const all = [...s];
  const good = all.reduce((n, c) => n + (/[ -~\n\t]/.test(c) ? 1 : /[^\P{C}]/u.test(c) ? 0 : letter), 0);
  if (all.length > 0 && good >= 0.85 * all.length) return { text: s.replace(odd, "·"), hex: false };
  return { text: pairs.join(" "), hex: true };
}
