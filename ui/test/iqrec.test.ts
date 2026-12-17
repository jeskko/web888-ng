// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { IqRecorder, isoTime, recName } from "../src/iqrec.ts";

const frame = (frame: number, n: number, v = 0.5, centre = 7_080_000, time?: number) => ({
  frame,
  centre,
  rate: 60_000,
  time,
  iq: new Float32Array(2 * n).fill(v),
});

test("lost samples become zeros, other bins are ignored", () => {
  const r = new IqRecorder(0, 10);
  assert.ok(r.push(frame(1000, 4)));
  assert.ok(r.push(frame(1004, 4)));
  assert.ok(r.push(frame(1010, 2, -0.25))); // 2 lost
  assert.equal(r.push(frame(1012, 4, 0.5, 7_110_000)), false);
  assert.equal(r.samples, 12);
  assert.equal(r.lost, 2);
  const p = r.pcm16();
  assert.equal(p.length, 24);
  const top = Math.round(32767 * 0.891);
  assert.equal(p[0], top);
  assert.deepEqual([...p.slice(16, 20)], [0, 0, 0, 0]);
  assert.equal(p[20], -Math.round(top / 2));
});

test("stops at its length", () => {
  const r = new IqRecorder(0, 0.0001); // 6 samples at 60 kS/s
  r.push(frame(0, 4));
  r.push(frame(4, 4));
  assert.ok(r.full);
  assert.equal(r.samples, 6);
  r.push(frame(8, 4));
  assert.equal(r.samples, 6);
});

test("file names and the WAV header", () => {
  const start = Date.UTC(2026, 10, 16, 4, 12, 30);
  assert.equal(recName(start, 7_080_000, 60_000, "cs16"), "2026-11-16_041230_7080k_60k_web888.cs16");
  assert.equal(recName(start, 7_085_500, 60_000, "wav"), "2026-11-16_041230_7085.5k_60k_web888.wav");
  const r = new IqRecorder(start, 10);
  r.push(frame(0, 3));
  const raw = r.file("cs16");
  assert.equal(raw.bytes.length, 12);
  const w = r.file("wav");
  assert.equal(w.bytes.length, 44 + 12);
  const v = new DataView(w.bytes.buffer, w.bytes.byteOffset);
  assert.equal(String.fromCharCode(...w.bytes.slice(0, 4)), "RIFF");
  assert.equal(v.getUint16(22, true), 2);
  assert.equal(v.getUint32(24, true), 60_000);
  assert.equal(v.getUint32(40, true), 12);
  assert.deepEqual([...w.bytes.slice(44)], [...raw.bytes]);
});

/** The tar's members: name, size, data offset; checks each header's checksum. */
function untar(b: Uint8Array): { name: string; size: number; at: number; mtime: number }[] {
  const out = [];
  for (let o = 0; o + 512 <= b.length && b[o] !== 0; ) {
    const h = b.slice(o, o + 512);
    const txt = (a: number, n: number) => String.fromCharCode(...h.slice(a, a + n)).replace(/\0.*$/s, "");
    const sum = h.reduce((s, v, i) => s + (i >= 148 && i < 156 ? 32 : v), 0);
    assert.equal(parseInt(txt(148, 8), 8), sum);
    assert.equal(txt(257, 6), "ustar");
    const size = parseInt(txt(124, 12), 8);
    out.push({ name: txt(0, 100), size, at: o + 512, mtime: parseInt(txt(136, 12), 8) });
    o += 512 + Math.ceil(size / 512) * 512;
  }
  return out;
}

test("SigMF: captures with antenna times, the clock, a tar of meta and data", () => {
  const t0 = Date.UTC(2026, 11, 14, 14, 8, 3) / 1000 + 0.25;
  const r = new IqRecorder(Date.UTC(2026, 11, 14, 14, 8, 0), 10);
  r.push(frame(0, 600, 0.5, 6_960_000, t0));
  r.push(frame(600, 600, 0.5, 6_960_000, t0 + 0.01 + 1e-6)); // on time (within 2 ms)
  r.push(frame(1500, 600, 0.5, 6_960_000, t0 + 0.025)); // 300 lost: a new capture
  r.push(frame(2100, 600, 0.5, 6_960_000, t0 + 1)); // a jump in time
  assert.deepEqual(
    r.captures.map((c) => c.sample),
    [0, 1500, 2100],
  );
  const { bytes, name } = r.file("sigmf", { source: "gps", uncertainty: 1e-6, adc_ppm: 0.5 }, "web888d (fpga, test)");
  assert.equal(name, "2026-12-14_140803_6960k_60k_web888.sigmf");
  const base = name.replace(/\.sigmf$/, "");
  const m = untar(bytes);
  assert.deepEqual(
    m.map((x) => x.name),
    [`${base}/${base}.sigmf-meta`, `${base}/${base}.sigmf-data`],
  );
  assert.equal(m[1].size, 2700 * 4);
  assert.equal(m[0].mtime, Math.floor(t0));
  assert.deepEqual([...bytes.slice(m[1].at, m[1].at + m[1].size)], [...r.file("cs16").bytes]);
  const meta = JSON.parse(new TextDecoder().decode(bytes.slice(m[0].at, m[0].at + m[0].size)));
  assert.equal(meta.global["core:datatype"], "ci16_le");
  assert.equal(meta.global["core:sample_rate"], 60_000);
  assert.equal(meta.global["core:hw"], "web888d (fpga, test)");
  assert.deepEqual(meta.global["web888:timebase"], { source: "gps", uncertainty: 1e-6, adc_ppm: 0.5 });
  assert.ok(Math.abs(meta.global["web888:scale"] * 32767 * 0.891 - 0.5) < 1e-6);
  assert.equal(meta.captures.length, 3);
  assert.equal(meta.captures[0]["core:datetime"], "2026-12-14T14:08:03.250000Z");
  assert.equal(meta.captures[1]["core:datetime"], "2026-12-14T14:08:03.275000Z");
  assert.equal(meta.captures[2]["core:sample_start"], 2100);
  assert.equal(meta.captures[0]["web888:nominal_frequency"], 6_960_000);
  assert.ok(Math.abs(meta.captures[0]["core:frequency"] - 6_960_003.48) < 1e-6);
  assert.equal(bytes.length % 512, 0);
});

test("SigMF without the server's times: one capture, no datetime, the page's clock in the name", () => {
  const r = new IqRecorder(Date.UTC(2026, 11, 14, 14, 8, 7, 900), 10);
  r.push(frame(0, 10));
  r.push(frame(10, 10));
  const meta = r.sigmfMeta(null, "x") as { global: Record<string, unknown>; captures: Record<string, unknown>[] };
  assert.deepEqual(meta.captures, [{ "core:sample_start": 0, "core:frequency": 7_080_000 }]);
  assert.equal(meta.global["web888:timebase"], undefined);
  assert.equal(r.file("sigmf").name, "2026-12-14_140807_7080k_60k_web888.sigmf");
});

test("isoTime to the microsecond", () => {
  assert.equal(isoTime(1797526350.7812345), "2026-12-17T16:52:30.781235Z");
  assert.equal(isoTime(1797526350.9999999), "2026-12-17T16:52:31.000000Z");
});
