// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: the 2G ALE decoder (crates/ale-wasm, ale.wasm) off the
// page's thread. In: {pcm: Float32Array, gen} (12 kHz mono, USB) or
// {reset: true} (a new stream). Out: {run: AleRun, gen} when a
// transmission began, went on or ended, {error} if it can't load.

import type { AleRun } from "../ale.ts";

interface Ale {
  memory: WebAssembly.Memory;
  ale_buffer(n: number): number;
  ale_push(n: number): number;
  ale_output(): number;
  ale_reset(): void;
}

const post = (m: unknown) => (self as unknown as Worker).postMessage(m);
const queue: MessageEvent[] = [];
let ale: Ale | null = null;
let failed = false;

function handle(e: MessageEvent): void {
  const x = ale!;
  const d = e.data;
  if (d?.reset) {
    x.ale_reset();
    return;
  }
  const pcm = d?.pcm as Float32Array | undefined;
  if (!pcm || pcm.length === 0) return;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = x.ale_buffer(pcm.length);
  new Float32Array(x.memory.buffer, ptr, pcm.length).set(pcm);
  const n = x.ale_push(pcm.length);
  if (n === 0) return;
  const json = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.ale_output(), n));
  post({ run: JSON.parse(json) as AleRun, gen: d.gen });
}

self.onmessage = (e: MessageEvent) => {
  if (ale) handle(e);
  else if (!failed) queue.push(e);
};

(async () => {
  try {
    const bytes = await (await fetch("ale.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    ale = instance.exports as unknown as Ale;
    for (const e of queue.splice(0)) handle(e);
  } catch (err) {
    failed = true;
    queue.length = 0;
    post({ error: `ALE decoder didn't load: ${err}` });
  }
})();
