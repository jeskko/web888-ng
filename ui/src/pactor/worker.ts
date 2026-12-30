// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: who calls whom on PACTOR (crates/pactor-wasm, pactor.wasm) off
// the page's thread. In: {pcm: Float32Array, gen} (12 kHz mono) or
// {reset: true} (a new stream). Out: {run: PactorRun, gen} when calls were
// heard, {error} if it can't load.

import type { PactorRun } from "../pactor.ts";

interface Wasm {
  memory: WebAssembly.Memory;
  pactor_buffer(n: number): number;
  pactor_push(n: number): number;
  pactor_output(): number;
  pactor_reset(): void;
}

const post = (m: unknown) => (self as unknown as Worker).postMessage(m);
const queue: MessageEvent[] = [];
let pactor: Wasm | null = null;
let failed = false;

function handle(e: MessageEvent): void {
  const x = pactor!;
  const d = e.data;
  if (d?.reset) {
    x.pactor_reset();
    return;
  }
  const pcm = d?.pcm as Float32Array | undefined;
  if (!pcm || pcm.length === 0) return;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = x.pactor_buffer(pcm.length);
  new Float32Array(x.memory.buffer, ptr, pcm.length).set(pcm);
  const n = x.pactor_push(pcm.length);
  if (n === 0) return;
  const json = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.pactor_output(), n));
  post({ run: JSON.parse(json) as PactorRun, gen: d.gen });
}

self.onmessage = (e: MessageEvent) => {
  if (pactor) handle(e);
  else if (!failed) queue.push(e);
};

(async () => {
  try {
    const bytes = await (await fetch("pactor.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    pactor = instance.exports as unknown as Wasm;
    for (const e of queue.splice(0)) handle(e);
  } catch (err) {
    failed = true;
    queue.length = 0;
    post({ error: `PACTOR decoder didn't load: ${err}` });
  }
})();
