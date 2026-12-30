// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: who is on VARA (crates/vara-wasm, vara.wasm) off the
// page's thread. In: {pcm: Float32Array, gen} (12 kHz mono, USB) or
// {reset: true} (a new stream) or {contents: boolean} (whether frames come
// with what they say). Out: {run: VaraRun, gen} when
// frames were heard, {error} if it can't load.

import type { VaraRun } from "../vara.ts";

interface Vara {
  memory: WebAssembly.Memory;
  vara_buffer(n: number): number;
  vara_push(n: number): number;
  vara_output(): number;
  vara_contents(on: number): void;
  vara_reset(): void;
}

const post = (m: unknown) => (self as unknown as Worker).postMessage(m);
const queue: MessageEvent[] = [];
let vara: Vara | null = null;
let failed = false;

function handle(e: MessageEvent): void {
  const x = vara!;
  const d = e.data;
  if (d?.reset) {
    x.vara_reset();
    return;
  }
  if (d?.contents !== undefined) {
    x.vara_contents(d.contents ? 1 : 0);
    return;
  }
  const pcm = d?.pcm as Float32Array | undefined;
  if (!pcm || pcm.length === 0) return;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = x.vara_buffer(pcm.length);
  new Float32Array(x.memory.buffer, ptr, pcm.length).set(pcm);
  const n = x.vara_push(pcm.length);
  if (n === 0) return;
  const json = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.vara_output(), n));
  post({ run: JSON.parse(json) as VaraRun, gen: d.gen });
}

self.onmessage = (e: MessageEvent) => {
  if (vara) handle(e);
  else if (!failed) queue.push(e);
};

(async () => {
  try {
    const bytes = await (await fetch("vara.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    vara = instance.exports as unknown as Vara;
    for (const e of queue.splice(0)) handle(e);
  } catch (err) {
    failed = true;
    queue.length = 0;
    post({ error: `VARA decoder didn't load: ${err}` });
  }
})();
