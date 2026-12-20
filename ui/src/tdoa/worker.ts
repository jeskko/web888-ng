// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: the TDoA engine (crates/tdoa-wasm, tdoa.wasm) off the page's
// thread. In: a RunRequest (tdoa/core.ts). Out: a RunReply with the
// pairs, the fixes and the map's scores, or {error} if it can't load.

import type { RunReply, RunRequest, RunResult } from "./core.ts";

interface Td {
  memory: WebAssembly.Memory;
  td_reset(): void;
  td_add(lat: number, lon: number, delay: number): number;
  td_buffer(n: number): number;
  td_segment(rx: number, t0: number, rate: number, n: number): void;
  td_run(
    fs: number,
    block: number,
    margin: number,
    lo: number,
    hi: number,
    phat: number,
    lat0: number,
    lon0: number,
    lat1: number,
    lon1: number,
    nlat: number,
    nlon: number,
  ): number;
  td_notch(lo: number, hi: number): void;
  td_output(): number;
  td_map(): number;
}

const post = (m: RunReply, transfer: Transferable[] = []) => (self as unknown as Worker).postMessage(m, transfer);
const queue: MessageEvent[] = [];
let td: Td | null = null;
let failed = false;

function handle(e: MessageEvent): void {
  const x = td!;
  const r = e.data as RunRequest;
  const start = performance.now();
  x.td_reset();
  for (const rx of r.receivers) {
    const k = x.td_add(rx.lat, rx.lon, rx.delay);
    for (const s of rx.segs) {
      const n = s.iq.length / 2;
      // allocate first: it may grow the memory, which detaches the old buffer
      const ptr = x.td_buffer(n);
      new Float32Array(x.memory.buffer, ptr, 2 * n).set(s.iq);
      x.td_segment(k, s.t0, s.rate, n);
    }
  }
  for (const [lo, hi] of r.notches) x.td_notch(lo, hi);
  const b = r.box;
  const len = x.td_run(r.fs, r.block, r.margin, r.band[0], r.band[1], r.phat ? 1 : 0, b.lat0, b.lon0, b.lat1, b.lon1, r.nlat, r.nlon);
  const json = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.td_output(), len));
  const result = JSON.parse(json) as RunResult;
  const map = result.error ? new Float32Array(0) : new Float32Array(x.memory.buffer, x.td_map(), r.nlat * r.nlon).slice();
  post({ id: r.id, result, map, ms: performance.now() - start }, [map.buffer]);
}

self.onmessage = (e: MessageEvent) => {
  if (td) {
    try {
      handle(e);
    } catch (err) {
      post({ id: (e.data as RunRequest).id, error: String(err) });
    }
  } else if (!failed) queue.push(e);
};

(async () => {
  try {
    const bytes = await (await fetch("tdoa.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    td = instance.exports as unknown as Td;
    for (const e of queue.splice(0)) self.onmessage!(e);
  } catch (err) {
    failed = true;
    queue.length = 0;
    post({ id: -1, error: `TDoA engine didn't load: ${err}` });
  }
})();
