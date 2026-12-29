// SPDX-License-Identifier: GPL-3.0-or-later
// Spectrum + waterfall pane: canvases, redraw loop, and the pointer
// interactions: wheel zooms around the cursor (a step per notch, or per
// 100 px of trackpad travel), a sideways swipe or drag pans, click tunes,
// shift+wheel steps the dial, a click on a user marker picks that user,
// a click on a spot label tunes to it, two fingers pinch to zoom. Hovering
// shows where a click would tune: the frequency and the passband there.
// Also: the palette, peak hold, UTC time marks down the waterfall's left
// edge, and a snapshot of the pane as a PNG (`paneHooks.saveImage`).

import { LIGHTS } from "../chance.ts";
import { useEffect, useRef } from "preact/hooks";
import { formatKhz, snap, stepTo } from "../fmt.ts";
import { t } from "../i18n.ts";
import { wfSpan } from "../proto.ts";
import { WheelSteps, wheelPx } from "../wheelzoom.ts";
import type { Mode, SkimMark, Spot, UserMark, WfLine } from "../proto.ts";
import { latest, utcTime } from "../spots.ts";
import { bandPlan, dataSaver, followable, freqMarkers, lease, limits, myName, onLine, palette, paneHooks, peakHold, pickMarker, pickSkimmer, pickSpot, pickUser, radio, range, ribbonOn, server, setView, sigLabels, openSig, skimmers, snapOf, spots, st, stepOf, tune, users, wfTimes, whatIs } from "../state.ts";
import { markerColour, markerTitle, ribbon, type FreqMarker, type RibbonPiece } from "../markers.ts";
import { CLASS_INFO } from "../sigid.ts";
import { classColour, type SkimShown } from "../sigskim.ts";
import { AutoRange, pick, usable } from "./range.ts";
import { MARK_PX, modeColour, noiseFloor, SCALE_PX, SKIM_PX, Spectrum } from "./spectrum.ts";
import { Waterfall } from "./waterfall.ts";
import { timeTicks } from "./wfticks.ts";

/** Auto colour range: follows the noise floor of recent lines, damped. */
const auto = new AutoRange();
let autoN = 0;

function trackRange(l: WfLine): void {
  auto.push(noiseFloor(l), performance.now(), { f0: l.f0, df: l.df, n: l.levels.length });
  // the sliders don't need 20 updates a second
  const r = auto.range;
  if (++autoN % 10 === 0 && range.value.auto && usable(r) && (Math.round(r.min) !== range.value.min || Math.round(r.max) !== range.value.max)) {
    range.value = { min: Math.round(r.min), max: Math.round(r.max), auto: true };
  }
}

/** A signal label's tooltip: what it is, how sure, what a click does. */
function sigTitle(g: SkimShown): string {
  const info = CLASS_INFO[g.cls];
  const what = g.alt ? t("{a} or {b}?", { a: t(info.label), b: t(CLASS_INFO[g.alt].label) }) : t(info.label);
  const act = info.opens === "ssb" || info.opens === "am" ? t("click to tune to it") : info.opens ? t("click to open its decoder") : t("click for a closer look");
  return t("{what} ({p} %), {khz} kHz, {width} Hz wide, {db} dB: {hint}; {act}", {
    what,
    p: Math.round(100 * g.p),
    khz: formatKhz(Math.round(g.rf)),
    width: Math.round(g.rfHi - g.rfLo),
    db: g.db.toFixed(0),
    hint: t(info.hint),
    act,
  });
}

function currentRange(): { min: number; max: number } {
  const r = range.value;
  // whatever is wrong with one, the others still draw
  return r.auto ? pick(auto.range, r) : pick(r, auto.range);
}

