// SPDX-License-Identifier: GPL-3.0-or-later
// Web Worker: the DRM receiver (crates/drm-wasm, drm.wasm) and the sound's
// decoder (xaac.wasm, scripts/build-xaac.sh; a receiver may not have it)
// off the page's thread. In: {iq: Float32Array, gen} (24 kS/s, I and Q
// interleaved, the dial at 0 Hz), {service: number | null} (which to hear)
// or {reset: true}. Out: {ready: true, sound: boolean} once loaded, for
// each iq {audio: Float32Array, rate, stereo, gen}, a few times a second
// {status: DrmStatus, gen} and with each new frame {cells: Float32Array}
// (the constellation), {error} if it can't load.

import { DrmFlow, drmFrames, type DrmStatus } from "../drm.ts";

interface Drm {
  memory: WebAssembly.Memory;
  drm_buffer(n: number): number;
  drm_push(n: number): number;
  drm_frames(): number;
  drm_config(): number;
  drm_config_len(): number;
  drm_status(): number;
  drm_status_len(): number;
  drm_cells(): number;
  drm_cells_len(): number;
  drm_service(i: number): void;
  drm_reset(): void;
}

interface Xaac {
  memory: WebAssembly.Memory;
  xaac_input(): number;
  xaac_open(n: number): number;
  xaac_decode(n: number): number;
  xaac_output(): number;
  xaac_rate(): number;
  xaac_channels(): number;
}

const post = (m: unknown, t: Transferable[] = []) => (self as unknown as Worker).postMessage(m, t);
let drm: Drm | null = null;
let codec: WebAssembly.Module | null = null;
let xaac: Xaac | null = null;
/** The configuration `xaac` is open with. */
let config = "";
const flow = new DrmFlow();
let service: number | null = null;
let told = 0;
let seen = "";

/** One frame to the decoder; how many samples a channel came out. */
function decode(x: Xaac, data: Uint8Array): number {
  new Uint8Array(x.memory.buffer, x.xaac_input(), data.length).set(data);
  return x.xaac_decode(data.length);
}

function sound(d: Drm, octets: number, frame: number): void {
  const frames = drmFrames(new Uint8Array(d.memory.buffer, d.drm_frames(), octets));
  const c = new Uint8Array(d.memory.buffer, d.drm_config(), d.drm_config_len());
  const now = c.join();
  if (!codec || c.length === 0) return;
  for (const f of frames) {
    try {
      if (!xaac || now !== config) {
        // a new instance each time: what a damaged frame did to the last
        // one doesn't matter
        xaac = new WebAssembly.Instance(codec, {}).exports as unknown as Xaac;
        config = now;
        new Uint8Array(xaac.memory.buffer, xaac.xaac_input(), c.length).set(c);
        if (xaac.xaac_open(c.length) < 0) throw new Error("configuration");
      }
      if (f.good && f.data.length > 0) {
        const n = decode(xaac, f.data);
        if (n < 0) throw new Error("frame");
        const ch = xaac.xaac_channels();
        if (n > 0 && ch > 0) {
          flow.format(xaac.xaac_rate(), ch);
          const v = new Int16Array(xaac.memory.buffer, xaac.xaac_output(), n * ch);
          const pcm = new Float32Array(v.length);
          for (let i = 0; i < v.length; i++) pcm[i] = v[i] / 32768;
          flow.push(pcm);
        }
        continue;
      }
    } catch {
      // libxaac leaves by a trap where it would have jumped out
      xaac = null;
    }
    flow.lost(frame);
  }
}

self.onmessage = (e: MessageEvent) => {
  const m = e.data;
  if ("service" in m) {
    service = m.service;
    flow.clear();
    config = "";
  }
  const d = drm;
  if (!d) return;
  if (m.reset) {
    d.drm_reset();
    flow.clear();
    config = "";
    told = 0;
  }
  if (m.reset || "service" in m) d.drm_service(service ?? 4);
  const iq = m.iq as Float32Array | undefined;
  if (!iq) return;
  const n = iq.length >> 1;
  // allocate first: it may grow the memory, which detaches the old buffer
  const ptr = d.drm_buffer(n);
  new Float32Array(d.memory.buffer, ptr, 2 * n).set(iq.subarray(0, 2 * n));
  const octets = d.drm_push(n);
  told -= n;
  if (octets > 0 || told <= 0) {
    const text = new TextDecoder().decode(new Uint8Array(d.memory.buffer, d.drm_status(), d.drm_status_len()));
    const status = JSON.parse(text) as DrmStatus;
    const a = status.services.find((s) => s.short === status.heard)?.audio;
    if (octets > 0) sound(d, octets, a?.frame ?? 1024);
    if (told <= 0) {
      told = 6000; // 4 times a second
      post({ status, gen: m.gen });
      const cells = new Float32Array(d.memory.buffer, d.drm_cells(), 2 * d.drm_cells_len()).slice();
      const key = `${cells.length} ${cells[0]} ${cells[1]}`;
      if (key !== seen) {
        seen = key;
        post({ cells, gen: m.gen }, [cells.buffer]);
      }
    }
  }
  const audio = flow.pull(n / 24000);
  post({ audio, rate: flow.rate, stereo: flow.channels === 2, gen: m.gen }, [audio.buffer]);
};

(async () => {
  try {
    const { instance } = await WebAssembly.instantiate(await (await fetch("drm.wasm")).arrayBuffer(), {});
    try {
      const r = await fetch("xaac.wasm");
      if (r.ok) codec = await WebAssembly.compile(await r.arrayBuffer());
    } catch {
      // no sound, but the station's name and texts
    }
    drm = instance.exports as unknown as Drm;
    drm.drm_service(service ?? 4);
    post({ ready: true, sound: codec !== null });
  } catch (err) {
    post({ error: `DRM decoder didn't load: ${err}` });
  }
})();
