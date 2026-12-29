// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { applyHfdl, hfdlSymbols, type HfdlRun } from "../src/hfdl.ts";
import { EXTENT, EYE, eyeLines, hfdlPhases, ideal, place, SymWanted } from "../src/symbols.ts";

test("symbols are asked for one signal at a time, a few times a second", () => {
  const w = new SymWanted();
  assert.equal(w.due(1000), null);
  w.want(7);
  assert.equal(w.due(1000), 7);
  assert.equal(w.due(1100), null);
  assert.equal(w.due(1250), 7);
  // another one: at once
  w.want(8);
  assert.equal(w.due(1260), 8);
  w.want(null);
  assert.equal(w.due(9000), null);
});

test("points on the plot", () => {
  assert.deepEqual(place(0, 0, 200, 100), [100, 50]);
  assert.deepEqual(place(EXTENT, EXTENT, 200, 100), [200, 0]);
  // outside: at the edge
  assert.deepEqual(place(-9, -9, 200, 100), [0, 100]);
});

test("the eye's traces, a partial one left out", () => {
  const d = new Float32Array(2 * EYE + 3).fill(0);
  const mid = (EYE - 1) / 2;
  // decided at 3 and -1: 2 on average, 1.5 and -0.5 on the plot
  d[mid] = 3;
  d[EYE + mid] = -1;
  const l = eyeLines(d, 240, 100);
  assert.equal(l.length, 2);
  assert.equal(l[0].length, EYE);
  assert.deepEqual(l[0][mid], [120, 12.5]);
  assert.deepEqual(l[1][mid], [120, 62.5]);
  assert.deepEqual(l[1][0], [0, 50]);
  assert.deepEqual(eyeLines(new Float32Array(EYE), 240, 100)[0][mid], [120, 50]);
  assert.equal(l[1][EYE - 1][0], 240);
});

test("a clean signal's phases", () => {
  assert.deepEqual(ideal(2), [0, Math.PI]);
  assert.equal(ideal(8).length, 8);
  assert.deepEqual([300, 600, 1200, 1800].map(hfdlPhases), [2, 2, 4, 8]);
});

test("HFDL: the last burst's constellation, not kept with the messages", () => {
  const e = { t: 1, freq: 0, snr: 12, bps: 1800, slot: 1, errors: 0, dir: "down" as const, items: [] };
  const run = { ev: [{ ...e, pts: [100, 0] }, { ...e, dir: "", pts: [-50, 87] }], bursts: 2, decoded: 1, now: 2 } as unknown as HfdlRun;
  const s = hfdlSymbols(run)!;
  assert.deepEqual([...s.points].map((v) => Math.round(v * 100)), [-50, 87]);
  assert.equal(s.decoded, false);
  assert.equal(hfdlSymbols({ ...run, ev: [] }), null);
  assert.ok(applyHfdl([], run, 100, 8942000).every((m) => !("pts" in m)));
});
