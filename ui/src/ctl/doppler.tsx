// SPDX-License-Identifier: GPL-3.0-or-later
// The Doppler panel (src/doppler.ts): the fine spectrum of the carrier in
// the passband against time, newest on top, in the waterfall's palette,
// from the receiver's wide IQ; below it the carrier's frequency and what
// stands beside it. The last hour is kept, so the span and the speed can
// be changed after the fact; retuning starts anew.

import { useEffect, useRef } from "preact/hooks";
import { useSignal } from "@preact/signals";
import { t } from "../i18n.ts";
import { formatKhz } from "../fmt.ts";
import { CarrierFinder, carrierNow, DOP_SPANS, DOP_SPEEDS, dopFloor, dopLine, DopplerStore, dopRows, Narrow, sideKind, sides, type DopLine, type Sides } from "../doppler.ts";
import { colormap } from "../view/colormap.ts";
import { dopOn, load, palette, save, setDop, st, tapIq, wideAgain, wideAvail } from "../state.ts";

const AXIS_PX = 14;
/** The colours reach from just under the noise to this far over it (dB). */
const DB_LO = -3;
const DB_HI = 42;

/** What is measured, twice a second at most. */
interface Now {
  hz: number;
  off: number;
  sides: Sides | null;
}

/** i18n: what stands beside the carrier */
function sidesText(s: Sides): string {
  const kind = sideKind(s);
  if (kind === "quiet") return t("nothing beside it");
  const db = (v: number) => `${v >= 0 ? "+" : "−"}${Math.abs(v).toFixed(0)}`;
  // i18n: levels of the two sides of the carrier (5-40 Hz above and below it), dB over the noise
  const lv = t("above {up} dB, below {down} dB", { up: db(s.up), down: db(s.down) });
  const what = {
    // i18n: the two sides mirror each other: the programme's sound, not a Doppler shift
    sound: t("sound (both sides alike)"),
    // i18n: the two sides differ: reflections off something that moves, or another signal
    scatter: t("not sound: scatter, or another signal"),
    mixed: t("sound and something else"),
  }[kind];
  return `${lv}: ${what}`;
}

