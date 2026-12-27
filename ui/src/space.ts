// SPDX-License-Identifier: GPL-3.0-or-later
// Space weather (`/api/spaceweather`, and `space` of `/api/propagation`):
// its shape, and what it means for reception in words (pure, unit-tested).

import { lang, t, tc } from "./i18n.ts";

export interface KpNow {
  time: string;
  kp: number;
  max24: number;
  fetched: number;
}

/** What the status bar shows. */
export interface SpaceBrief {
  /** Newer figures are on their way: ask again. */
  pending: boolean;
  /** NOAA's scales now (0-5), and three days' chances (%). */
  scales?: {
    time: string;
    r: number;
    s: number;
    g: number;
    days: { date: string; r1_pct: number | null; r3_pct: number | null; s1_pct: number | null; g: number | null }[];
  };
  indices?: { sfi: number; a: number | null };
}

export interface SpaceNow extends SpaceBrief {
  enabled: boolean;
  kp_now?: KpNow | null;
}

/** At the receiver, and the highest on the way from each region. */
interface Along {
  time: string;
  here: number;
  paths: number[];
}

/** Of a long path's ends the weaker: MHz, whether both were measured,
 *  and the electrons there, % of the usual. */
export interface PathMuf {
  mhz: number;
  whole: boolean;
  usual_pct: number;
}

export interface Space extends SpaceBrief {
  /** Three hours each, the last day and the days to come. */
  kp?: { time: string; kp: number; forecast: boolean }[];
  wind_kms?: { time: string; value: number };
  bz_nt?: { time: string; value: number };
  xray?: { time: string; class: string; flare: string | null; flare_time: string | null };
  absorbed_mhz?: Along | null;
  aurora_pct?: Along | null;
  /** The highest frequency each region's path carries now (none where nothing was measured). */
  muf?: { time: string; paths: (PathMuf | null)[] } | null;
  errors?: string[];
}

export type Level = "good" | "fair" | "poor";

/** From here on a path is said to be affected. */
export const AURORA_PCT = 50;
export const ABSORBED_MHZ = 5;
/** With fewer electrons (% of the usual) the ionosphere is said to be thin. */
export const THIN_PCT = 70;
/** A solar wind this far south (nT) brings storms. */
const BZ_SOUTH = -10;

export const kpLevel = (kp: number): Level => (kp >= 5 ? "poor" : kp >= 4 ? "fair" : "good");
export const scaleLevel = (n: number): Level => (n >= 3 ? "poor" : n >= 1 ? "fair" : "good");

/** A NOAA scale's word: 0 "none" to 5 "extreme". */
export function scaleWord(n: number): string {
  // i18n: the strength of a radio blackout or a solar or geomagnetic storm, NOAA's scale 0 to 5
  const words = [tc("storm", "none"), tc("storm", "minor"), tc("storm", "moderate"), tc("storm", "strong"), tc("storm", "severe"), tc("storm", "extreme")];
  return words[n] ?? "";
}

/** A day's name in the reader's language ("Sat", or "Saturday"). */
export function dayName(date: string, weekday: "short" | "long" = "short"): string {
  return new Intl.DateTimeFormat(lang.value, { weekday, timeZone: "UTC" }).format(new Date(`${date.slice(0, 10)}T12:00:00Z`));
}

/** The bar's figures: "SFI 96", "A 14", "Kp 1.3", and each scale that is up ("G2"). */
export function briefText(s: SpaceNow): { figures: string[]; alerts: string[] } {
  const figures: string[] = [];
  if (s.indices) {
    figures.push(`SFI ${Math.round(s.indices.sfi)}`);
    if (s.indices.a !== null) figures.push(`A ${Math.round(s.indices.a)}`);
  }
  if (s.kp_now) figures.push(`Kp ${s.kp_now.kp.toFixed(1)}`);
  const c = s.scales;
  const alerts = c ? (["r", "s", "g"] as const).filter((k) => c[k] > 0).map((k) => `${k.toUpperCase()}${c[k]}`) : [];
  return { figures, alerts };
}

/** What it means for HF now, the worst first; empty when nothing is known. */
export function spaceNotes(s: Space, kp: KpNow | null, thin: string[] = []): string[] {
  const out: string[] = [];
  const c = s.scales;
  if (c && c.r > 0) out.push(t("Radio blackout (R{n}): a solar flare is absorbing HF on the sunlit side of the Earth, the lowest bands most. It usually passes in an hour or two.", { n: c.r }));
  if (c && c.s > 0) out.push(t("Radiation storm (S{n}): protons from the Sun are absorbing HF on paths over the polar regions, for hours or days.", { n: c.s }));
  if (c && c.g > 0) out.push(t("Geomagnetic storm (G{n}): the high bands close early, and paths near the auroral zones are weak and fluttery.", { n: c.g }));
  const bz = s.bz_nt?.value;
  if (bz !== undefined && bz <= BZ_SOUTH) out.push(t("The solar wind's magnetic field points far south (Bz {bz} nT): a geomagnetic storm may start or grow within hours.", { bz: Math.round(bz) }));
  const next = c?.days.find((d) => (d.g ?? 0) > c.g);
  if (next) out.push(t("A geomagnetic storm (G{n}) is forecast for {day}.", { n: next.g!, day: dayName(next.date, "long") }));
  if (thin.length > 0) out.push(t("The ionosphere is thinner than usual on the way from {regions}: the higher bands close early there. It can stay so for days after a geomagnetic storm.", { regions: thin.join(", ") }));
  if (out.length === 0 && c && (kp?.max24 ?? 9) < 4) out.push(t("Quiet: no solar flare, radiation storm or geomagnetic storm now."));
  return out;
}

/** The highest frequency the way from region `i` carries now, when that is
 *  known, or known to be less than the forecast's (`muf`, MHz). */
export function mufNow(s: Space | null | undefined, i: number, muf: number | null | undefined): PathMuf | null {
  const m = s?.muf?.paths[i];
  return m && (m.whole || (muf != null && m.mhz < muf)) ? m : null;
}

/** "9.1", or as a limit "≤9.1". */
export const mufText = (m: PathMuf): string => `${m.whole ? "" : "≤"}${m.mhz.toFixed(1)}`;

/** What the way from region `i` meets now ("aurora 55 %"), when it is
 *  much; with `all`, whatever is known. */
export function pathNotes(s: Space | null | undefined, i: number, all = false): string[] {
  const out: string[] = [];
  const a = s?.aurora_pct?.paths[i];
  const d = s?.absorbed_mhz?.paths[i];
  if (a !== undefined && (all || a >= AURORA_PCT)) out.push(t("aurora {pct} %", { pct: Math.round(a) }));
  // i18n: the ionosphere's D layer absorbs frequencies below this one
  if (d !== undefined && (d >= ABSORBED_MHZ || (all && d >= 1))) out.push(t("absorbed < {mhz} MHz", { mhz: Math.round(d) }));
  return out;
}

/** Is a band absorbed on the way from region `i` now, unusually? */
export function absorbed(s: Space | null | undefined, i: number, mhz: number): boolean {
  const d = s?.absorbed_mhz?.paths[i] ?? 0;
  return d >= ABSORBED_MHZ && mhz <= d;
}
