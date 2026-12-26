// SPDX-License-Identifier: GPL-3.0-or-later
// The chance of hearing a station here now, as the server gives it with
// DX spots and FreeDV stations (crates/web/src/chance.rs), shown as a
// traffic light: green likely, amber possible, red unlikely. The disc is
// full, half or empty too, for those who don't tell the colours apart.

import { t } from "./i18n.ts";

export type Level = "likely" | "possible" | "unlikely";

export interface Chance {
  level: Level;
  /** The forecast for its path at this hour, 0 to 1. */
  forecast: number | null;
  /** A receiver near this one that hears it. */
  near: { by: string; km: number; snr?: number; ago: number } | null;
}

/** The lights on the spectrum: how much of the disc is filled, and its
 * colour (style.css has the lists' the same). */
export const LIGHTS: Record<Level, { fill: number; colour: string }> = {
  likely: { fill: 1, colour: "#5ad17a" },
  possible: { fill: 0.5, colour: "#ffb347" },
  unlikely: { fill: 0, colour: "#ff5a5a" },
};

export function chanceWord(l: Level): string {
  return { likely: t("likely"), possible: t("possible"), unlikely: t("unlikely") }[l];
}

/** What the light rests on. */
export function chanceWhy(c: Chance): string {
  const n = c.near;
  if (n && n.snr !== undefined) return t("{call}, {km} km from this receiver, hears it at {snr} dB", { call: n.by, km: n.km, snr: Math.round(n.snr) });
  if (n) return t("{call}, {km} km from this receiver, hears it", { call: n.by, km: n.km });
  return t("by the propagation forecast, an ordinary station gets through on {pct} % of days at this hour", { pct: Math.round(100 * (c.forecast ?? 0)) });
}

/** "Reception here likely: N0CALL, 300 km from this receiver, hears it" */
export function chanceTitle(c: Chance): string {
  return t("Reception here {word}: {why}", { word: chanceWord(c.level), why: chanceWhy(c) });
}
