// SPDX-License-Identifier: GPL-3.0-or-later
// The chance of hearing a station here now, as the server gives it with
// DX spots, FreeDV stations and DRM broadcasts (crates/web/src/chance.rs), shown as a
// traffic light: green good, amber fair, red poor. The disc is
// full, half or empty too, for those who don't tell the colours apart.

import { t } from "./i18n.ts";

export type Level = "good" | "fair" | "poor";

export interface Chance {
  level: Level;
  /** The forecast for its path at this hour, 0 to 1 (chance.rs: it ranks
   * paths, it isn't the share of stations heard). */
  forecast: number | null;
  /** A receiver near this one that hears it. */
  near: { by: string; km: number; snr?: number; ago: number } | null;
}

/** The lights on the spectrum: how much of the disc is filled, and its
 * colour (style.css has the lists' the same). */
export const LIGHTS: Record<Level, { fill: number; colour: string }> = {
  good: { fill: 1, colour: "#5ad17a" },
  fair: { fill: 0.5, colour: "#ffb347" },
  poor: { fill: 0, colour: "#ff5a5a" },
};

export function chanceWord(l: Level): string {
  return { good: t("good"), fair: t("fair"), poor: t("poor") }[l];
}

/** What the light rests on; `broadcast`: a broadcaster's, not an amateur's. */
export function chanceWhy(c: Chance, broadcast = false): string {
  const n = c.near;
  if (n && n.snr !== undefined) return t("{call}, {km} km from this receiver, hears it at {snr} dB", { call: n.by, km: n.km, snr: Math.round(n.snr) });
  if (n) return t("{call}, {km} km from this receiver, hears it", { call: n.by, km: n.km });
  if (broadcast) return t("the propagation forecast from its transmitter at this hour; an antenna aimed elsewhere makes it weaker");
  return t("the propagation forecast for an ordinary station there at this hour");
}

/** "Chance of reception here: good (N0CALL, 300 km from this receiver, hears it)" */
export function chanceTitle(c: Chance, broadcast = false): string {
  return t("Chance of reception here: {word} ({why})", { word: chanceWord(c.level), why: chanceWhy(c, broadcast) });
}
