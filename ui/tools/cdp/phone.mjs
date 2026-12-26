// SPDX-License-Identifier: GPL-3.0-or-later
// The phone layout at 390 x 844 (or W H, touch events): the dock, every
// sheet of the menu (its height, how much of the waterfall it leaves,
// whether anything is cut at the side), a tap on the waterfall while one
// is open, each decoder's panel, two panels' tabs, the grip dragged and
// tapped, the map (a tap shows a station, a second one tunes there), and
// the phone held sideways. Saves pictures in OUT.
//   CHROME=... [LANG_=fi] node phone.mjs URL OUT [W H]
import { launch, sleep, lit } from "./lib.mjs";
const [url, out, W = "390", H = "844"] = process.argv.slice(2);
const p = await launch({ width: +W, height: +H, autoplay: true });
const size = (width, height) => p.cdp("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: true, screenOrientation: width > height ? { type: "landscapePrimary", angle: 90 } : { type: "portraitPrimary", angle: 0 } });
await size(+W, +H);
await p.cdp("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
if (process.env.LANG_) await p.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `localStorage.setItem("web888.lang", ${JSON.stringify(process.env.LANG_)})` });
await p.goto(url + "?ui=mobile");
await sleep(4500);
const click = (sel) => p.ev(`(() => { const b = document.querySelector(${lit(sel)}); b?.click(); return !!b; })()`);
const rect = (sel) => p.ev(`(() => { const r = document.querySelector(${lit(sel)})?.getBoundingClientRect(); return r && [r.left, r.top, r.width, r.height].map(Math.round); })()`);
/** Elements wider than their box or cut by the screen's side, and text cut in a button. */
const cut = (sel) => p.ev(`(() => { const b = document.querySelector(${lit(sel)}); if (!b) return "none there"; const w = innerWidth; return [...b.querySelectorAll("*")].filter((e) => { const r = e.getBoundingClientRect(); return r.width && (r.right > w + 1 || r.left < -1 || (e.tagName === "BUTTON" && e.scrollWidth > e.clientWidth + 1)); }).map((e) => (e.textContent || e.className).slice(0, 24)).slice(0, 6).join(" | ") || "nothing cut"; })()`);
const touch = async (type, x, y) => p.cdp("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y }] });
const tap = async (x, y) => { await touch("touchStart", x, y); await touch("touchEnd"); await sleep(250); };
const dial = () => p.ev("document.querySelector('.m-freq').textContent");
await click(".overlay .start");
await sleep(1500);
console.log("dock:", await rect(".m-dock"), await cut(".m-dock"), "view:", await rect(".m-view"));
await p.shot(`${out}/main.png`);

const more = ".m-dock .last button:last-child", decoders = ".m-dock .last .wide";
await click(more);
await sleep(500);
const menu = await p.ev("[...document.querySelectorAll('.m-menu button')].map((b) => b.textContent)");
console.log("menu:", await rect(".m-sheet"), menu.join(", "), "·", await cut(".m-sheet"));
await p.shot(`${out}/menu.png`);
await click(".m-sheet-head button:last-child");
for (let i = 0; i < menu.length; i++) {
  await click(more);
  await sleep(200);
  await click(`.m-menu button:nth-child(${i + 1})`);
  await sleep(600);
  if (!(await rect(".m-sheet"))) continue; // a panel or a dialog: below
  const body = await p.ev("(() => { const b = document.querySelector('.m-sheet-body'); return [b.scrollHeight, b.clientHeight]; })()");
  console.log(`  ${menu[i]}:`, await rect(".m-sheet"), "content/shown", body.join("/"), "·", await cut(".m-sheet"));
  await p.shot(`${out}/sheet-${i + 1}.png`);
  if (i === 1) {
    const f = await dial();
    await tap(W * 0.3, 200);
    console.log("  a tap on the view with a sheet open:", f, "->", await dial(), "still open:", !!(await rect(".m-sheet.low")));
  }
  await click(".m-sheet-head button:last-child");
}
for (let i = 0; i < 3; i++) await click(".prop-box .info-x");
// the panels the menu opened: off again
while (await rect(".m-panel")) { await click(".m-panel .close"); await sleep(200); }

await click(decoders);
await sleep(400);
const names = await p.ev("[...document.querySelectorAll('.m-list [data-dec]')].map((b) => b.dataset.dec)");
console.log("decoders:", await rect(".m-sheet"), names.join(", "), "·", await cut(".m-sheet"));
await p.shot(`${out}/decoders.png`);
await click(".m-sheet-head button:last-child");
for (const n of names) {
  await click(decoders);
  await sleep(200);
  await click(`.m-list [data-dec="${n}"]`);
  await sleep(1200);
  console.log(`  ${n}:`, await rect(".m-panel"), "bar", (await rect(".m-panel .spots-bar"))?.[3], "view", (await rect(".m-view"))?.[3], "·", await cut(".m-panel"));
  await p.shot(`${out}/dec-${n.replace(/\W/g, "")}.png`);
  await click(".m-panel .close");
  await sleep(200);
}
console.log("all closed:", !(await rect(".m-panel")), "view:", await rect(".m-view"));

// two at once: tabs; the grip
for (const n of ["CW", "RTTY"]) { await click(decoders); await sleep(200); await click(`.m-list [data-dec="${n}"]`); await sleep(500); }
const tabs = () => p.ev("[...document.querySelectorAll('.m-tabs button')].map((b) => (b.classList.contains('on') ? '*' : '') + b.textContent).join(' ')");
console.log("tabs:", await tabs());
await click(".m-tabs button:first-child");
await sleep(200);
console.log("tabs:", await tabs());
const grip = async () => { const r = await rect(".m-grip"); return [r[0] + r[2] / 2, r[1] + r[3] / 2]; };
let [x, y] = await grip();
await touch("touchStart", x, y);
for (let k = 1; k <= 10; k++) await touch("touchMove", x, y - k * 12);
await touch("touchEnd");
await sleep(400);
console.log("grip dragged up 120:", y, "->", (await grip())[1]);
[x, y] = await grip();
await tap(x, y);
await sleep(300);
console.log("grip tapped:", y, "->", (await grip())[1]);
await tap(...(await grip()));
await sleep(300);
console.log("again:", (await grip())[1]);
await p.shot(`${out}/tabs.png`);
// held sideways, less what the browser's own bars take
const [SW, SH] = [+H, +W - (Number(process.env.BARS) || 70)];
await size(SW, SH);
await sleep(800);
const wf = async () => (await rect(".pane .waterfall"))?.slice(2).join("x");
console.log(`sideways ${SW}x${SH}: waterfall`, await wf(), "panel", await rect(".m-panel"), "wheel", await rect(".m-wheel"), "·", await cut(".m-dock"));
await p.shot(`${out}/side-panel.png`);
while (await rect(".m-panel")) { await click(".m-panel .close"); await sleep(200); }
await sleep(400);
console.log("  alone: waterfall", await wf(), "dock's end", await p.ev("Math.round(document.querySelector('.m-dock').getBoundingClientRect().bottom)"), "its content's", await p.ev("Math.round(document.querySelector('.m-wheel').getBoundingClientRect().bottom)"));
await p.shot(`${out}/side.png`);
const shut = () => click(".m-sheet-head button:last-child");
for (const [name, ...sels] of [["keypad", ".m-freq"], ["bands", ".m-keys .m-row:nth-child(2) button:last-child"], ["decoders", decoders], ["menu", more], ["noise", more, ".m-menu button:nth-child(2)"], ["waterfall", more, ".m-menu button:nth-child(4)"], ["config", more, ".m-menu button:last-child"]]) {
  for (const x of sels) { await click(x); await sleep(300); }
  const b = await p.ev("(() => { const b = document.querySelector('.m-sheet-body'); return [b.scrollHeight, b.clientHeight].join('/'); })()");
  console.log(`  ${name}:`, await rect(".m-sheet"), "content/shown", b, "·", await cut(".m-sheet"));
  await p.shot(`${out}/side-${name}.png`);
  await shut();
  await sleep(200);
}
await size(+W, +H);
await sleep(500);
while (await rect(".m-panel")) { await click(".m-panel .close"); await sleep(200); }

// the map: a tap on a station shows it, a second one tunes there
await click(more);
await sleep(300);
await click(".m-menu button:nth-child(8)");
await sleep(4000);
console.log("map:", await rect(".m-panel"), "canvas", await rect(".m-panel .map canvas"), "·", await cut(".m-panel"));
await p.shot(`${out}/map.png`);
const rc = await rect(".m-panel .map canvas");
let hit = null;
for (let j = 1; rc && j < 12 && !hit; j++)
  for (let i = 1; i < 10 && !hit; i++) {
    await tap(rc[0] + (rc[2] * i) / 10, rc[1] + (rc[3] * j) / 12);
    if (await rect(".map-tip")) hit = [rc[0] + (rc[2] * i) / 10, rc[1] + (rc[3] * j) / 12];
  }
if (hit) {
  console.log("tip:", await p.ev("document.querySelector('.map-tip').innerText.replace(/\\s+/g, ' ')"));
  const f = await dial();
  await tap(...hit);
  await sleep(1000);
  console.log("second tap:", f, "->", await dial());
}
await click(".m-panel .close");
p.close();
