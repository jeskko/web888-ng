// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { Resampler } from "../src/audio/resampler.ts";

const IN = 12000;
const OUT = 48000;

function tone(n: number, f: number, k0: number): Float32Array {
  const x = new Float32Array(n);
  for (let k = 0; k < n; k++) x[k] = Math.sin((2 * Math.PI * f * (k0 + k)) / IN);
  return x;
}

test("buffers to the target before playing", () => {
  const r = new Resampler(IN, OUT, 150);
  const out = new Float32Array(128);
  r.push(tone(240, 1000, 0)); // 20 ms
  assert.equal(r.pull(out), false);
  assert.ok(out.every((v) => v === 0));
  for (let k = 1; k < 8; k++) r.push(tone(240, 1000, 240 * k)); // 160 ms
  assert.equal(r.pull(out), true);
});

test("plays a tone at the right pitch and keeps the fill near the target", () => {
  const r = new Resampler(IN, OUT, 150);
  const out = new Float32Array(128);
  let k0 = 0;
  const played: number[] = [];
  // server sends 20 ms frames as the card consumes 128-sample quanta,
  // the card running 0.2 % fast against the server clock
  let t = 0;
  for (let q = 0; q < 48000 * 20 / 128; q++) {
    t += 128 / (OUT * 1.002);
    while (k0 / IN < t + 0.16) {
      r.push(tone(240, 1000, k0));
      k0 += 240;
    }
    r.pull(out);
    if (q > 48000 * 18 / 128) played.push(...out);
  }
  assert.equal(r.underruns, 0);
  const fill = r.stats().fillMs;
  assert.ok(Math.abs(fill - 150) < 40, `fill ${fill}`);
  // zero crossings over the last 2 s: 1 kHz tone, 2 per cycle
  let zc = 0;
  for (let k = 1; k < played.length; k++) if (played[k - 1] < 0 && played[k] >= 0) zc++;
  const f = zc / (played.length / OUT);
  assert.ok(Math.abs(f - 1000) < 10, `pitch ${f}`);
});

test("underrun plays silence and rebuffers", () => {
  const r = new Resampler(IN, OUT, 50);
  const out = new Float32Array(128);
  r.push(tone(1200, 500, 0)); // 100 ms
  let n = 0;
  while (r.pull(out)) n++;
  assert.ok(n > 30);
  assert.equal(r.underruns, 1);
  assert.equal(r.pull(out), false);
});

test("what a stall left queued is skipped within seconds, without a click", () => {
  const r = new Resampler(IN, OUT, 150);
  const out = new Float32Array(128);
  let k0 = 0;
  const send = (n: number) => {
    r.push(tone(n, 1000, k0));
    k0 += n;
  };
  let last = 0;
  let jump = 0;
  // 20 ms frames in step with the card, ragged by up to 100 ms
  const play = (secs: number) => {
    let due = 0;
    for (let q = 0; q < (OUT * secs) / 128; q++) {
      due += (128 * IN) / OUT;
      while (due >= 1200) {
        send(1200);
        due -= 1200;
      }
      if (r.pull(out)) for (const v of out) (jump = Math.max(jump, Math.abs(v - last))), (last = v);
      else last = 0;
    }
  };
  send(2400);
  play(3);
  assert.ok(r.fillMs() < 300);
  send(IN * 1.5); // the stall's 1.5 s, at once
  assert.ok(r.fillMs() > 1500);
  jump = 0;
  play(4.5);
  assert.ok(r.fillMs() < 300, `fill ${r.fillMs()}`);
  assert.equal(r.underruns, 0);
  // a 1 kHz sine moves at most 0.13 a sample at 48 kHz
  assert.ok(jump < 0.15, `jump ${jump}`);
});
