// SPDX-License-Identifier: GPL-3.0-or-later
// packet stations in the page: start audio, turn Packet on, pick a channel
// from its list (kHz), print the stations every 15 s; saves packet.png
// in OUT.
//   CHROME=... node packet.mjs URL [KHZ] [SECONDS]
import { launch, q, sleep, decoder, lit } from "./lib.mjs";
const [url, dial = "14103.3", secs = "60"] = process.argv.slice(2);
const out = process.env.OUT ?? ".";
const p = await launch({ width: Number(process.env.W ?? 1400), height: Number(process.env.H ?? 900), autoplay: true });
await p.goto(url);
await sleep(3000);
await p.ev(`${q(".start")}?.click()`);
await sleep(1500);
await decoder(p, "Packet");
await p.ev(`(() => { const s = ${q(".packet select")}; s.value = ${lit(dial)}; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
const t0 = Date.now();
while (Date.now() - t0 < Number(secs) * 1000) {
  await sleep(15000);
  console.log(`--- ${Math.round((Date.now() - t0) / 1000)} s, listed ${await p.ev(`${q(".packet .spots-bar .num")}?.textContent`)}`);
  console.log(await p.ev(`[...document.querySelectorAll('.packet .hfdl-msg')].slice(0, 8).map((d) => d.innerText.replace(/\\n/g, '\\n  ')).join('\\n')`));
}
console.log("freq:", await p.ev(`${q(".freq")}.textContent`), "mode:", await p.ev(`${q("header button.on")}?.textContent`));
await p.shot(`${out}/packet.png`);
p.close();
