// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: who is on packet radio (crates/ax25-wasm, ax25.wasm) off the
// page's thread. In: {pcm: Float32Array, gen} (12 kHz mono) or
// {reset: true, vhf} (a new stream; vhf: 1200 Bd on FM) or {contents: boolean} (whether
// frames come with what they say). Out: {run: PacketRun, gen} when
// frames were heard, {error} if it can't load.

import type { PacketRun } from "../packet.ts";

interface Ax25 {
  memory: WebAssembly.Memory;
  ax25_buffer(n: number): number;
  ax25_push(n: number): number;
  ax25_output(): number;
  ax25_contents(on: number): void;
  ax25_reset(vhf: number): void;
}

const post = (m: unknown) => (self as unknown as Worker).postMessage(m);
const queue: MessageEvent[] = [];
let ax25: Ax25 | null = null;
let failed = false;

function handle(e: MessageEvent): void {
  const x = ax25!;
  const d = e.data;
  if (d?.reset) {
    x.ax25_reset(d.vhf ? 1 : 0);
    return;
  }
  if (d?.contents !== undefined) {
    x.ax25_contents(d.contents ? 1 : 0);
    return;
  }
  const pcm = d?.pcm as Float32Array | undefined;
  if (!pcm || pcm.length === 0) return;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = x.ax25_buffer(pcm.length);
  new Float32Array(x.memory.buffer, ptr, pcm.length).set(pcm);
  const n = x.ax25_push(pcm.length);
  if (n === 0) return;
  const json = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.ax25_output(), n));
  post({ run: JSON.parse(json) as PacketRun, gen: d.gen });
}

self.onmessage = (e: MessageEvent) => {
  if (ax25) handle(e);
  else if (!failed) queue.push(e);
};

(async () => {
  try {
    const bytes = await (await fetch("ax25.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    ax25 = instance.exports as unknown as Ax25;
    for (const e of queue.splice(0)) handle(e);
  } catch (err) {
    failed = true;
    queue.length = 0;
    post({ error: `Packet decoder didn't load: ${err}` });
  }
})();
