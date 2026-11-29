// SPDX-License-Identifier: GPL-3.0-or-later
// The admin API (server/doc/m3-multi-user.md §7): JSON over fetch, with
// the login cookie. A 401 means the login ended (expired, or the admin
// password changed elsewhere): `onLoggedOut` takes the page back to the
// login form.

import { signal } from "@preact/signals";

export class ApiError extends Error {
  status: number;
  constructor(status: number, msg: string) {
    super(msg);
    this.status = status;
  }
}

/** Set when a call was refused for want of a login. */
export const loggedOut = signal(false);

function url(path: string): string {
  return location.pathname.replace(/[^/]*$/, "") + path;
}

export async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const r = await fetch(url(path), {
    method,
    headers: body === undefined ? {} : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = (await r.json().catch(() => ({}))) as T & { error?: string };
  if (!r.ok) {
    if (r.status === 401 && path.startsWith("api/admin/")) loggedOut.value = true;
    throw new ApiError(r.status, data.error ?? `${method} ${path}: ${r.status}`);
  }
  return data;
}

export const get = <T>(path: string) => call<T>("GET", path);

/** PUT a file (`ctype`; text or a Blob), the answer as JSON. */
export async function putText<T>(path: string, text: string | Blob, ctype: string): Promise<T> {
  const r = await fetch(url(path), { method: "PUT", headers: { "Content-Type": ctype }, body: text });
  const data = (await r.json().catch(() => ({}))) as T & { error?: string };
  if (!r.ok) {
    if (r.status === 401) loggedOut.value = true;
    throw new ApiError(r.status, data.error ?? `PUT ${path}: ${r.status}`);
  }
  return data;
}

/** URL of a server path, for links (downloads). */
export const href = url;

export interface Auth {
  role: "admin" | "listener" | null;
  admin_password: boolean;
  listener_password: boolean;
}

export interface Changes {
  live: boolean;
  restart: string[];
}

export interface Session {
  id: number;
  ip: string;
  class: string;
  since: number;
  hz: number | null;
  mode: string | null;
  share: boolean | null;
  channel: number | null;
  waiting: number | null;
  listen: number | null;
  audio_drops: number;
  wf_drops: number;
  /** The API token it came with (its name). */
  token?: string | null;
}

/** An API token, as the admin API lists it (never the secret). */
export interface ApiToken {
  name: string;
  scope: "read" | "listen" | "admin";
  created: number;
  expires: number | null;
  unlimited: boolean;
}

export interface LeaseRow {
  id: number;
  class: string;
  label: string;
  hz: number;
  channel: number | null;
  waiting: number | null;
}

export interface Stats {
  sessions: number;
  threads: { name: string; cpu_s: number; cpu_pct: number | null }[];
  pool: { jobs: number; busy_s: number; rx_dropped: number; wf_dropped: number; shed: number }[];
  wf_views: { hz: number; decim: number; fps: number; slot: number; shared: boolean; sessions: number[] }[];
  hw: {
    adc_overloads: number;
    clock_ppm: number;
    hw_rate_ok: boolean;
    rx_frames: number;
    rx_lost_frames: number;
    /** The RF attenuator as set (an HPSDR client may have changed it),
     * and as configured. */
    atten_db: number;
    atten_cfg_db: number;
    /** The ADC's dither and PGA as configured (older servers: absent). */
    adc_dither?: boolean;
    adc_pga?: boolean;
  };
}

export interface SkimBand {
  mode: string;
  dial: number;
  band: string;
  hours: string;
  enabled: boolean;
  running: boolean;
  granted?: boolean;
  slots?: number;
  spots?: number;
  cut_short?: number;
  dropped?: number;
  cpu_s?: number;
  cpu_per_slot_s?: number;
  last_slot?: number | null;
}

export interface Skimmers {
  available: boolean;
  live?: boolean;
  callsign?: string;
  /** In use: gpsd's once it has one, else the configured one. */
  locator?: string;
  gpsd?: {
    server: string;
    connected: boolean;
    mode: number;
    locator: string | null;
    last_fix: number | null;
    last_error: string | null;
  } | null;
  bands?: SkimBand[];
  pskreporter?: {
    enabled: boolean;
    pending: number;
    datagrams: number;
    reports: number;
    skipped_not_live: number;
    skipped_recent: number;
    skipped_unconfirmed?: number;
    last_sent: number | null;
    last_error: string | null;
  } | null;
  wsprnet?: {
    enabled: boolean;
    pending: number;
    sent: number;
    failed: number;
    skipped_not_live: number;
    last_sent: number | null;
    last_reply: string | null;
    last_error: string | null;
  } | null;
}

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

export interface ConfigView {
  path: string | null;
  writable: boolean;
  file: { [k: string]: Json };
  /** What the file has that the server can't use (left out), in English. */
  warnings?: string[];
  running: { [k: string]: Json };
  auth: { admin_password: boolean; listener_password: boolean };
}

export interface UpdateSlot {
  name: string;
  bootname: string | null;
  state: string | null;
  boot_status: string | null;
  version: string | null;
  installed: string | null;
}

export interface Release {
  version: string;
  name: string;
  published: string;
  url: string;
  size: number;
  page: string;
  notes: string;
  prerelease: boolean;
}

/** `GET /api/admin/update`: OS updates (RAUC). */
export interface UpdateView {
  available: boolean;
  why: string | null;
  enabled: boolean;
  check_hours: number;
  current: string | null;
  booted: string | null;
  slots: UpdateSlot[];
  status_error: string | null;
  latest: Release | null;
  newer: boolean;
  checked: number | null;
  check_error: string | null;
  install: {
    phase: "idle" | "running" | "done" | "failed";
    version: string;
    percent: number;
    step: string;
    started: number;
    ended: number;
    error: string;
    log: string[];
  };
}
