// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { DrmFlow, drmCountry, drmFrames, drmLanguage, drmName, drmPart, type DrmService } from "../src/drm.ts";

const service = (o: Partial<DrmService>): DrmService => ({ short: 0, id: 0x1001, label: "", language: 0, code: "", country: "", text: "", closed: false, ...o });

test("names", () => {
  assert.equal(drmName(service({ label: "CNR-1 " })), "CNR-1");
  assert.equal(drmName(service({})), "001001");
  assert.equal(drmLanguage(service({ language: 6 }), "en"), "French");
  assert.equal(drmLanguage(service({ language: 15, code: "fi" }), "en"), "Finnish");
  assert.equal(drmLanguage(service({ language: 0 }), "en"), "");
  assert.equal(drmCountry(service({ country: "fr" }), "en"), "France");
  assert.equal(drmCountry(service({ country: "--" }), "en"), "");
});

test("the part that came through", () => {
  assert.equal(drmPart([10, 5], [20, 10]), 0.5);
  assert.equal(drmPart([10, 5], [10, 5]), null);
});

test("frames are taken apart", () => {
  const b = new Uint8Array([2, 0, 0, 128, 7, 8, 0, 0, 0, 0, 1, 0, 0, 128, 9]);
  const f = drmFrames(b);
  assert.deepEqual(
    f.map((x) => [x.good, ...x.data]),
    [[true, 7, 8], [false], [true, 9]],
  );
});

test("lumps come out even", () => {
  const f = new DrmFlow();
  f.format(12000, 1);
  let sent = 0;
  const heard: number[] = [];
  // 400 ms at a time in, 21.3 ms at a time out
  for (let t = 0, due = 0; t < 20; t += 512 / 24000) {
    for (; due <= t; due += 0.4) {
      f.push(Float32Array.from({ length: 4800 }, () => ++sent));
    }
    heard.push(...f.pull(512 / 24000));
  }
  assert.ok(Math.abs(heard.length - 20 * 12000) < 300);
  const start = heard.findIndex((v) => v > 0);
  assert.ok(start < 12000);
  // without a hole or a repeat (the first are faded in)
  for (let i = start + 200; i < heard.length; i++) assert.equal(heard[i], heard[i - 1] + 1);
});

test("a lost frame leaves its time, without a click", () => {
  const f = new DrmFlow();
  f.format(12000, 2);
  f.push(new Float32Array(2 * 12000).fill(0.5));
  f.lost(960);
  f.push(new Float32Array(2 * 960).fill(0.5));
  const x = f.pull(14000 / 12000);
  assert.equal(x.length, 28000);
  for (let i = 2; i < 2 * (12000 + 1920); i++) assert.ok(Math.abs(x[i] - x[i - 2]) < 0.01);
  assert.equal(x[2 * 12500], 0);
  assert.equal(x[2 * 13500], 0.5);
});

test("too much is dropped, a format starts anew", () => {
  const f = new DrmFlow();
  f.push(new Float32Array(5 * 12000));
  f.pull(0.02);
  assert.ok(f.seconds <= DrmFlow.MOST);
  f.format(32000, 1);
  assert.equal(f.seconds, 0);
});
