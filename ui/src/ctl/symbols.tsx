// SPDX-License-Identifier: GPL-3.0-or-later
// The constellation and the eye diagram of a signal being decoded
// (symbols.ts), and the button on its row that opens them.

import { useEffect, useRef } from "preact/hooks";
import { t } from "../i18n.ts";
import { eyeLines, ideal, place, type SymDecoder } from "../symbols.ts";
import { openSym, symData, symOpen } from "../state.ts";

function useDraw(draw: (g: CanvasRenderingContext2D, w: number, h: number, style: CSSStyleDeclaration) => void, on: unknown) {
  const box = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const c = box.current;
    const g = c?.getContext("2d");
    if (!c || !g) return;
    g.clearRect(0, 0, c.width, c.height);
    g.globalAlpha = 1;
    draw(g, c.width, c.height, getComputedStyle(c));
  }, [on]);
  return box;
}

/** Where the symbols fell (I and Q in turn, a symbol about 1 from the
 * middle); `phases`: rings where a clean signal's are. */
export function Constellation({ points, phases = [], title }: { points: Float32Array | null; phases?: number[]; title?: string }) {
  const box = useDraw((g, w, h, style) => {
    g.strokeStyle = style.borderColor;
    g.beginPath();
    g.moveTo(w / 2, 0);
    g.lineTo(w / 2, h);
    g.moveTo(0, h / 2);
    g.lineTo(w, h / 2);
    g.stroke();
    g.beginPath();
    g.strokeStyle = style.color;
    g.globalAlpha = 0.45;
    for (const a of phases) {
      const [x, y] = place(Math.cos(a), Math.sin(a), w, h);
      g.moveTo(x + 12, y);
      g.arc(x, y, 12, 0, 2 * Math.PI);
    }
    g.stroke();
    if (!points) return;
    g.fillStyle = style.color;
    // few points: bigger ones
    const r = points.length > 1000 ? 1 : 2;
    g.globalAlpha = 0.6;
    for (let i = 0; i + 1 < points.length; i += 2) {
      const [x, y] = place(points[i], points[i + 1], w, h);
      g.fillRect(x - r, y - r, 2 * r, 2 * r);
    }
  }, points);
  // i18n: constellation = plot of a digital signal's received symbols
  return <canvas ref={box} class="sym-cells" width={220} height={220} role="img" aria-label={t("Constellation")} title={title ?? t("Constellation: the clearer the clusters, the cleaner the signal")} />;
}

/** The signal around each of the last bits: mark up, space down. */
export function Eye({ traces }: { traces: Float32Array | null }) {
  const box = useDraw((g, w, h, style) => {
    g.strokeStyle = style.borderColor;
    g.beginPath();
    g.moveTo(w / 2, 0);
    g.lineTo(w / 2, h);
    g.moveTo(0, h / 2);
    g.lineTo(w, h / 2);
    g.stroke();
    if (!traces) return;
    g.strokeStyle = style.color;
    g.lineWidth = 1.5;
    g.globalAlpha = 0.35;
    for (const line of eyeLines(traces, w, h)) {
      g.beginPath();
      for (const [x, y] of line) g.lineTo(x, y);
      g.stroke();
    }
  }, traces);
  return (
    <canvas
      ref={box}
      class="sym-eye"
      width={360}
      height={200}
      role="img"
      // i18n: eye diagram = a digital signal's bits drawn over each other; the clear gap in the middle is the "eye"
      aria-label={t("Eye diagram")}
      title={t("Eye diagram: the signal around each bit, one over the other. Bits are read at the middle line: the wider open the eye there, the surer they are")}
    />
  );
}

/** A clean BPSK signal's phase changes: none, or half a turn. */
const PSK = ideal(2);
/** MSK's turns over a bit: a quarter turn either way. */
const MSK = ideal(2, Math.PI / 2);

/** The button that opens a signal's diagram. */
export function SymButton({ dec, id }: { dec: SymDecoder; id: number }) {
  const open = symOpen.value?.dec === dec && symOpen.value.id === id;
  return (
    <button class="link sym-open" aria-expanded={open} onClick={() => openSym(open ? null : { dec, id })}>
      {dec === "rtty" ? t("Eye diagram") : t("Constellation")}
    </button>
  );
}

/** The diagram, on the signal it is open for. */
export function SymPlot({ dec, id }: { dec: SymDecoder; id: number }) {
  if (symOpen.value?.dec !== dec || symOpen.value.id !== id) return null;
  const d = symData.value;
  if (dec === "rtty") return <Eye traces={d} />;
  return dec === "psk" ? (
    <Constellation points={d} phases={PSK} title={t("Each symbol's phase against the one before: right no change (1), left a reversal (0). The tighter the two clusters, the cleaner the signal")} />
  ) : (
    <Constellation points={d} phases={MSK} title={t("The phase's turn over each bit: up a 1, down a 0. The tighter the two clusters, the cleaner the signal")} />
  );
}
