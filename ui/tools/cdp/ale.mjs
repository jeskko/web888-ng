// SPDX-License-Identifier: GPL-3.0-or-later
// 2G ALE decoding in the page: start audio, turn ALE on, pick a channel
// from its list (kHz), print the transmissions every 15 s; saves ale.png
// in OUT.
//   CHROME=... node ale.mjs URL [KHZ] [SECONDS]
import { launch, q, sleep, decoder, lit } from "./lib.mjs";
const [url, dial = "7102", secs = "60"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), autoplay: true });
await p.goto(url);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "ALE");
await p.ev(`(() => { const s = ${q(".ale select")}; s.value = ${lit(dial)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
const t0 = Date.now();
while (Date.now() - t0 < Number(secs) * 1000) {
  await sleep(15000);
  console.log(`--- ${Math.round((Date.now() - t0) / 1000)} s, listed ${await p.ev(`${q(".ale .spots-bar .num")}?.textContent`)}`);
  console.log(await p.ev(`[...document.querySelectorAll('.ale .hfdl-msg')].slice(0, 8).map((d) => d.innerText.replace(/\\n/g, '\\n  ')).join('\\n')`));
}
console.log("freq:", await p.ev(`${q(".freq")}.textContent`), "mode:", await p.ev(`${q("header button.on")}?.textContent`));
await p.shot(`${out}/ale.png`);
p.close();