export function Pane() {
  const specRef = useRef<HTMLCanvasElement>(null);
  const wfRef = useRef<HTMLCanvasElement>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const errRef = useRef<HTMLDivElement>(null);
  const ghostRef = useRef<HTMLDivElement>(null);
  const selRef = useRef<HTMLDivElement>(null);
  const ticksRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const sc = specRef.current!;
    const wc = wfRef.current!;
    const box = boxRef.current!;
    const ghost = ghostRef.current!;
    const selEl = selRef.current!;
    const tc = ticksRef.current!;
    const tctx = tc.getContext("2d")!;
    let wf: Waterfall | null = null;
    try {
      wf = new Waterfall(wc);
    } catch (e) {
      errRef.current!.textContent = t("Waterfall unavailable: {why}", { why: e instanceof Error ? e.message : String(e) });
    }
    const spec = new Spectrum(sc);
    spec.peakOn = peakHold.value;
    wf?.setPalette(palette.value);
    let dirty = true;
    let dpr = window.devicePixelRatio || 1;

    const unsubLine = onLine((l) => {
      wf?.push(l);
      spec.push(l);
      trackRange(l);
      dirty = true;
    });

    const view = () => {
      const s = st.value;
      const r = radio.value;
      if (!s || !r) return null;
      const span = wfSpan(r.adc_hz, s.wf.decim);
      return { start: s.wf.center_hz - span / 2, span };
    };

    // ask for about one bin per CSS pixel (the data saver: per two)
    const wantBins = () => {
      const s = st.value;
      const lim = limits.value;
      if (!s || !lim) return;
      const px = box.clientWidth / (dataSaver.value ? 2 : 1);
      const bins = Math.min(lim.bins_max, Math.max(256, 2 ** Math.round(Math.log2(px))));
      if (bins !== s.wf.bins) setView({ ...s.wf, bins });
    };

    const resize = () => {
      dpr = window.devicePixelRatio || 1;
      for (const c of [sc, wc]) {
        c.width = Math.round(c.clientWidth * dpr);
        c.height = Math.round(c.clientHeight * dpr);
      }
      // the time marks' strip lies over the waterfall's left edge
      tc.style.top = `${sc.offsetHeight}px`;
      tc.style.height = `${wc.clientHeight}px`;
      tc.width = Math.round(tc.clientWidth * dpr);
      tc.height = wc.height;
      wantBins();
      dirty = true;
    };
    const ro = new ResizeObserver(resize);
    ro.observe(box);
    const unsub = st.subscribe(() => {
      dirty = true;
    });
    const unsubBins = limits.subscribe(() => wantBins());
    const unsubSaver = dataSaver.subscribe(() => wantBins());
    const unsubUsers = users.subscribe(() => {
      dirty = true;
    });
    const unsubName = myName.subscribe(() => {
      dirty = true;
    });
    const unsubSpots = spots.subscribe(() => {
      dirty = true;
    });
    const unsubSkims = skimmers.subscribe(() => {
      dirty = true;
    });
    const unsubLook = [
      palette.subscribe((p) => {
        wf?.setPalette(p);
        dirty = true;
      }),
      peakHold.subscribe((on) => {
        spec.peakOn = on;
        dirty = true;
      }),
      wfTimes.subscribe(() => {
        dirty = true;
      }),
    ];
    paneHooks.clearPeak = () => {
      spec.clearPeak();
      dirty = true;
    };
    const unsubLabels = [freqMarkers, bandPlan, ribbonOn, sigLabels].map((sig) =>
      sig.subscribe(() => {
        dirty = true;
      }),
    );

    /** UTC marks down the left edge of `ctx` (device px; the waterfall's
     * rows from `y0`, `h` of them). */
    let tickIv = 0;
    const drawTicks = (ctx: CanvasRenderingContext2D, y0: number, h: number) => {
      if (!wf) return;
      const ticks = timeTicks(wf.rowTimes(h), 40 * dpr, tickIv);
      if (ticks.length) tickIv = ticks[0].iv;
      ctx.font = `${10 * dpr}px ui-monospace, Menlo, Consolas, monospace`;
      ctx.textBaseline = "middle";
      for (const t of ticks) {
        const y = y0 + t.row + 0.5;
        const tw = ctx.measureText(t.label).width;
        ctx.fillStyle = "rgba(11, 14, 22, 0.7)";
        ctx.fillRect(0, y - 7 * dpr, tw + 12 * dpr, 14 * dpr);
        ctx.fillStyle = "#e8edf5";
        ctx.fillRect(0, Math.round(y), 5 * dpr, dpr);
        ctx.fillText(t.label, 7 * dpr, y);
      }
    };

    /** The pane as it is now, with the time marks and a caption, as a PNG. */
    paneHooks.saveImage = () => {
      const s = st.value;
      const v = view();
      if (!wf || !s || !v) return;
      const { min, max } = currentRange();
      // the waterfall's buffer is only good right after a draw
      wf.draw(v.start, v.span, min, max);
      const cap = 18 * dpr;
      const out = document.createElement("canvas");
      out.width = sc.width;
      out.height = sc.height + wc.height + cap;
      const ctx = out.getContext("2d")!;
      ctx.fillStyle = "#0b0e16";
      ctx.fillRect(0, 0, out.width, out.height);
      ctx.drawImage(sc, 0, 0);
      ctx.drawImage(wc, 0, sc.height);
      drawTicks(ctx, sc.height, wc.height);
      const now = new Date();
      const iso = now.toISOString();
      ctx.font = `${11 * dpr}px system-ui, sans-serif`;
      ctx.textBaseline = "middle";
      ctx.fillStyle = "#aab4c5";
      const where = `${formatKhz(s.hz)} kHz ${s.mode.toUpperCase()} · view ${formatKhz(v.start)}-${formatKhz(v.start + v.span)} kHz`;
      ctx.fillText(`${where} · ${iso.slice(0, 19).replace("T", " ")} UTC · ${server.value || "web888d"}`, 6 * dpr, out.height - cap / 2);
      out.toBlob((b) => {
        if (!b) return;
        const a = document.createElement("a");
        a.href = URL.createObjectURL(b);
        const stamp = `${iso.slice(0, 10)}_${iso.slice(11, 13)}${iso.slice(14, 16)}${iso.slice(17, 19)}`;
        a.download = `${stamp}_${Math.round(s.hz / 100) / 10}k_web888.png`;
        a.click();
        setTimeout(() => URL.revokeObjectURL(a.href), 10_000);
      }, "image/png");
      dirty = true;
    };

    let raf = 0;
    const frame = () => {
      raf = requestAnimationFrame(frame);
      if (!dirty) return;
      dirty = false;
      tctx.clearRect(0, 0, tc.width, tc.height);
      if (wfTimes.value) drawTicks(tctx, 0, tc.height);
      const v = view();
      const s = st.value;
      const r = radio.value;
      if (!v || !s) return;
      const { min, max } = currentRange();
      wf?.draw(v.start, v.span, min, max);
      const marks = users.value.filter(followable).map((u) => ({ hz: u.hz, on: u.id === s.listen, name: u.name }));
      const shown = latest(spots.value, Date.now() / 1000).map((p) => ({
        hz: p.hz,
        // (JS8 without its sender: free text of any length)
        text: p.call ?? (p.msg.length > 30 ? `${p.msg.slice(0, 29)}…` : p.msg),
        other: p.mode !== "FT8",
        wspr: p.mode === "WSPR",
        item: p,
      }));
      const bars = skimmers.value.map((k) => ({ lo: k.lo, hi: k.hi, colour: modeColour(k.mode), waiting: !k.on }));
      // labels and the band plan are on air: not with a converter's offset
      const direct = !r?.freq_offset_hz;
      const labels = direct ? freqMarkers.value.map((m) => ({ hz: m.hz, text: m.name, colour: markerColour(m), light: m.chance && LIGHTS[m.chance.level], item: m })) : [];
      const plan = ribbonOn.value && direct ? bandPlan.value : null;
      const rib = plan ? ribbon(plan, v.start, v.start + v.span) : [];
      const sigs = sigLabels.value.map((g) => ({ lo: g.rfLo, hi: g.rfHi, hz: g.rf, text: t(CLASS_INFO[g.cls].label), colour: classColour(g.cls), sure: g.sure, item: g }));
      spec.draw(v.start, v.span, min, max, { dial: s.hz, lo: s.lo, hi: s.hi, name: myName.value }, dpr, marks, shown, bars, labels, rib, sigs);
    };
    raf = requestAnimationFrame(frame);
    const unsubRange = range.subscribe(() => {
      dirty = true;
    });

    // pointer interaction (on both canvases)
    let drag: { x: number; center: number; moved: boolean; id: number } | null = null;
    // shift-drag: a range to ask "what is this?" about
    let sel: { x0: number; id: number } | null = null;
    const showSel = (x: number | null) => {
      if (x === null || !sel) {
        selEl.style.display = "none";
        return;
      }
      const rect = box.getBoundingClientRect();
      const [a, b] = [sel.x0, x].sort((p, q) => p - q);
      selEl.style.display = "";
      selEl.style.left = `${a - rect.left}px`;
      selEl.style.width = `${Math.max(2, b - a)}px`;
    };
    const freqAt = (clientX: number) => {
      const v = view();
      if (!v) return null;
      const rect = box.getBoundingClientRect();
      return v.start + ((clientX - rect.left) / rect.width) * v.span;
    };
    /** Where a click at `clientX` would tune: the passband there (none:
     * hidden). */
    let hoverX: number | null = null;
    const showGhost = (clientX: number | null) => {
      hoverX = clientX;
      const s = st.value;
      const v = view();
      const f = clientX === null ? null : freqAt(clientX);
      if (f === null || !s || !v) {
        ghost.style.display = "none";
        return;
      }
      const hz = snap(f, snapOf(s.mode));
      const pct = (x: number) => ((x - v.start) / v.span) * 100;
      const x0 = pct(hz + s.lo);
      const x1 = pct(hz + s.hi);
      ghost.style.display = "";
      ghost.style.left = `${x0}%`;
      // at least a line wide when zoomed out
      ghost.style.width = `max(1px, ${x1 - x0}%)`;
      const label = ghost.firstElementChild as HTMLElement;
      label.textContent = formatKhz(hz);
      // the label sits on the side with room
      label.classList.toggle("left", (x0 + x1) / 2 > 70);
    };
    const unsubGhost = st.subscribe(() => {
      if (hoverX !== null) showGhost(hoverX);
    });
    /** The user marker under a pointer on the spectrum's scale, if any. */
    const markAt = (e: PointerEvent): (UserMark & { hz: number; mode: Mode }) | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const y = e.clientY - rect.top;
      const v = view();
      if (!v || y < rect.height - SCALE_PX) return null;
      let best: (UserMark & { hz: number; mode: Mode }) | null = null;
      let bestPx = MARK_PX;
      for (const u of users.value.filter(followable)) {
        const px = Math.abs(((u.hz - v.start) / v.span) * rect.width - (e.clientX - rect.left));
        if (px <= bestPx) {
          best = u;
          bestPx = px;
        }
      }
      return best;
    };
    /** The skimmer bar under a pointer on the scale's bottom edge, if any. */
    const skimAt = (e: PointerEvent): SkimMark | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const v = view();
      if (!v || e.clientY - rect.top < rect.height - SKIM_PX - 6) return null;
      const px = e.clientX - rect.left;
      const at = (f: number) => ((f - v.start) / v.span) * rect.width;
      // narrow bars (wide spans) are hit within MARK_PX / 2 of their middle
      return (
        skimmers.value.find((k) => {
          const x0 = at(k.lo);
          const x1 = at(k.hi);
          const pad = Math.max(0, (MARK_PX - (x1 - x0)) / 2);
          return px >= x0 - pad && px <= x1 + pad;
        }) ?? null
      );
    };
    /** The spot label under a pointer on the spectrum, if any. */
    const spotAt = (e: PointerEvent): Spot | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const px = (e.clientX - rect.left) * dpr;
      const py = (e.clientY - rect.top) * dpr;
      const h = spec.spotHits.find((h) => px >= h.x0 && px <= h.x1 && py >= h.y0 && py <= h.y1);
      return h ? (h.item as Spot) : null;
    };
    /** The frequency label under a pointer on the spectrum, if any. */
    const labelAt = (e: PointerEvent): FreqMarker | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const px = (e.clientX - rect.left) * dpr;
      const py = (e.clientY - rect.top) * dpr;
      const h = spec.labelHits.find((h) => px >= h.x0 && px <= h.x1 && py >= h.y0 && py <= h.y1);
      return h ? (h.item as FreqMarker) : null;
    };
    /** The signal label under a pointer on the spectrum, if any. */
    const sigAt = (e: PointerEvent): SkimShown | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const px = (e.clientX - rect.left) * dpr;
      const py = (e.clientY - rect.top) * dpr;
      const h = spec.sigHits.find((h) => px >= h.x0 && px <= h.x1 && py >= h.y0 && py <= h.y1);
      return h ? (h.item as SkimShown) : null;
    };
    /** The band ribbon's piece under a pointer (the topmost), if any. */
    const ribbonAt = (e: PointerEvent): RibbonPiece | null => {
      if (e.currentTarget !== sc) return null;
      const rect = sc.getBoundingClientRect();
      const px = (e.clientX - rect.left) * dpr;
      const py = (e.clientY - rect.top) * dpr;
      const [y0, y1] = spec.ribbonY;
      if (py < y0 || py > y1) return null;
      for (let i = spec.ribbonHits.length - 1; i >= 0; i--) {
        const h = spec.ribbonHits[i];
        if (px >= h.x0 && px <= h.x1) return h.piece;
      }
      return null;
    };
    /** Zoom to `decim` keeping the frequency under `clientX` in place. */
    const zoomAt = (clientX: number, decim: number) => {
      const s = st.value;
      const r = radio.value;
      const v = view();
      if (!s || !r || !v || decim < r.wf_decim_min || decim > r.wf_decim_max) return false;
      const rect = box.getBoundingClientRect();
      const t = (clientX - rect.left) / rect.width;
      const fc = v.start + t * v.span;
      const span = wfSpan(r.adc_hz, decim);
      setView({ ...s.wf, decim, center_hz: fc - t * span + span / 2 });
      return true;
    };
    // two fingers: the distance between them sets the zoom, a step (x2)
    // each time it has changed by PINCH_STEP
    const PINCH_STEP = 1.5;
    const fingers = new Map<number, { x: number; y: number }>();
    let pinch: { d: number } | null = null;
    const spread = () => {
      const [a, b] = [...fingers.values()];
      return { d: Math.hypot(a.x - b.x, a.y - b.y), x: (a.x + b.x) / 2 };
    };
    const down = (e: PointerEvent) => {
      const s = st.value;
      if (!s || e.button !== 0) return;
      if (e.shiftKey && e.pointerType !== "touch") {
        sel = { x0: e.clientX, id: e.pointerId };
        (e.currentTarget as Element).setPointerCapture(e.pointerId);
        showGhost(null);
        showSel(e.clientX);
        return;
      }
      if (e.pointerType === "touch") {
        fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
        if (fingers.size === 2) {
          // the first finger's pan or tap is over
          drag = null;
          showGhost(null);
          pinch = { d: spread().d };
          return;
        }
        if (fingers.size > 2) return;
      }
      const k = skimAt(e);
      if (k) {
        pickSkimmer(k);
        return;
      }
      const m = markAt(e);
      if (m) {
        pickUser(m);
        return;
      }
      const p = spotAt(e);
      if (p) {
        pickSpot(p);
        return;
      }
      const l = labelAt(e);
      if (l) {
        pickMarker(l);
        return;
      }
      const g = sigAt(e);
      if (g) {
        // its decoder (or tuned to a voice), else a closer look
        if (CLASS_INFO[g.cls].opens) openSig({ id: g.id, rf: g.rf, rfLo: g.rfLo, rfHi: g.rfHi, hz: 0, db: g.db, top: [{ cls: g.cls, p: g.p }] }, g.cls);
        else whatIs(g.rfLo, g.rfHi);
        return;
      }
      drag = { x: e.clientX, center: s.wf.center_hz, moved: false, id: e.pointerId };
      (e.currentTarget as Element).setPointerCapture(e.pointerId);
    };
    const move = (e: PointerEvent) => {
      if (sel && e.pointerId === sel.id) {
        showSel(e.clientX);
        return;
      }
      if (fingers.has(e.pointerId)) fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (pinch && fingers.size === 2) {
        const s = st.value;
        const { d, x } = spread();
        if (s && pinch.d > 0) {
          const k = d / pinch.d;
          // fingers apart: zoom in (a larger decimation is a narrower span)
          if (k >= PINCH_STEP && zoomAt(x, s.wf.decim * 2)) pinch.d = d;
          else if (k <= 1 / PINCH_STEP && zoomAt(x, s.wf.decim / 2)) pinch.d = d;
        }
        return;
      }
      if (!drag) {
        const k = skimAt(e);
        const m = k ? null : markAt(e);
        const p = k || m ? null : spotAt(e);
        const l = k || m || p ? null : labelAt(e);
        const g = k || m || p || l ? null : sigAt(e);
        const rp = k || m || p || l || g ? null : ribbonAt(e);
        const own = lease.value?.granted;
        sc.title = k
          ? t("{mode} skimmer, dial {khz} kHz{waiting}: click to tune there", {
              mode: k.mode,
              khz: formatKhz(k.dial),
              waiting: k.on ? "" : t(" (waiting for a channel)"),
            })
          : m
            ? `${m.name ? `${m.name}: ` : ""}${t("{khz} kHz {mode}", { khz: formatKhz(m.hz), mode: m.mode.toUpperCase() })}: ${own ? t("click to tune there") : t("click to listen along")}`
            : p
              ? `${utcTime(p.t)} ${p.mode} ${formatKhz(p.hz)} kHz ${p.snr} dB: ${p.msg}`
              : l
                ? markerTitle(l)
                : g
                  ? sigTitle(g)
                  : rp
                  ? rp.title
                  : "";
        sc.style.cursor = k || m || p || l || g ? "pointer" : "";
        showGhost(k || m || p || l || g ? null : e.clientX);
      }
      const s = st.value;
      const v = view();
      if (!drag || !s || !v || e.pointerId !== drag.id) return;
      const dx = e.clientX - drag.x;
      if (!drag.moved && Math.abs(dx) < 4) return;
      drag.moved = true;
      showGhost(null);
      const center = drag.center - (dx / box.clientWidth) * v.span;
      setView({ ...s.wf, center_hz: center });
    };
    const up = (e: PointerEvent) => {
      if (sel && e.pointerId === sel.id) {
        const x0 = sel.x0;
        const a = freqAt(x0);
        const b = freqAt(e.clientX);
        sel = null;
        showSel(null);
        if (a !== null && b !== null) {
          // a shift-click: the 300 Hz around it (the signal's extent is
          // found within)
          const c = (a + b) / 2;
          const [lo, hi] = Math.abs(e.clientX - x0) < 4 ? [c - 150, c + 150] : [Math.min(a, b), Math.max(a, b)];
          whatIs(lo, hi);
        }
        return;
      }
      fingers.delete(e.pointerId);
      if (fingers.size < 2) pinch = null;
      const s = st.value;
      if (drag && !drag.moved && s) {
        const f = freqAt(e.clientX);
        if (f !== null) tune(snap(f, snapOf(s.mode)));
      }
      drag = null;
    };
    // whole steps from wheel travel (a trackpad sends many small deltas)
    const zoomSteps = new WheelSteps();
    const tuneSteps = new WheelSteps();
    const wheel = (e: WheelEvent) => {
      const s = st.value;
      const r = radio.value;
      const v = view();
      if (!s || !r || !v) return;
      e.preventDefault();
      const dx = wheelPx(e.deltaX, e.deltaMode);
      const dy = wheelPx(e.deltaY, e.deltaMode);
      if (e.shiftKey) {
        // (some systems turn shift+wheel into a horizontal delta)
        const n = tuneSteps.push(dy || dx, false, e.timeStamp);
        if (n) tune(stepTo(s.hz, stepOf(s.mode), -n));
        return;
      }
      if (!e.ctrlKey && Math.abs(dx) > Math.abs(dy)) {
        // a sideways trackpad swipe pans
        setView({ ...s.wf, center_hz: s.wf.center_hz + (dx / box.clientWidth) * v.span });
        return;
      }
      const n = zoomSteps.push(dy, e.ctrlKey, e.timeStamp);
      if (n) zoomAt(e.clientX, n < 0 ? s.wf.decim * 2 : s.wf.decim / 2);
    };
    for (const c of [sc, wc]) {
      c.addEventListener("pointerdown", down);
      c.addEventListener("pointermove", move);
      c.addEventListener("pointerup", up);
      c.addEventListener("pointercancel", (e) => {
        drag = null;
        sel = null;
        showSel(null);
        fingers.delete(e.pointerId);
        if (fingers.size < 2) pinch = null;
      });
      c.addEventListener("pointerleave", () => showGhost(null));
      c.addEventListener("wheel", wheel, { passive: false });
    }

    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
      unsubLine();
      wf?.release();
      unsub();
      unsubBins();
      unsubSaver();
      unsubUsers();
      unsubName();
      unsubSpots();
      unsubSkims();
      for (const u of unsubLabels) u();
      for (const u of unsubLook) u();
      paneHooks.clearPeak = null;
      paneHooks.saveImage = null;
      unsubRange();
      unsubGhost();
    };
  }, []);

  return (
    <div class="pane" ref={boxRef}>
      <canvas class="spectrum" ref={specRef} role="img" aria-label={t("Spectrum, frequency scale and labels (the labels near the dial are also listed as text)")} />
      <canvas class="waterfall" ref={wfRef} role="img" aria-label={t("Waterfall: signal strength over frequency and time")} />
      <canvas class="wf-ticks" ref={ticksRef} aria-hidden="true" />
      <div class="pane-error" role="alert" ref={errRef} />
      <div class="wf-sel" ref={selRef} style={{ display: "none" }} />
      <div class="ghost" ref={ghostRef} style={{ display: "none" }}>
        <span />
      </div>
    </div>
  );
}
