// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { Awake, AWAKE_MS, type Lock } from "../src/awake.ts";

/** A browser: its clock, timer and locks. */
function browser() {
  const b = { t: 0, due: null as { at: number; f: () => void } | null, asked: 0, refuse: false, locks: [] as { free: boolean; taken: () => void }[] };
  const a = new Awake(
    async () => {
      b.asked++;
      if (b.refuse) throw new Error("refused");
      let gone = () => {};
      const l = { free: false, taken: () => { l.free = true; gone(); } };
      b.locks.push(l);
      return { release: async () => l.taken(), addEventListener: (_: string, f: () => void) => (gone = f) } as Lock;
    },
    () => b.t,
    (f, ms) => (b.due = { at: b.t + ms, f }),
    () => (b.due = null),
  );
  const wait = async (ms: number) => {
    const end = b.t + ms;
    while (b.due && b.due.at <= end) {
      const d = b.due;
      b.due = null;
      b.t = d.at;
      d.f();
      await tick();
    }
    b.t = end;
  };
  return { b, a, wait };
}
const tick = () => new Promise((r) => setImmediate(r));

test("30 minutes from the last touch", async () => {
  const { b, a, wait } = browser();
  a.set("30", false, true);
  await tick();
  assert.equal(b.asked, 0); // nothing plays
  await wait(2 * AWAKE_MS);
  a.set("30", true, true);
  await tick();
  assert.ok(a.held);
  await wait(AWAKE_MS - 1000);
  a.touch();
  await wait(AWAKE_MS - 1000);
  assert.ok(a.held);
  assert.equal(b.asked, 1);
  await wait(2000);
  assert.ok(!a.held && b.locks[0].free);
  a.touch();
  await tick();
  assert.ok(a.held);
});

test("while playing; paused; off", async () => {
  const { b, a, wait } = browser();
  a.set("play", true, true);
  await tick();
  await wait(10 * AWAKE_MS);
  assert.ok(a.held);
  a.set("play", false, true);
  assert.ok(!a.held && b.locks[0].free);
  a.set("play", true, true);
  await tick();
  assert.ok(a.held);
  a.set("off", true, true);
  assert.ok(!a.held);
  a.touch();
  await tick();
  assert.equal(b.asked, 2);
});

test("another app and back; taken away; refused", async () => {
  const { b, a } = browser();
  a.set("30", true, true);
  await tick();
  b.locks[0].taken(); // the browser frees it when the page is hidden
  a.set("30", true, false);
  await tick();
  assert.equal(b.asked, 1);
  a.set("30", true, true);
  await tick();
  assert.ok(a.held);
  b.locks[1].taken();
  assert.ok(!a.held);
  b.refuse = true;
  a.touch();
  await tick();
  assert.equal(b.asked, 3);
  assert.ok(!a.held); // and not asked again until the next touch
  b.refuse = false;
  a.touch();
  await tick();
  assert.ok(a.held);
});

test("paused before the lock came: given back", async () => {
  const { b, a } = browser();
  a.set("play", true, true);
  a.set("play", false, true);
  await tick();
  assert.ok(!a.held && b.locks[0].free);
});
