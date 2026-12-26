// SPDX-License-Identifier: GPL-3.0-or-later
// The RADE receiver's speed in WebAssembly, and its speech:
//   node speed.mjs rade.wasm IN.wav [OUT.wav]     (12 kHz mono)
import { readFileSync, writeFileSync } from "node:fs";

const [wasm, wav, out] = process.argv.slice(2);
const { instance } = await WebAssembly.instantiate(readFileSync(wasm), {});
const x = instance.exports;
const b = readFileSync(wav);
const at = b.indexOf("data") + 8;
const pcm = new Int16Array(b.buffer.slice(b.byteOffset + at, b.byteOffset + b.length - ((b.length - at) % 2)));
const N = 960; // 80 ms
const speech = [];
let worst = 0, busy = 0;
for (let i = 0; i + N <= pcm.length; i += N) {
  const p = x.rade_buffer(N);
  const f = new Float32Array(x.memory.buffer, p, N);
  for (let k = 0; k < N; k++) f[k] = pcm[i + k] / 32768;
  const t = performance.now();
  const n = x.rade_push(N);
  const d = performance.now() - t;
  busy += d;
  if (i > 24000) worst = Math.max(worst, d);
  if (n) speech.push(new Float32Array(x.memory.buffer, x.rade_audio(), n).slice());
}
const n = speech.reduce((a, s) => a + s.length, 0);
const secs = pcm.length / 12000;
console.log(`${secs.toFixed(1)} s in, ${(n / 16000).toFixed(1)} s of speech; ${(secs * 1000 / busy).toFixed(1)} times real time, worst 80 ms block ${worst.toFixed(1)} ms`);
if (out) {
  const w = Buffer.alloc(44 + 2 * n);
  w.write("RIFF"); w.writeUInt32LE(36 + 2 * n, 4); w.write("WAVEfmt ", 8); w.writeUInt32LE(16, 16);
  w.writeUInt16LE(1, 20); w.writeUInt16LE(1, 22); w.writeUInt32LE(16000, 24); w.writeUInt32LE(32000, 28);
  w.writeUInt16LE(2, 32); w.writeUInt16LE(16, 34); w.write("data", 36); w.writeUInt32LE(2 * n, 40);
  let k = 44;
  for (const s of speech) for (const v of s) { w.writeInt16LE(Math.max(-32767, Math.min(32767, Math.round(v * 32768))), k); k += 2; }
  writeFileSync(out, w);
}
