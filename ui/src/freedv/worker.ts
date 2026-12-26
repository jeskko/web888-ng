// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: the FreeDV RADE V2 receiver (crates/rade-wasm, rade.wasm)
// off the page's thread. In: {pcm: Float32Array, gen} (12 kHz mono, USB),
// {quiet: boolean} (silence or the radio between overs) or {reset: true}.
// Out: {ready: true} once loaded, {audio: Float32Array, status, call, gen}
// for each pcm (16 kHz: the speech, else what is heard between overs;
// call: what the over's sender calls itself, "" until known),
// {error} if it can't load.

interface Rade {
  memory: WebAssembly.Memory;
  rade_buffer(n: number): number;
  rade_push(n: number): number;
  rade_audio(): number;
  rade_status(): number;
  rade_call(): number;
  rade_call_len(): number;
  rade_quiet(on: number): void;
  rade_reset(): void;
}

const post = (m: unknown, t: Transferable[] = []) => (self as unknown as Worker).postMessage(m, t);
let rade: Rade | null = null;
// what was asked for before it loaded (the audio of that time was played
// by the page itself)
let quiet = false;

self.onmessage = (e: MessageEvent) => {
  const d = e.data;
  if (typeof d?.quiet === "boolean") quiet = d.quiet;
  const x = rade;
  if (!x) return;
  if (typeof d?.quiet === "boolean") x.rade_quiet(quiet ? 1 : 0);
  if (d?.reset) x.rade_reset();
  const pcm = d?.pcm as Float32Array | undefined;
  if (!pcm) return;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = x.rade_buffer(pcm.length);
  new Float32Array(x.memory.buffer, ptr, pcm.length).set(pcm);
  const n = x.rade_push(pcm.length);
  const audio = new Float32Array(x.memory.buffer, x.rade_audio(), n).slice();
  const status = [...new Float32Array(x.memory.buffer, x.rade_status(), 4)];
  const call = String.fromCharCode(...new Uint8Array(x.memory.buffer, x.rade_call(), x.rade_call_len()));
  post({ audio, status, call, gen: d.gen }, [audio.buffer]);
};

(async () => {
  try {
    const bytes = await (await fetch("rade.wasm")).arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    rade = instance.exports as unknown as Rade;
    rade.rade_quiet(quiet ? 1 : 0);
    // the networks are built with the first call: not while audio waits
    rade.rade_reset();
    post({ ready: true });
  } catch (err) {
    post({ error: `FreeDV decoder didn't load: ${err}` });
  }
})();
