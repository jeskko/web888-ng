// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { absorbed, briefText, dayName, kpLevel, mufNow, mufText, pathNotes, scaleLevel, scaleWord, spaceNotes, type Space } from "../src/space.ts";

const day = (date: string, g: number) => ({ date, r1_pct: 5, r3_pct: 1, s1_pct: 1, g });
const quiet: Space = {
  pending: false,
  scales: { time: "2026-12-26T20:03:00Z", r: 0, s: 0, g: 0, days: [day("2026-12-26", 0), day("2026-12-27", 0), day("2026-12-28", 0)] },
  indices: { sfi: 96, a: 14 },
};
const kp = { time: "2026-12-26T18:00:00", kp: 1.33, max24: 2.33, fetched: 1 };

test("the bar: figures, and a scale only when it is up", () => {
  assert.deepEqual(briefText({ ...quiet, enabled: true, kp_now: kp }), { figures: ["SFI 96", "A 14", "Kp 1.3"], alerts: [] });
  assert.deepEqual(briefText({ pending: true, enabled: true, scales: { ...quiet.scales!, r: 1, g: 2 } }), { figures: [], alerts: ["R1", "G2"] });
});

test("levels and words", () => {
  assert.deepEqual([3.67, 4, 5].map(kpLevel), ["good", "fair", "poor"]);
  assert.deepEqual([0, 1, 3].map(scaleLevel), ["good", "fair", "poor"]);
  assert.equal(scaleWord(0), "none");
  assert.equal(scaleWord(5), "extreme");
  assert.equal(dayName("2026-12-26T21:00:00Z"), "Sat");
});

test("what it means: quiet only when everything is known to be", () => {
  assert.match(spaceNotes(quiet, kp)[0], /^Quiet/);
  assert.deepEqual(spaceNotes(quiet, null), []);
  assert.deepEqual(spaceNotes(quiet, { ...kp, max24: 4.3 }), []);
  assert.deepEqual(spaceNotes({ pending: true }, kp), []);
  const bad = spaceNotes({ ...quiet, scales: { ...quiet.scales!, r: 3, s: 1, days: [day("2026-12-27", 2)] }, bz_nt: { time: "", value: -14.2 } }, kp);
  assert.equal(bad.length, 4);
  assert.match(bad[0], /R3/);
  assert.match(bad[1], /S1/);
  assert.match(bad[2], /Bz -14 nT/);
  assert.match(bad[3], /G2.*Sunday/);
});

test("paths: noted when much, or all of it", () => {
  const s: Space = { ...quiet, aurora_pct: { time: "", here: 3, paths: [30, 55] }, absorbed_mhz: { time: "", here: 0, paths: [0.2, 14.6] } };
  assert.deepEqual(pathNotes(s, 0), []);
  assert.deepEqual(pathNotes(s, 0, true), ["aurora 30 %"]);
  assert.deepEqual(pathNotes(s, 1), ["aurora 55 %", "absorbed < 15 MHz"]);
  assert.deepEqual(pathNotes(null, 0, true), []);
  assert.deepEqual([7.1, 14.1, 18.1].map((f) => absorbed(s, 1, f)), [true, true, false]);
  assert.equal(absorbed(s, 0, 0.1), false);
});

test("the highest frequency now: measured, or a limit below the forecast", () => {
  const m = (mhz: number, whole: boolean, usual_pct = 100) => ({ mhz, whole, usual_pct });
  const s: Space = { ...quiet, muf: { time: "", paths: [m(9.1, true), m(8, false), m(22.3, false), null] } };
  assert.equal(mufText(mufNow(s, 0, 8)!), "9.1");
  assert.equal(mufText(mufNow(s, 1, 12.5)!), "≤8.0");
  assert.equal(mufNow(s, 2, 12.5), null);
  assert.equal(mufNow(s, 1, null), null);
  assert.equal(mufNow(s, 3, 12.5), null);
  assert.equal(mufNow(null, 0, 12.5), null);
  const notes = spaceNotes(quiet, kp, ["Europe", "Asia"]);
  assert.equal(notes.length, 1);
  assert.match(notes[0], /thinner than usual on the way from Europe, Asia/);
});
