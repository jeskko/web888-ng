// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { applyRun } from "../src/cw.ts";
import { applyPsk } from "../src/psk.ts";
import { retire } from "../src/rows.ts";

test("after a retune a new station with an old one's number gets its own row", () => {
  const cw = (id: number, text: string) => ({ ev: [{ id, hz: 700, text, wpm: 20, snr: 10, t: 1 }], act: [{ id, hz: 700, wpm: 20, snr: 10 }], now: 2 });
  let s = applyRun([], cw(1, "CQ DE N0AAA"), 1000, (h) => 7030000 + h);
  s = applyRun(s, { ev: [], act: [], now: 4 }, 1002, (h) => 7030000 + h);
  s = applyRun(retire(s.filter((x) => !x.active)), cw(1, "CQ DE N0BBB"), 1003, (h) => 14030000 + h);
  assert.deepEqual(
    s.map((x) => [x.rf, x.text]),
    [
      [7030700, "CQ DE N0AAA"],
      [14030700, "CQ DE N0BBB"],
    ],
  );
  const psk = (text: string) => ({ ev: [{ k: "lock" as const, id: 1, hz: 700, baud: 31.25 }, { k: "text" as const, id: 1, hz: 700, t: 1, text }], act: [], now: 2 });
  let p = applyPsk([], psk("one"), 1000, (h) => 7040000 + h);
  p = applyPsk(retire(p.filter((x) => !x.active)), psk("two"), 1001, (h) => 14070000 + h);
  assert.deepEqual(p.map((x) => x.text), ["one", "two"]);
});

test("retired numbers are unique over several retunes; 0 stays", () => {
  const a = retire([{ id: 1 }, { id: 2 }, { id: 0 }]);
  const b = retire([...a, { id: 1 }]);
  assert.equal(new Set(b.map((x) => x.id)).size, 4);
  assert.deepEqual(b.slice(0, 3), a);
  assert.equal(a[2].id, 0);
});
