// SPDX-License-Identifier: GPL-3.0-or-later
// FreeDV (RADE V2) decoding in the page: start audio, turn FreeDV on, tune
// (dial Hz), print the panel's state every 5 s and what went to the
// player (rate, s, level); saves freedv.png in OUT, and what was played as
// freedv.f32 (PLAYED=1). TUNE=1 presses the panel's Tune button when it
// has one.
// MODE=lsb for LSB.
//   CHROME=... node freedv.mjs URL [DIAL_HZ] [SECONDS]
import { writeFileSync } from "node:fs";
import { launch, q, sleep, decoder } from "./lib.mjs";
const [url, dial = "14236000", secs = "60"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), autoplay: true });
await p.cdp("Page.addScriptToEvaluateOnNewDocument", {
  source: `window.played = []; { const post = MessagePort.prototype.postMessage; let rate = 0;
    MessagePort.prototype.postMessage = function (m, t) {
      if (m?.rate) rate = m.rate;
      const x = m instanceof Float32Array ? m : m?.left;
      if (x) played.push({ rate, x: x.slice() });
      return post.call(this, m, t);
    }; }`,
});
await p.goto(`${url}#f=${Number(dial) / 1000}&m=${process.env.MODE ?? "usb"}`);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "FreeDV");
const t0 = Date.now();
while (Date.now() - t0 < Number(secs) * 1000) {
  await sleep(5000);
  const heard = await p.ev(`(() => { const r = {}; for (const { rate, x } of played.splice(${process.env.PLAYED ? "played.length" : 0})) { r[rate] ??= [0, 0]; r[rate][0] += x.length / rate; for (const v of x) r[rate][1] += v * v / rate; }
    return Object.entries(r).map(([k, [s, e]]) => k + ' Hz ' + s.toFixed(2) + ' s ' + (10 * Math.log10(e / s + 1e-12)).toFixed(0) + ' dBFS').join(', '); })()`);
  console.log(`${Math.round((Date.now() - t0) / 1000)} s:`, await p.ev(`[...document.querySelectorAll('.freedv .spots-list > p')].map((x) => x.textContent).join(' | ')`), "|", heard, "| underruns", await p.ev(`document.querySelector('.status')?.textContent.match(/([0-9]+) underrun/)?.[1] ?? 'none'`));
  if (process.env.TUNE) await p.ev(`${q(".freedv-now button")}?.click()`);
}
console.log("stations:", await p.ev(`document.querySelector(".freedv-stations")?.innerText ?? "none"`));
console.log("overs:", await p.ev(`[...document.querySelectorAll('.freedv-overs tbody tr')].map((r) => [...r.children].map((c) => c.textContent).join(' ')).join('\\n')`));
console.log("freq:", await p.ev(`${q(".freq")}.textContent`));
if (process.env.PLAYED) {
  const b = await p.ev(`(() => { const a = played.filter((c) => c.rate === 16000).map((c) => c.x); const n = a.reduce((s, x) => s + x.length, 0); const y = new Float32Array(n); let k = 0; for (const x of a) { y.set(x, k); k += x.length; } const u = new Uint8Array(y.buffer); let s = ''; for (let i = 0; i < u.length; i += 32768) s += String.fromCharCode(...u.subarray(i, i + 32768)); return btoa(s); })()`);
  writeFileSync(`${out}/freedv.f32`, Buffer.from(b, "base64"));
}
await p.shot(`${out}/freedv.png`);
p.close();
