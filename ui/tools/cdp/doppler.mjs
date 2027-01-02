// SPDX-License-Identifier: GPL-3.0-or-later
// The Doppler panel: start audio, tune in AM, turn it on, print what it
// reads every 15 s, then the other spans and a slower speed; saves
// doppler-{50,20,5}.png and doppler-slow.png in OUT.
//   CHROME=... node doppler.mjs URL KHZ [SECONDS]   (W, H, DPR)
import { launch, q, sleep, decoder, lit } from "./lib.mjs";
const [url, khz = "15310", secs = "60"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), dpr: Number(process.env.DPR ?? 1), autoplay: true });
await p.goto(`${url}#f=${khz}&m=am`);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "Doppler");
const read = () => p.ev(`[...document.querySelectorAll('.doppler p')].slice(0, -1).map((d) => d.innerText).join(' | ')`);
const pick = (n, v) => p.ev(`(() => { const s = document.querySelectorAll('.doppler select')[${n}]; s.value = ${lit(v)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
const t0 = Date.now();
while (Date.now() - t0 < Number(secs) * 1000) {
  await sleep(15000);
  console.log(`${Math.round((Date.now() - t0) / 1000)} s:`, await read());
}
await p.shot(`${out}/doppler-50.png`);
for (const [i, half] of [[1, 20], [2, 5]]) {
  await pick(0, String(i));
  await sleep(2500);
  await p.shot(`${out}/doppler-${half}.png`);
}
await pick(0, "0");
await pick(1, "5");
await sleep(1500);
await p.shot(`${out}/doppler-slow.png`);
console.log("freq:", await p.ev(`${q(".freq")}.textContent`), "errors:", JSON.stringify(p.errors ?? []));
p.close();