export function DopplerPanel() {
  const ref = useRef<HTMLCanvasElement>(null);
  const tip = useRef<HTMLSpanElement>(null);
  const on = dopOn.value && wideAvail.value;
  const span = useSignal(Math.max(0, DOP_SPANS.findIndex((x) => String(x.half) === load("dopSpan"))));
  const every = useSignal<number>(DOP_SPEEDS.find((x) => String(x) === load("dopEvery")) ?? 1);
  const now = useSignal<Now | null>(null);
  const phase = useSignal<"wait" | "look" | "none" | "found">("wait");
  const again = useSignal(0);
  useEffect(() => {
    if (!on) return;
    const c = ref.current!;
    const ctx = c.getContext("2d")!;
    /** The dial the carrier was looked for at (Hz), and the press of Find. */
    let dial = NaN;
    let press = -1;
    let finder: CarrierFinder | null = null;
    let narrow: Narrow | null = null;
    let store: DopplerStore | null = null;
    let carrier = 0;
    let bin = NaN;
    let nextFrame = -1;
    let owed = 0; // the part of a narrow sample lost in gaps
    /** The lines as pixels, newest at `head`; `done`: lines made so far. */
    let ring: ImageData | null = null;
    let head = 0;
    let done = 0;
    let drawn = "";
    let floor = NaN;
    let last: DopLine | null = null;
    let dpr = 1;
    let measured = 0;
    let came = performance.now();

    const restart = () => {
      finder = null;
      narrow = null;
      store = null;
      now.value = null;
      phase.value = "look";
      drawn = "";
    };
    const stop = tapIq((f) => {
      const s = st.value;
      if (!s) return;
      came = performance.now();
      if (phase.value === "wait") phase.value = "look";
      // a small step or another mode keeps what is there, while the
      // carrier is still in the passband
      const kept = store !== null && Math.abs(s.hz - dial) <= 100 && carrier >= s.hz + s.lo && carrier <= s.hz + s.hi;
      if (again.value !== press || (!kept && (store !== null || s.hz !== dial))) {
        press = again.value;
        dial = s.hz;
        restart();
      }
      if (!store) {
        if (!finder || bin !== f.centre) {
          bin = f.centre;
          const half = 0.35 * f.rate; // a bin is clean to there
          const lo = Math.max(-half, s.hz + s.lo - f.centre);
          const hi = Math.min(half, s.hz + s.hi - f.centre);
          if (hi <= lo) return; // the bin around this dial hasn't come yet
          finder = new CarrierFinder(lo, hi);
        }
        const at = finder.push(f.iq, f.rate);
        if (at === undefined) return;
        phase.value = at === null ? "none" : "found";
        if (at === null) return; // it goes on looking
        carrier = f.centre + at;
        narrow = new Narrow(at, f.rate);
        store = new DopplerStore(narrow.rate);
        nextFrame = f.frame + f.iq.length / 2;
        return;
      }
      if (bin !== f.centre) {
        // another bin (the stream is shared): the carrier is in it or not
        bin = f.centre;
        narrow = new Narrow(carrier - f.centre, f.rate);
      }
      const lost = f.frame - nextFrame;
      if (lost > 0 && lost < 3600 * f.rate) {
        owed += lost / (f.rate / store.rate);
        store.skip(Math.floor(owed));
        owed -= Math.floor(owed);
      }
      nextFrame = f.frame + f.iq.length / 2;
      store.push(narrow!.push(f.iq));
    });

    const size = () => {
      dpr = window.devicePixelRatio || 1;
      c.width = Math.round(c.clientWidth * dpr);
      c.height = Math.round(c.clientHeight * dpr);
      const rows = Math.max(1, Math.floor((c.height - AXIS_PX * dpr) / dpr));
      ring = c.width ? ctx.createImageData(c.width, rows) : null;
      drawn = "";
    };
    size();
    const ro = new ResizeObserver(size);
    ro.observe(c);

    const take = (l: DopLine) => {
      last = l;
      const f = dopFloor(l);
      if (f < -150) return blank(); // a gap
      floor = Number.isNaN(floor) ? f : floor + 0.05 * (f - floor);
      head = (head + ring!.height - 1) % ring!.height;
      const w = ring!.width;
      const lut = colormap(palette.value);
      const o = head * w * 4;
      const n = l.db.length;
      for (let px = 0; px < w; px++) {
        // the strongest of the points under a pixel: a thin line stays
        const a = Math.floor((px / w) * n);
        const b = Math.max(a + 1, Math.floor(((px + 1) / w) * n));
        let v = l.db[a];
        for (let k = a + 1; k < b && k < n; k++) if (l.db[k] > v) v = l.db[k];
        const i = 4 * Math.max(0, Math.min(255, Math.round(((v - floor - DB_LO) / (DB_HI - DB_LO)) * 255)));
        ring!.data.set([lut[i], lut[i + 1], lut[i + 2], 255], o + 4 * px);
      }
    };
    const blank = () => {
      head = (head + ring!.height - 1) % ring!.height;
      const w = ring!.width;
      for (let i = head * w; i < (head + 1) * w; i++) ring!.data.set([0, 0, 0, 255], 4 * i);
    };
    const draw = () => {
      const w = c.width;
      const ah = AXIS_PX * dpr;
      const half = DOP_SPANS[span.value].half;
      const rows = ring!.height;
      // a line is a CSS pixel high
      const im = new ImageData(w, rows);
      im.data.set(ring!.data.subarray(head * w * 4), 0);
      im.data.set(ring!.data.subarray(0, head * w * 4), (rows - head) * w * 4);
      ctx.putImageData(im, 0, ah);
      if (dpr !== 1) {
        ctx.imageSmoothingEnabled = false;
        ctx.drawImage(c, 0, ah, w, rows, 0, ah, w, Math.round(rows * dpr));
      }
      ctx.fillStyle = "#121722";
      ctx.fillRect(0, 0, w, ah);
      ctx.fillStyle = "#aab4c5";
      ctx.font = `${9 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "middle";
      ctx.textAlign = "center";
      const step = half / 5;
      for (let i = -4; i <= 4; i++) {
        const x = Math.round((w * (i + 5)) / 10) + 0.5;
        ctx.fillRect(x, ah - 3 * dpr, dpr, 3 * dpr);
        ctx.fillText(i ? `${i > 0 ? "+" : "−"}${Math.abs(i * step)}` : "0 Hz", x, ah / 2 - dpr);
      }
      // the time scale, down the left side
      ctx.textAlign = "start";
      const sec = every.value;
      const px = 50;
      for (let y = px; y < rows; y += px) {
        const s = y * sec;
        const label = s < 60 ? `${s} s` : `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
        const yy = ah + y * dpr;
        ctx.fillStyle = "rgba(11, 14, 22, 0.6)";
        ctx.fillRect(0, yy - 6 * dpr, ctx.measureText(label).width + 10 * dpr, 12 * dpr);
        ctx.fillStyle = "#aab4c5";
        ctx.fillRect(0, yy, 5 * dpr, dpr);
        ctx.fillText(label, 7 * dpr, yy);
      }
    };
    let raf = 0;
    const frame = (ms: number) => {
      raf = requestAnimationFrame(frame);
      if (!ring) return;
      if (performance.now() - came > 15_000) {
        // refused, or taken away: perhaps one is free by now
        came = performance.now();
        if (!store) phase.value = "wait";
        if (st.value) wideAgain();
      }
      const want = `${span.value}|${every.value}|${palette.value}|${store ? 1 : 0}`;
      if (want !== drawn) {
        drawn = want;
        ring.data.fill(0);
        for (let i = 3; i < ring.data.length; i += 4) ring.data[i] = 255;
        head = 0;
        floor = NaN;
        last = null;
        done = store ? Math.max(0, dopRows(store, every.value) - ring.height) : 0;
        draw();
      }
      if (!store) return;
      const { half, n } = DOP_SPANS[span.value];
      const rows = dopRows(store, every.value);
      if (rows - done > ring.height) done = rows - ring.height;
      if (done < rows) {
        // what is there already comes in over a few frames
        const until = performance.now() + 12;
        while (done < rows && performance.now() < until) {
          const l = dopLine(store, done++, every.value, half, n);
          if (l) take(l);
          else blank();
        }
        draw();
      }
      if (ms - measured > 1000) {
        measured = ms;
        const off = carrierNow(store);
        if (off !== null) now.value = { hz: carrier + off, off, sides: sides(store) };
      }
    };
    raf = requestAnimationFrame(frame);
    const move = (e: PointerEvent) => {
      if (!tip.current) return;
      const r = c.getBoundingClientRect();
      const half = DOP_SPANS[span.value].half;
      const f = ((e.clientX - r.left) / r.width) * 2 * half - half;
      const y = e.clientY - r.top - AXIS_PX;
      const ago = Math.max(0, Math.round(y * every.value));
      const at = Math.floor(ago / 60);
      // i18n: under the pointer in the Doppler panel: hertz from the carrier, how long ago
      tip.current.textContent = t("{hz} Hz, {ago} ago", { hz: `${f >= 0 ? "+" : "−"}${Math.abs(f).toFixed(half > 10 ? 0 : 1)}`, ago: at ? `${at} min ${ago % 60} s` : `${ago} s` });
    };
    c.addEventListener("pointermove", move);
    return () => {
      stop();
      cancelAnimationFrame(raf);
      ro.disconnect();
      c.removeEventListener("pointermove", move);
    };
  }, [on]);
  if (!dopOn.value) return null;
  const v = now.value;
  return (
    <aside class="spots afspec doppler">
      <div class="spots-bar">
        <strong>{t("Doppler")}</strong>
        <select
          value={String(span.value)}
          onChange={(e) => {
            span.value = Number(e.currentTarget.value);
            save("dopSpan", String(DOP_SPANS[span.value].half));
          }}
          title={t("How far to each side of the carrier")}
        >
          {DOP_SPANS.map((x, i) => (
            <option value={String(i)}>±{x.half} Hz</option>
          ))}
        </select>
        <select
          value={String(every.value)}
          onChange={(e) => {
            every.value = Number(e.currentTarget.value);
            save("dopEvery", e.currentTarget.value);
          }}
          title={t("Time a line; the last hour is kept")}
        >
          {DOP_SPEEDS.map((x) => (
            <option value={String(x)}>{t("{n} s a line", { n: x })}</option>
          ))}
        </select>
        <button onClick={() => again.value++} title={t("Look for the carrier again (clears the picture)")}>
          {t("Find")}
        </button>
        <span class="dim num" ref={tip} />
        <button class="close" onClick={() => setDop(false)} title={t("Close")} aria-label={t("Close")}>
          ✕
        </button>
      </div>
      {wideAvail.value ? (
        <>
          <canvas class="afspec-canvas" ref={ref} role="img" aria-label={t("The carrier's fine spectrum against time")} />
          <p class="num dop-now">
            {v
              ? // i18n: off = how far the carrier has moved since it was found
                t("{khz} kHz, moved {off} Hz", { khz: formatKhz(v.hz), off: `${v.off >= 0 ? "+" : "−"}${Math.abs(v.off).toFixed(2)}` })
              : phase.value === "wait"
                ? t("Waiting for the wide IQ… All the receiver's streams may be in use, or another page of yours has one.")
                : phase.value === "look"
                ? t("Looking for a carrier…")
                : phase.value === "none"
                ? t("No carrier in the passband yet. Tune to a broadcaster (AM) or a time station.")
                : t("Carrier found, measuring…")}
          </p>
          {v?.sides && <p class="dim">{sidesText(v.sides)}</p>}
        </>
      ) : (
        <p class="dim">{t("This receiver has no wide IQ, which this needs.")}</p>
      )}
      <p class="dim">
        {t("The strongest carrier in the passband, closely. Moving layers shift it by a fraction of a hertz, aircraft leave slanting lines, and an aurora spreads it over tens of hertz.")}
      </p>
    </aside>
  );
}
