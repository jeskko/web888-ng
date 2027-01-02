// SPDX-License-Identifier: GPL-3.0-or-later
// The phone's panels (`doc/m7-mobile-ui.md`): a decoder, the spots, the
// map or the audio spectrum between the waterfall and the dock (beside the
// waterfall when the phone is held sideways), so that one can tune, watch
// and read at once. One shows at a time; with several on, tabs choose. The
// grip above it is dragged for its height, a tap makes it tall or low.

import { signal } from "@preact/signals";
import type { ComponentType } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { t } from "../i18n.ts";
import { panelHeight, shownPanel, type PanelSize } from "../mpanel.ts";
import { load, save } from "../state.ts";
import { AfPanel } from "./afspec.tsx";
import { CwPanel } from "./cw.tsx";
import { DECODERS, views, type Decoder } from "./decoders.tsx";
import { DgpsPanel } from "./dgps.tsx";
import { DigiPanel } from "./digi.tsx";
import { DopplerPanel } from "./doppler.tsx";
import { DrmPanel } from "./drm.tsx";
import { FreedvPanel } from "./freedv.tsx";
import { AlePanel } from "./ale.tsx";
import { VaraPanel } from "./vara.tsx";
import { PacketPanel } from "./packet.tsx";
import { PactorPanel } from "./pactor.tsx";
import { HfdlPanel } from "./hfdl.tsx";
import { ImgPanel } from "./img.tsx";
import { Js8Panel } from "./js8.tsx";
import { JttyPanel } from "./jtty.tsx";
import { MapPanel } from "./map.tsx";
import { PskPanel } from "./psk.tsx";
import { RttyPanel } from "./rtty.tsx";
import { SigPanel } from "./sigid.tsx";
import { SpotPanel } from "./spots.tsx";
import { TcPanel } from "./timecode.tsx";

/** By the label in the panels' list. */
const PANELS: Record<string, ComponentType> = {
  "FT8/FT4/FT2/WSPR": DigiPanel,
  CW: CwPanel,
  RTTY: RttyPanel,
  PSK: PskPanel,
  JS8: Js8Panel,
  DGPS: DgpsPanel,
  HFDL: HfdlPanel,
  ALE: AlePanel,
  VARA: VaraPanel,
  Packet: PacketPanel,
  PACTOR: PactorPanel,
  FreeDV: FreedvPanel,
  DRM: DrmPanel,
  "FAX/SSTV": ImgPanel,
  Time: TcPanel,
  "Signal ID": SigPanel,
  JTTY: JttyPanel,
  Spots: SpotPanel,
  Map: MapPanel,
  AF: AfPanel,
  Doppler: DopplerPanel,
};
/** These want room: their height is kept apart from the decoders'. */
const LARGE = ["Spots", "Map", "FAX/SSTV"];

const shown = signal(load("mPanel") ?? "");
const heights = {
  low: signal(Number(load("mPanelLow")) || 0.4),
  large: signal(Number(load("mPanelLarge")) || 0.7),
};

function show(label: string): void {
  if (shown.value === label) return;
  shown.value = label;
  save("mPanel", label);
}

/** Turn a panel on (and show it) or, if it is the one shown, off. */
export function togglePanel(d: Decoder): void {
  const on = d.on.value;
  if (on && shown.value !== d.label) return show(d.label);
  d.set(!on);
  if (!on) show(d.label);
}

export function PanelDock() {
  const box = useRef<HTMLDivElement>(null);
  const drag = useRef<{ id: number; y: number; h: number; moved: boolean } | null>(null);
  const on = [...DECODERS, ...views()].filter((d) => PANELS[d.label] && d.on.value);
  const labels = on.map((d) => d.label);
  // one that was turned on elsewhere (Signal ID opens a decoder) shows too
  const before = useRef(labels);
  const now = shownPanel(labels, before.current, shown.value);
  useEffect(() => {
    before.current = labels;
    if (now) show(now);
  }, [labels.join("|"), now]);
  if (!now) return null;
  const Panel = PANELS[now];
  const size: PanelSize = LARGE.includes(now) ? "large" : "low";
  const h = heights[size];
  const set = (v: number) => {
    h.value = v;
    save(size === "large" ? "mPanelLarge" : "mPanelLow", v.toFixed(3));
  };
  const room = () => box.current!.parentElement!.clientHeight;
  const down = (e: PointerEvent) => {
    drag.current = { id: e.pointerId, y: e.clientY, h: box.current!.offsetHeight, moved: false };
    (e.currentTarget as Element).setPointerCapture(e.pointerId);
  };
  const move = (e: PointerEvent) => {
    const d = drag.current;
    if (!d || e.pointerId !== d.id) return;
    if (Math.abs(e.clientY - d.y) > 6) d.moved = true;
    if (d.moved) h.value = panelHeight((d.h + d.y - e.clientY) / room(), room());
  };
  const up = () => {
    if (drag.current?.moved) set(h.value);
  };
  // the click after a drag is the drag's own
  const tap = () => {
    const moved = drag.current?.moved;
    drag.current = null;
    if (!moved) set(h.value < 0.55 ? 0.8 : 0.4);
  };
  return (
    <div class="m-panel" ref={box} style={{ "--h": `${(panelHeight(h.value, 0) * 100).toFixed(1)}%` }}>
      <button class="m-grip" onPointerDown={down} onPointerMove={move} onPointerUp={up} onPointerCancel={up} onClick={tap} aria-expanded={h.value >= 0.55} aria-label={h.value < 0.55 ? t("Make the panel taller") : t("Make the panel lower")}>
        <span />
      </button>
      {on.length > 1 && (
        <div class="m-tabs">
          {on.map((d) => (
            <button key={d.label} class={d.label === now ? "on" : ""} aria-pressed={d.label === now} onClick={() => show(d.label)}>
              {t(d.label)}
            </button>
          ))}
        </div>
      )}
      <Panel key={now} />
    </div>
  );
}

/** The decoders to choose from; `picked` after one was opened. */
export function DecoderList({ picked }: { picked: () => void }) {
  const sigLabels = views().filter((d) => !PANELS[d.label]);
  const row = (d: Decoder) => (
    <button
      key={d.label}
      data-dec={d.label}
      class={d.on.value ? "on" : ""}
      aria-pressed={d.on.value}
      onClick={() => {
        togglePanel(d);
        if (d.on.value) picked();
      }}
    >
      <b>{t(d.label)}</b>
      <small>{t(d.hint)}</small>
    </button>
  );
  return (
    <div class="m-list">
      {DECODERS.map(row)}
      {sigLabels.map((d) => (
        <button key={d.label} class={d.on.value ? "on" : ""} aria-pressed={d.on.value} onClick={() => d.set(!d.on.value)}>
          <b>{t(d.label)}</b>
          <small>{t(d.hint)}</small>
        </button>
      ))}
    </div>
  );
}
