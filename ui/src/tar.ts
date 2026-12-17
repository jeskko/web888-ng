// SPDX-License-Identifier: GPL-3.0-or-later
// A ustar archive (POSIX.1-1988) of a few files: what a SigMF archive
// (.sigmf) is. Names up to 100 bytes (ASCII), sizes under 8 GiB.

export interface TarEntry {
  name: string;
  data: Uint8Array;
  /** Modification time (Unix s). */
  mtime?: number;
}

const BLOCK = 512;

function header(e: TarEntry): Uint8Array {
  const h = new Uint8Array(BLOCK);
  const str = (o: number, len: number, s: string) => {
    for (let i = 0; i < s.length && i < len; i++) h[o + i] = s.charCodeAt(i) & 0x7f;
  };
  const oct = (o: number, len: number, v: number) => str(o, len - 1, Math.floor(v).toString(8).padStart(len - 1, "0"));
  if (e.name.length > 100) throw new Error(`tar: name too long: ${e.name}`);
  str(0, 100, e.name);
  oct(100, 8, 0o644);
  oct(108, 8, 0);
  oct(116, 8, 0);
  oct(124, 12, e.data.length);
  oct(136, 12, e.mtime ?? 0);
  str(148, 8, "        "); // the checksum counts its own field as spaces
  h[156] = 0x30; // "0": a regular file
  str(257, 6, "ustar");
  str(263, 2, "00");
  let sum = 0;
  for (const b of h) sum += b;
  str(148, 7, sum.toString(8).padStart(6, "0") + "\0");
  return h;
}

/** The archive: each file's header and its data padded to 512 bytes, then two zero blocks. */
export function tarFile(entries: TarEntry[]): Uint8Array {
  const pad = (n: number) => Math.ceil(n / BLOCK) * BLOCK;
  const size = entries.reduce((s, e) => s + BLOCK + pad(e.data.length), 0) + 2 * BLOCK;
  const out = new Uint8Array(size);
  let o = 0;
  for (const e of entries) {
    out.set(header(e), o);
    out.set(e.data, o + BLOCK);
    o += BLOCK + pad(e.data.length);
  }
  return out;
}
