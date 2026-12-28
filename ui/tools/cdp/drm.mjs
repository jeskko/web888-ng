// SPDX-License-Identifier: GPL-3.0-or-later
// DRM decoding in the page: start audio, turn DRM on, tune (dial Hz), print
// the panel's state every 5 s and what went to the player (rate, s, level);
// saves drm.png in OUT. THEN=HZ,...: presses these in the list of what is on
// the air, for SECONDS each; at the end turns DRM off and prints the mode the receiver is left
// in.
//   CHROME=... node drm.mjs URL [DIAL_HZ] [SECONDS]
import { launch, q, sleep, decoder } from "./lib.mjs";
const [url, dial = "9570000", secs = "30"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), dpr: Number(process.env.DPR ?? 1), autoplay: true });
await p.cdp("Page.addScriptToEvaluateOnNewDocument", {
  source: `window.played = []; { const post = MessagePort.prototype.postMessage; let rate = 0;
    MessagePort.prototype.postMessage = function (m, t) {
      if (m?.rate) rate = m.rate;
      const x = m instanceof Float32Array ? m : m?.left;
      if (x) { let e = 0; for (const v of x) e += v * v; played.push([rate, x.length, e]); }
      return post.call(this, m, t);
    }; }`,
});
await p.goto(`${url}#f=${Number(dial) / 1000}&m=am`);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "DRM");
for (const [i, hz] of [dial, ...(process.env.THEN?.split(",") ?? [])].entries()) {
  if (i > 0) console.log("pressed", await p.ev(`(() => { const b = [...document.querySelectorAll('.drm .freedv-stations button')].find((x) => Number(x.textContent.replace(/\\D/g, '')) === ${Number(hz) / 1000}); b?.click(); return b?.textContent ?? 'nothing'; })()`));
  const t0 = Date.now();
  while (Date.now() - t0 < Number(secs) * 1000) {
    await sleep(5000);
    const heard = await p.ev(`(() => { const r = {}; for (const [rate, n, e] of played.splice(0)) { r[rate] ??= [0, 0]; r[rate][0] += n / rate; r[rate][1] += e / rate; }
      return Object.entries(r).map(([k, [s, e]]) => k + ' Hz ' + s.toFixed(2) + ' s ' + (10 * Math.log10(e / s + 1e-12)).toFixed(0) + ' dBFS').join(', '); })()`);
    console.log(`${Math.round((Date.now() - t0) / 1000)} s:`, await p.ev(`[...document.querySelectorAll('.drm .drm-station, .drm .spots-list > p, .drm dl')].map((x) => x.innerText.replace(/\\s+/g, ' ')).join(' | ')`), "|", heard, "| underruns", await p.ev(`document.querySelector('.status')?.textContent.match(/([0-9]+) underrun/)?.[1] ?? 'none'`));
  }
  await p.shot(`${out}/drm${i || ""}.png`);
}
console.log("stations:", await p.ev(`document.querySelector(".drm .freedv-stations")?.innerText.replace(/\\s+/g, ' ') ?? "none"`));
await p.ev(`${q(".drm .close")}?.click()`);
await sleep(1500);
console.log("left in:", await p.ev(`document.querySelector('button.on[aria-pressed=true]')?.textContent + ' ' + location.hash`));
p.close();
