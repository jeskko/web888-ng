// SPDX-License-Identifier: GPL-3.0-or-later
// App state (Preact signals) and the actions that change it. The server's
// `state` message is authoritative; actions update the local copy at once
// (optimistic) and send the request.

import { batch, computed, effect, signal, type Signal } from "@preact/signals";
import { t } from "./i18n.ts";
import { Player, type PlayerStats } from "./audio/player.ts";
import { Awake, AWAKE_MODES, type AwakeMode } from "./awake.ts";
import { bandOf, type Band } from "./bands.ts";
import { clamp, formatKhz, PBT_MAX, pbtEdges, setShownOffset, shownOffset, snapFor, stepFor } from "./fmt.ts";
import { formatHash, parseHash } from "./hash.ts";
import { Conn, wsUrl, type ConnState } from "./net.ts";
import { apiUrl } from "./url.ts";
import type { AudioFrame, AudioReq, Codec, IqFrame, Limits, Mode, RadioInfo, SkimMark, Spot, State, Status, UserMark, WfLine, WfReq } from "./proto.ts";
import { OpusDec } from "./audio/codec.ts";
import { NeuralNr, NN_RATE, nnModels, type NnKind, type NnModel } from "./audio/nrnet.ts";
import { AM_MODES, FLAG_GAP, FLAG_I16, FLAG_MULAW, FLAG_OVERLOAD, MODES, NAME_MAX, wfSpan } from "./proto.ts";
import { addSpots, type SpotSource } from "./spots.ts";
import type { DxMapSpot, Layer, MapPoint } from "./map.ts";
import { JTTY_KEEP, JTTY_PASSBAND, JttyFeed, toRows, type JttyDecode, type JttyRow } from "./jtty.ts";
import { applyRun, audioBand, rfOf, type CwRun, type CwSignal } from "./cw.ts";
import { applyFsk, RTTY_AUDIO, type FskRun, type FskSignal } from "./rtty.ts";
import { applyPsk, type PskRun, type PskSignal } from "./psk.ts";
import { applyDgps, type DgpsBeacon, type DgpsRun } from "./dgps.ts";
import { DRM_HALF, DRM_RATE, drmPart, type DrmStatus } from "./drm.ts";
import { applyFreedv, FREEDV_RATE, freedvStatus, type FreedvOver, type FreedvStatus } from "./freedv.ts";
import { applyAle, type AleMsg, type AleRun } from "./ale.ts";
import { addData, type DataFrame } from "./framedata.ts";
import { applyPacket, packetData, PACKET_MIDDLE, type PacketRun, type PacketStation } from "./packet.ts";
import { applyPactor, type PactorCall, type PactorRun } from "./pactor.ts";
import { applyVara, VARA_NONE, varaData, type VaraHeard, type VaraRun } from "./vara.ts";
import { applyHfdl, hfdlCentre, hfdlChannels, hfdlSymbols, type HfdlMsg, type HfdlRun, type HfdlStation, type HfdlSymbols } from "./hfdl.ts";
import type { SymDecoder } from "./symbols.ts";
import { applyJs8, JS8_SUBMODES, type Js8Msg, type Js8Result } from "./js8.ts";
import { applyImg, FAX_OFFSET, type ImgRun, type ImgState } from "./img.ts";
import { DIGI_KEEP, DIGI_RATE, MODES as DIGI_MODES, SampleClock, ServerClock, Slotter, budgetMs, toRows as digiRowsOf } from "./digi.ts";
import type { DigiMode, DigiResult, DigiRow } from "./digi.ts";
import { toSigRows, type SigClass, type SigRow, type SigRun, addRsid, type RsidRow, type RsidRun } from "./sigid.ts";
import { BIN_HALF, BIN_STEP, named, newSkim, nextHop, shown, visit, type SkimShown } from "./sigskim.ts";
import { askPlan, describe as describeSig, type Desc, type SigAn } from "./sigdesc.ts";
import { applySeconds, minuteUtc, TC_KEEP, TC_STATIONS, tcLabel, tcPlan, tcTuning, type TcMinute, type TcRun } from "./timecode.ts";
import { design, stereoSpec } from "./audio/stereo.ts";
import { IqRecorder, REC_FORMATS, REC_MAX_S, type RecFormat } from "./iqrec.ts";
import { AREC_MAX_S, AudioRecorder } from "./audiorec.ts";
import { TuneSync, ViewSync } from "./tunesync.ts";
import { retire } from "./rows.ts";
import { RESUME_ID, resumeMsgs, resumeState } from "./resume.ts";
import { WHEEL_STEPS } from "./wheel.ts";
import { isPalette, type Palette } from "./view/colormap.ts";
import { asMemory, asTuning, cleanMemName, merge, parseMemories, remove, store, type Memory, type Tuning } from "./memories.ts";
import { covered, fetchRange, LABEL_MAX_SPAN, parseSources, tuneTo, type BandPlan, type FreqMarker } from "./markers.ts";

export const conn = signal<ConnState>("connecting");
/** The receiver wants its listener password (and we have no login). */
export const needLogin = signal(false);
export const loginError = signal("");
export const connNote = signal("");
export const radio = signal<RadioInfo | null>(null);
export const limits = signal<Limits | null>(null);
export const server = signal("");
export const st = signal<State | null>(null);
export const sessionId = signal<number | null>(null);
/** The session's receiver: granted, or waiting at `position` in the queue. */
export const lease = signal<{ granted: boolean; position: number } | null>(null);
/** The other users (the sharing ones with their frequency). */
export const users = signal<UserMark[]>([]);
/** This user's callsign or nickname (remembered in this browser). */
export const myName = signal(load("name") ?? "");
/** The user list is open. */
export const usersOpen = signal(false);
/** The server's skimmers (background decoders). */
export const skimmers = signal<SkimMark[]>([]);
/** The server runs skimmers; their spots, oldest first. */
export const spotsAvail = signal(false);
export const spots = signal<Spot[]>([]);
/** The spot list is open (remembered in this browser). */
export const spotsOpen = signal(load("spotsOpen") === "1");
/** The next spots message holds the recent spots (after a hello). */
let spotsFresh = false;
/** A passing message from the server (e.g. listening along ended). */
export const notice = signal("");
export const status = signal<Status | null>(null);
export const latencyMs = signal<number | null>(null);
export const rssi = signal(-200);
/** Time (ms) of the last ADC overload seen in audio frames. */
export const overloadAt = signal(-Infinity);
export const audioGaps = signal(0);
export const player = new Player();
export const audioOn = signal(false);
export const audioStats = signal<PlayerStats | null>(null);
export const audioError = signal("");
export const volume = signal(0.7);
export const muted = signal(false);
/** Pseudo-stereo in USB, LSB and CW (remembered in this browser). */
export const stereo = signal(load("stereo") === "1");
/** Tuning step (Hz; 0: the mode's own), remembered in this browser. */
export const tuneStep = signal(Number(load("step")) || 0);
/** The phone's VFO wheel resolution (Hz), remembered in this browser. */
export const wheelStep = signal(WHEEL_STEPS.includes(Number(load("wheel"))) ? Number(load("wheel")) : 1000);
let audioRate = 12000;
/** The audio rates the server offers this session. */
export const audioRates = signal<number[]>([12000]);
/** Waterfall colour range (dB); `auto` follows the noise floor. */
export const range = signal({ min: -130, max: -60, auto: true });

/** Waterfall consumers (canvas views) register here. */
type LineSink = (l: WfLine) => void;
const sinks: LineSink[] = [];
export function onLine(f: LineSink): () => void {
  sinks.push(f);
  return () => {
    const k = sinks.indexOf(f);
    if (k >= 0) sinks.splice(k, 1);
  };
}

/** A per-browser setting, when the browser lets us keep one. */
export function load(key: string): string | null {
  try {
    return localStorage.getItem(`web888.${key}`);
  } catch {
    return null;
  }
}
export function save(key: string, v: string): void {
  try {
    localStorage.setItem(`web888.${key}`, v);
  } catch {
    // not kept: fine
  }
}

let link: Conn | null = null;
/** The last session's state, until the new one's first (`resume.ts`). */
let resumeFrom: State | null = null;
/** Its settings are sent, the state with all of them isn't here yet. */
let resuming = false;
/** Hash state to apply once the server said hello. */
let pendingHash = parseHash(location.hash);

/** URL of a server path next to the page. */
export function api(path: string): string {
  return apiUrl(path);
}

/** Does the receiver want a password we haven't given? */
/** Receivers open to visitors without the password, while this page is
 * one (0: logged in, an open receiver, or no visitors let in). */
export const guestOpen = signal(0);

/** Whether a login is needed: the receiver has a password and we have
 * no login; visitors may still listen if it leaves receivers open.
 * null: no answer (the server isn't there; the connection retries). */
async function loginNeeded(): Promise<{ need: boolean; open: number } | null> {
  try {
    const r = await fetch(api("api/auth"));
    const a = (await r.json()) as { role: string | null; listener_password: boolean; open_channels?: number };
    return { need: a.listener_password && a.role === null, open: a.open_channels ?? 0 };
  } catch {
    return null;
  }
}

/** Ask for the password first if the receiver has one (unless it leaves
 * receivers open to visitors), then connect. */
export async function start(): Promise<void> {
  const { need, open } = (await loginNeeded()) ?? { need: false, open: 0 };
  guestOpen.value = need ? open : 0;
  if (need && open === 0) askLogin();
  else connect();
}

/** A visitor asks to log in (for any receiver, not only the open ones). */
export function guestLogin(): void {
  needLogin.value = true;
}

/** ... and changes their mind. */
export function cancelLogin(): void {
  needLogin.value = false;
  loginError.value = "";
}

function askLogin(): void {
  batch(() => {
    needLogin.value = true;
    conn.value = "closed";
    connNote.value = t("password needed");
  });
}

export async function login(password: string): Promise<void> {
  loginError.value = "";
  const r = await fetch(api("api/login"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ password }),
  });
  if (r.ok) {
    batch(() => {
      needLogin.value = false;
      guestOpen.value = 0;
    });
    // a visitor's session gives way to one with the login
    if (link) {
      link.stop();
      link.connect();
    } else connect();
    return;
  }
  const body = (await r.json().catch(() => ({}))) as { error?: string };
  loginError.value = body.error ?? t("login failed ({status})", { status: r.status });
}

export function connect(): void {
  link = new Conn(wsUrl(location), {
    onState(s, why, opened) {
      conn.value = s;
      // a refusal keeps the server's reason (its "busy" message came first)
      if (!(s === "busy" && !why)) connNote.value = why ?? "";
      // refused: the password changed, or the login expired
      if (s === "closed" && !opened) {
        void loginNeeded().then((a) => {
          if (!a) return;
          guestOpen.value = a.need ? a.open : 0;
          if (a.need && a.open === 0) {
            link?.stop();
            askLogin();
          }
        });
      }
    },
    onMessage(m) {
      switch (m.type) {
        case "hello":
          resumeFrom = st.value;
          resuming = false;
          batch(() => {
            setShownOffset(m.radio.freq_offset_hz ?? 0);
            radio.value = m.radio;
            limits.value = m.limits;
            server.value = m.server;
            sessionId.value = m.session;
            spotsAvail.value = !!m.spots;
            wideAvail.value = !!m.wide;
            serverFeatures.value = m.features ?? [];
            timebase.value = null;
          });
          wideAsked = null; // a new session: ask again
          wideSync();
          audioRate = m.audio_rate;
          audioRates.value = m.audio_rates ?? [m.audio_rate];
          serverCodecs.value = m.codecs ?? ["pcm16"];
          packAsked = false; // a new session: its view starts unpacked
          if (myName.value) link?.send({ type: "name", name: myName.value });
          if (m.spots) {
            spotsFresh = true;
            link?.send({ type: "spots", on: true });
          }
          break;
        case "state": {
          const { type: _, id, ...s } = m;
          const r = radio.value;
          if (resumeFrom && r) {
            // a new session: on with the settings of the one before
            const back = resumeState(resumeFrom, s, r);
            resumeFrom = null;
            resuming = true;
            const now = performance.now();
            tunes.note(back.hz, now);
            views.note(back.wf, now);
            for (const msg of resumeMsgs(back)) link?.send(msg);
            st.value = back;
            saveHash();
            break;
          }
          // the answers on the way to them: half the old settings
          if (resuming && id !== RESUME_ID) break;
          resuming = false;
          const first = st.value === null;
          // an answer to an earlier tune must not put the dial back
          s.hz = tunes.settle(s.hz, performance.now());
          // nor an answer to an earlier view the view (a drag)
          s.wf = views.settle(s.wf, st.value?.wf, performance.now());
          st.value = s;
          if (first) applyHash();
          saveHash();
          break;
        }
        case "status": {
          const { type: _, ...s } = m;
          status.value = s;
          break;
        }
        case "lease":
          lease.value = { granted: m.granted, position: m.position };
          break;
        case "users":
          users.value = m.users;
          break;
        case "skimmers":
          skimmers.value = m.skimmers;
          break;
        case "spots": {
          // on air (a converter's offset added): to the receiver's own
          const off = shownOffset();
          const got = off ? m.spots.map((p) => ({ ...p, dial: p.dial - off, hz: p.hz - off })) : m.spots;
          spots.value = spotsFresh ? got : addSpots(spots.value, got);
          spotsFresh = false;
          break;
        }
        case "busy":
          connNote.value = m.msg;
          break;
        case "timebase":
          timebase.value = { source: m.source, uncertainty: m.uncertainty, adc_ppm: m.adc_ppm };
          break;
        case "error":
          if (m.id === RESUME_ID) resuming = false;
          console.warn("web888d:", m.msg);
          showNotice(m.msg);
          break;
      }
    },
    onAudio(f: AudioFrame) {
      audioBytes += f.bytes;
      if (f.packet) {
        const pcm = opusDec.value?.decode(f.packet, f.samples, f.rate, f.stereo);
        if (!pcm) return;
        f.pcm = pcm;
      } else opusDec.value?.reset();
      opusRelieved.value = !f.packet && codecNow.value === "opus" && st.value?.codec === "opus" && (f.flags & FLAG_MULAW) !== 0;
      rssi.value = f.rssi;
      if (f.flags & FLAG_OVERLOAD) overloadAt.value = performance.now();
      if (f.flags & FLAG_GAP) audioGaps.value++;
      jttyAudio(f); // first: the player hands the samples to the worklet
      if (!cwWideNow()) cwAudio(f);
      if (!rttyWideNow()) rttyAudio(f);
      pskAudio(f);
      if (!dgpsWideNow()) dgpsAudio(f);
      tcAudio(f);
      hfdlAudio(f);
      aleAudio(f);
      varaAudio(f);
      packetAudio(f);
      pactorAudio(f);
      js8Audio(f);
      imgAudio(f);
      digiAudio(f);
      sigAudio(f);
      recAudio(f);
      for (const t of audioTaps) t(f);
      // the decoders above took the raw audio; the ears may get it cleaned,
      // or as FreeDV's or DRM's decoder gives it back
      if (!freedvAudio(f) && !drmAudio(f)) player.push(nnApply(f), f.rate, f.stereo);
    },
    onIq(f: IqFrame) {
      if (wideCentre.value !== f.centre) wideCentre.value = f.centre;
      skimIq(f); // first: the others may take the samples' buffer
      recIq(f);
      for (const g of iqTaps) g(f);
      // each worker takes its samples' buffer: copies for all but the last
      const takers = [cwWideNow() && cwIq, rttyWideNow() && rttyIq, dgpsWideNow() && dgpsIq].filter((x) => x !== false);
      takers.forEach((g, i) => g(f, i < takers.length - 1 ? f.iq.slice() : f.iq));
    },
    onWf(l) {
      wfBytes += l.bytes;
      serverClock.observe(l.time / 1000, Date.now() / 1000);
      for (const s of sinks) s(l);
    },
    onLatency(ms) {
      latencyMs.value = ms;
    },
  });
  link.connect();
  player.onStats = (s) => (audioStats.value = s);
}

export function reconnect(): void {
  link?.connect();
}

function applyHash(): void {
  const h = pendingHash;
  pendingHash = {};
  if (h.mode) setMode(h.mode);
  if (h.hz !== undefined) tune(h.hz);
  const s = st.value;
  if (s && (h.decim !== undefined || h.centerHz !== undefined)) {
    setView({ ...s.wf, decim: h.decim ?? s.wf.decim, center_hz: h.centerHz ?? s.wf.center_hz });
  }
}

let hashTimer: number | undefined;
function saveHash(): void {
  clearTimeout(hashTimer);
  hashTimer = window.setTimeout(() => {
    const s = st.value;
    if (!s) return;
    history.replaceState(null, "", formatHash({ hz: s.hz, mode: s.mode, decim: s.wf.decim, centerHz: s.wf.center_hz }));
    document.title = `${formatKhz(s.hz)} kHz ${s.mode.toUpperCase()} - web888d`;
  }, 300);
}

function update(p: Partial<State>): void {
  if (st.value) st.value = { ...st.value, ...p };
}

let noticeTimer: number | undefined;
function showNotice(msg: string): void {
  notice.value = msg;
  clearTimeout(noticeTimer);
  noticeTimer = window.setTimeout(() => (notice.value = ""), 6000);
}

const tunes = new TuneSync();
const views = new ViewSync();

/** Tune our own receiver (this ends listening along). */
export function tune(hz: number): void {
  const r = radio.value;
  if (r) hz = clamp(hz, r.rf_lo, r.rf_hi);
  hz = Math.round(hz);
  update({ hz, listen: null });
  tunes.note(hz, performance.now());
  link?.send({ type: "tune", hz });
}

/** Show our frequency to others and let them listen along, or not. */
export function setShare(on: boolean): void {
  update({ share: on });
  link?.send({ type: "share", on });
}

/** Listen along to another user (while waiting for our own receiver). */
export function listenTo(user: number | null): void {
  link?.send({ type: "listen", user });
}

/** A user with a marker: sharing, with a receiver (can be followed). */
export function followable(m: UserMark): m is UserMark & { hz: number; mode: Mode } {
  return m.hz !== undefined && m.mode !== undefined && m.rx;
}

/** A user (marker or list entry) was clicked: listen along while we have
 * no receiver, else tune to their frequency and mode. */
export function pickUser(m: UserMark): void {
  if (!followable(m)) return;
  if (lease.value?.granted) {
    if (st.value?.mode !== m.mode) setMode(m.mode);
    tuneInView(m.hz);
  } else {
    listenTo(m.id);
  }
}

/** Trimmed, inner whitespace collapsed, at most NAME_MAX characters (as
 * the server keeps it). */
export function cleanName(s: string): string {
  return [...s.trim().replace(/\s+/g, " ").replace(/\p{Cc}/gu, "")].slice(0, NAME_MAX).join("");
}

export function setName(name: string): void {
  name = cleanName(name);
  myName.value = name;
  save("name", name);
  update({ name });
  link?.send({ type: "name", name });
}

export function setTuneStep(step: number): void {
  tuneStep.value = step;
  save("step", String(step));
}

export function setWheelStep(step: number): void {
  wheelStep.value = step;
  save("wheel", String(step));
}

/** The phone's band picker: where we were on the band we leave is
 * remembered (frequency and mode), and the band we go to comes back
 * as it was left, or at its usual place. */
export function goBand(b: Band): void {
  const s = st.value;
  if (s) {
    const here = bandOf(s.hz);
    if (here) save(`band.${here.name}`, `${Math.round(s.hz)}:${s.mode}`);
  }
  const [hz, mode] = (load(`band.${b.name}`) ?? "").split(":");
  const f = Number(hz);
  const known = f >= b.lo && f <= b.hi && (MODES as string[]).includes(mode);
  const to = known ? f : b.hz;
  setMode(known ? (mode as Mode) : b.mode);
  tune(to);
  // from a wide view (a band is a few hundred kHz) to one around the dial
  const w = st.value?.wf;
  if (w) setView({ ...w, decim: w.decim < 128 ? 512 : w.decim, center_hz: to });
}

/** Tune, and bring the waterfall along when the dial is leaving its
 * view (the phone's wheel, steps and keypad, a frequency typed in). */
export function tuneInView(hz: number): void {
  tune(hz);
  const s = st.value;
  const r = radio.value;
  if (!s || !r) return;
  const span = wfSpan(r.adc_hz, s.wf.decim);
  if (Math.abs(s.hz - s.wf.center_hz) > 0.4 * span) setView({ ...s.wf, center_hz: s.hz });
}

/** Centre the waterfall on `mid` unless it is in view with `half` Hz on
 * each side: what a pick from any list ends with. */
function showAt(mid: number, half: number): void {
  const v = st.value?.wf;
  const r = radio.value;
  if (!v || !r) return;
  if (Math.abs(mid - v.center_hz) > 0.45 * wfSpan(r.adc_hz, v.decim) - half) setView({ ...v, center_hz: mid });
}

/** The keys' and wheel's step, and where a click lands, for `mode`. */
export function stepOf(mode: Mode): number {
  return tuneStep.value || stepFor(mode);
}
export function snapOf(mode: Mode): number {
  return tuneStep.value || snapFor(mode);
}

export function setStereo(on: boolean): void {
  stereo.value = on;
  save("stereo", on ? "1" : "0");
}

// the stereo filters follow the mode and passband (redesigned only when
// they change: a design takes a few ms)
let stereoKey = "";
effect(() => {
  const s = st.value;
  const spec = s && stereo.value ? stereoSpec(s.mode, s.lo, s.hi, s.pitch, s.audio_rate ?? audioRate) : null;
  const key = spec ? JSON.stringify(spec) : "";
  if (key === stereoKey) return;
  stereoKey = key;
  player.setStereo(spec ? design(spec) : null);
});

// ---------------------------------------------------------------- JTTY

/** JTTY decoding of this receiver's audio, in this browser (remembered). */
export const jttyOn = signal(load("jtty") === "1");
export const jttyRows = signal<JttyRow[]>([]);
export const jttyError = signal("");
let jttyWorker: Worker | null = null;
const jttyFeed = new JttyFeed();
/** A decoder's worker; its panel says when it breaks down (its code didn't
 * arrive, or its WebAssembly stopped: it would stay silent for good). */
function decoder(file: string, error: Signal<string>): Worker {
  error.value = "";
  const w = new Worker(file, { type: "module" });
  w.onerror = (e) => {
    error.value = t("The decoder stopped ({why}). Turn it off and on again.", { why: e.message || file });
  };
  return w;
}

/** Dial, mode and listen-along of the decoder's stream; a change resets it
 * (`jttyGen` tells its late results from the new stream's). */
let jttyKey = "";
let jttyDial = 0;
let jttyFed = 0;
let jttyGen = 0;

function jttyStart(): Worker {
  const w = decoder("jtty-worker.js", jttyError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { decodes?: JttyDecode[]; gen?: number; error?: string };
    if (d.error) jttyError.value = d.error;
    if (!d.decodes || d.gen !== jttyGen) return;
    const rows = toRows(d.decodes, jttyDial, jttyFed, Date.now() / 1000);
    const all = jttyRows.value.concat(rows);
    jttyRows.value = all.length > JTTY_KEEP ? all.slice(all.length - JTTY_KEEP) : all;
  };
  return w;
}

function jttyAudio(f: AudioFrame): void {
  const s = st.value;
  if (!jttyOn.value || !s) return;
  jttyWorker ??= jttyStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== jttyKey) {
    jttyKey = key;
    jttyDial = s.hz;
    jttyFed = 0;
    jttyGen++;
    jttyWorker.postMessage({ reset: true });
  }
  // the signal's tones go up in frequency in USB only
  if (s.mode !== "usb") return;
  const pcm = jttyFeed.push(f.pcm, f.rate, f.stereo);
  jttyFed += pcm.length;
  jttyWorker.postMessage({ pcm, gen: jttyGen }, [pcm.buffer]);
}

export function setJtty(on: boolean): void {
  jttyOn.value = on;
  save("jtty", on ? "1" : "0");
  if (!on && jttyWorker) {
    jttyWorker.terminate();
    jttyWorker = null;
    jttyKey = "";
  }
}

/** A JTTY dial frequency was picked: USB with the decoder's passband, the
 * signals in view. */
export function pickJtty(dial: number): void {
  tune(dial);
  setModePassband("usb", JTTY_PASSBAND.lo, JTTY_PASSBAND.hi);
  showAt(dial + 1600, 1600);
}

// ----------------------------------------------------------------- CW

/** CW decoding of every keyed carrier in this receiver's passband, in
 * this browser (remembered). */
export const cwOn = signal(load("cw") === "1");
export const cwSignals = signal<CwSignal[]>([]);
/** The text from the neural decoder instead of the classical one (the
 * default: it reads weaker and rougher signals). */
export const cwNeural = signal(load("cwNeural") !== "0");
export const cwError = signal("");
let cwWorker: Worker | null = null;
const cwFeed = new JttyFeed();
/** Dial, mode and listen-along of the skimmer's stream (a change resets
 * it; `cwGen` tells late results from the new stream's), and the band it
 * searches. */
let cwKey = "";
let cwBand = "";
let cwGen = 0;
let cwRf: (hz: number) => number = (hz) => hz;

function cwStart(): Worker {
  const w = decoder("cw-worker.js", cwError);
  w.postMessage({ neural: cwNeural.value });
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: CwRun; gen?: number; error?: string };
    if (d.error) cwError.value = d.error;
    if (!d.run || d.gen !== cwGen) return;
    cwSignals.value = applyRun(cwSignals.value, d.run, Date.now() / 1000, cwRf);
  };
  return w;
}

function cwAudio(f: AudioFrame): void {
  const s = st.value;
  if (!cwOn.value || !s) return;
  const band = audioBand(s.mode, s.lo, s.hi, s.pitch);
  if (!band) return;
  cwWorker ??= cwStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== cwKey) {
    cwKey = key;
    cwGen++;
    const { mode, hz, pitch } = s;
    cwRf = (a) => rfOf(mode, hz, pitch, a);
    cwSignals.value = retire(cwSignals.value.filter((x) => !x.active));
    cwBand = "";
    cwWorker.postMessage({ wide: null });
  }
  const b = `${band.lo}|${band.hi}`;
  if (b !== cwBand) {
    cwBand = b;
    cwWorker.postMessage({ band: [band.lo, band.hi] });
  }
  const pcm = cwFeed.push(f.pcm, f.rate, f.stereo);
  cwWorker.postMessage({ pcm, gen: cwGen }, [pcm.buffer]);
}

export function setCw(on: boolean): void {
  cwOn.value = on;
  save("cw", on ? "1" : "0");
  if (!on && cwWorker) {
    cwWorker.terminate();
    cwWorker = null;
    cwKey = "";
    cwBand = "";
  }
}

/** A decoded signal was picked: CW mode on it (it then sounds at the
 * pitch). */
export function pickCw(rf: number): void {
  const s = st.value;
  if (!s) return;
  if (s.mode !== "cw") setMode("cw");
  tuneInView(rf);
}

export function setCwNeural(on: boolean): void {
  cwNeural.value = on;
  save("cwNeural", on ? "1" : "0");
  cwWorker?.postMessage({ neural: on });
}

export function clearCw(): void {
  cwSignals.value = cwSignals.value.filter((x) => x.active).map((x) => ({ ...x, text: "" }));
}

// ------------------------------------------------- wide IQ (the skimmers)

/** The server can send wide IQ (a channelizer bin, `wideiq.rs`). */
export const wideAvail = signal(false);
/** The CW and RTTY skimmers read the bin instead of the audio. */
export const cwWide = signal(load("cwWide") === "1");
export const rttyWide = signal(load("rttyWide") === "1");
export const dgpsWide = signal(load("dgpsWide") === "1");
/** The bin being received (its centre, Hz), or null. */
export const wideCentre = signal<number | null>(null);
/** The part of a bin skimmed (Hz from its centre; it's clean to ±21). */
export const WIDE_HALF = 20_000;
/** The dial the bin was last asked for (null: not asked). */
let wideAsked: number | null = null;

function cwWideNow(): boolean {
  return wideAvail.value && cwOn.value && cwWide.value;
}
function rttyWideNow(): boolean {
  return wideAvail.value && rttyOn.value && rttyWide.value;
}
function dgpsWideNow(): boolean {
  return wideAvail.value && dgpsOn.value && dgpsWide.value;
}

function dopWideNow(): boolean {
  return wideAvail.value && dopOn.value;
}

/** The Doppler panel is open (remembered). */
export const dopOn = signal(load("doppler") === "1");
export function setDop(on: boolean): void {
  dopOn.value = on;
  save("doppler", on ? "1" : "0");
}
const iqTaps = new Set<(f: IqFrame) => void>();
/** The wide IQ as it comes (not to be kept: others take the buffer);
 * the function returned ends it. */
export function tapIq(f: (f: IqFrame) => void): () => void {
  iqTaps.add(f);
  return () => iqTaps.delete(f);
}

/** The sample width last asked for. */
let wideBits: 8 | 16 = 8;

/** Ask for wide IQ while a skimmer or a recording wants it (again when the
 * dial leaves the bin's middle 30 kHz, but not while recording: the
 * recording keeps its bin), stop when none does. 16-bit while recording,
 * and with the samples' times where the server gives them. */
function wideSync(): void {
  const others = cwWideNow() || rttyWideNow() || dgpsWideNow() || dopWideNow() || recorder !== null;
  const want = others || skimWant();
  const hz = st.value?.hz;
  if (!want) {
    if (wideAsked !== null) {
      link?.send({ type: "wide", on: false });
      wideAsked = null;
      wideCentre.value = null;
    }
    return;
  }
  if (hz === undefined) return;
  if (!others) {
    // the labeller alone: the bin it hops to (at once into the view
    // when the view has left it)
    const v = skimView();
    if (v && (skimTarget === null || skimTarget < v[0] - BIN_STEP || skimTarget > v[1] + BIN_STEP)) {
      skimTarget = nextHop(skim, v[0], v[1], hz, Date.now());
    }
    const at = skimTarget ?? hz;
    if (wideAsked !== at || wideBits !== 8) {
      wideAsked = at;
      wideBits = 8;
      link?.send({ type: "wide", on: true, hz: at, bits: 8 });
    }
    return;
  }
  const bits = recorder ? 16 : 8;
  const c = wideCentre.value ?? wideAsked;
  if (recorder && wideAsked !== null && bits === wideBits) return;
  if (wideAsked === null || c === null || bits !== wideBits || Math.abs(hz - c) > 15_000) {
    // a recording started on a stream keeps that stream's bin
    const at = recorder && c !== null && Math.abs(hz - c) <= 15_000 ? c : hz;
    wideAsked = at;
    wideBits = bits;
    const timed = recorder !== null && serverFeatures.value.includes("timestamps");
    link?.send({ type: "wide", on: true, hz: at, bits, ...(timed ? { timestamps: true } : {}) });
  }
}

/** Ask again: the server refuses a stream while all are in use. */
export function wideAgain(): void {
  if (recorder) return;
  wideAsked = null;
  wideSync();
}

// ------------------------------------------------- IQ recording

/** The recording under way: its bin, length, samples lost (null: none). */
export const iqRec = signal<{ centre: number; rate: number; seconds: number; lost: number; maxS: number } | null>(null);
/** The last recording's file name, or why it failed. */
export const iqRecDone = signal("");
export const iqRecFormat = signal<RecFormat>(REC_FORMATS.find((f) => f === load("iqRecFormat")) ?? "cs16");
let recorder: IqRecorder | null = null;

export function setIqRecFormat(f: RecFormat): void {
  iqRecFormat.value = f;
  save("iqRecFormat", f);
}

/** Record the bin around the dial for up to `maxS` seconds. */
export function startIqRec(maxS: number): void {
  if (!wideAvail.value || recorder) return;
  recorder = new IqRecorder(Date.now(), Math.min(maxS, REC_MAX_S));
  iqRecDone.value = "";
  iqRec.value = { centre: 0, rate: 0, seconds: 0, lost: 0, maxS: recorder.maxS };
  wideSync();
}

/** Stop; `keep`: save what was recorded as a file. */
export function stopIqRec(keep = true): void {
  const r = recorder;
  if (!r) return;
  recorder = null;
  iqRec.value = null;
  wideSync();
  if (!keep) return;
  if (r.samples === 0) {
    iqRecDone.value = t("nothing was received");
    return;
  }
  const rd = radio.value;
  const hw = `${server.value || "web888d"}${rd ? ` (${rd.backend}, ${rd.variant})` : ""}`;
  const { bytes, name } = r.file(iqRecFormat.value, timebase.value, hw);
  const url = URL.createObjectURL(new Blob([bytes as BlobPart], { type: "application/octet-stream" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  const lost = r.lost ? t(", {s} s lost (zeros)", { s: (r.lost / r.rate).toFixed(2) }) : "";
  const when = r.captures[0]?.time !== undefined && timebase.value ? t(", times from {source}", { source: timebase.value.source }) : "";
  iqRecDone.value = t("{name} ({s} s{lost}{when})", { name, s: r.seconds.toFixed(1), lost, when });
}

function recIq(f: IqFrame): void {
  const r = recorder;
  // the 8-bit stream's last frames before the recording's own came
  if (!r || !(f.flags & FLAG_I16) || !r.push(f)) return;
  const v = iqRec.value;
  if (!v || r.full || v.centre === 0 || r.seconds - v.seconds >= 0.25 || r.lost !== v.lost)
    iqRec.value = { centre: r.centre, rate: r.rate, seconds: r.seconds, lost: r.lost, maxS: r.maxS };
  if (r.full) stopIqRec();
}
export function setCwWide(on: boolean): void {
  cwWide.value = on;
  save("cwWide", on ? "1" : "0");
  cwKey = "";
}

export function setRttyWide(on: boolean): void {
  rttyWide.value = on;
  save("rttyWide", on ? "1" : "0");
  rttyKey = "";
}

function cwIq(f: IqFrame, iq: Float32Array): void {
  cwWorker ??= cwStart();
  const key = `wide|${f.centre}|${f.rate}`;
  if (key !== cwKey) {
    cwKey = key;
    cwBand = "";
    cwGen++;
    const c = f.centre;
    cwRf = (a) => c + a;
    cwSignals.value = retire(cwSignals.value.filter((x) => !x.active));
    cwWorker.postMessage({ wide: { rate: f.rate, lo: -WIDE_HALF, hi: WIDE_HALF } });
  }
  cwWorker.postMessage({ iq, gen: cwGen }, [iq.buffer]);
}

function rttyIq(f: IqFrame, iq: Float32Array): void {
  rttyWorker ??= rttyStart();
  const key = `wide|${f.centre}|${f.rate}`;
  if (key !== rttyKey) {
    rttyKey = key;
    rttyBand = "";
    rttyGen++;
    closeSym("rtty");
    const c = f.centre;
    rttyRf = (a) => c + a;
    rttySignals.value = retire(rttySignals.value.filter((x) => !x.active));
    rttyWorker.postMessage({ wide: { rate: f.rate, lo: -WIDE_HALF, hi: WIDE_HALF } });
  }
  rttyWorker.postMessage({ iq, gen: rttyGen }, [iq.buffer]);
}

// ------------------------------------------------------------ FSK / RTTY

/** FSK/RTTY decoding of every two-tone signal in this receiver's
 * passband, its parameters worked out, in this browser (remembered). */
export const rttyOn = signal(load("rtty") === "1");
export const rttySignals = signal<FskSignal[]>([]);
export const rttyError = signal("");
let rttyWorker: Worker | null = null;
const rttyFeed = new JttyFeed();
let rttyKey = "";
let rttyBand = "";
let rttyGen = 0;
let rttyRf: (hz: number) => number = (hz) => hz;

function rttyStart(): Worker {
  const w = decoder("rtty-worker.js", rttyError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: FskRun; gen?: number; error?: string; sym?: Float32Array; id?: number };
    if (d.error) rttyError.value = d.error;
    if (d.gen === rttyGen) gotSym("rtty", d);
    if (!d.run || d.gen !== rttyGen) return;
    rttySignals.value = applyFsk(rttySignals.value, d.run, Date.now() / 1000, rttyRf);
  };
  return w;
}

function rttyAudio(f: AudioFrame): void {
  const s = st.value;
  if (!rttyOn.value || !s) return;
  const band = audioBand(s.mode, s.lo, s.hi, s.pitch);
  if (!band) return;
  rttyWorker ??= rttyStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== rttyKey) {
    rttyKey = key;
    rttyGen++;
    closeSym("rtty");
    const { mode, hz, pitch } = s;
    rttyRf = (a) => rfOf(mode, hz, pitch, a);
    rttySignals.value = retire(rttySignals.value.filter((x) => !x.active));
    rttyBand = "";
    rttyWorker.postMessage({ wide: null });
  }
  const b = `${band.lo}|${band.hi}`;
  if (b !== rttyBand) {
    rttyBand = b;
    rttyWorker.postMessage({ band: [band.lo, band.hi] });
  }
  const pcm = rttyFeed.push(f.pcm, f.rate, f.stereo);
  rttyWorker.postMessage({ pcm, gen: rttyGen }, [pcm.buffer]);
}

export function setRtty(on: boolean): void {
  rttyOn.value = on;
  save("rtty", on ? "1" : "0");
  if (!on && rttyWorker) {
    closeSym("rtty");
    rttyWorker.terminate();
    rttyWorker = null;
    rttyKey = "";
    rttyBand = "";
  }
}

export function clearRtty(): void {
  rttySignals.value = rttySignals.value.filter((x) => x.active).map((x) => ({ ...x, text: "", weak: "" }));
}

/** A station was picked (the centre between its tones): USB with a 3 kHz
 * passband, the centre at RTTY_AUDIO, the signal in view. */
export function pickRtty(centre: number): void {
  const dial = centre - RTTY_AUDIO;
  tune(dial);
  setModePassband("usb", 300, 3300);
  showAt(centre, 2000);
}

// ------------------------------------------- label every signal

/** Every signal in the waterfall's view named on the spectrum: the
 * identifier over channelizer bins hopped across the view (sigskim.ts;
 * remembered). While a skimmer or a recording holds the bin, only that
 * bin is labelled. */
export const sigLabelsOn = signal(load("sigLabels") === "1");
/** The labels to draw (in the view). */
export const sigLabels = signal<SkimShown[]>([]);
/** Signals named a visit at most (~0.3-0.5 s each in a worker). */
const SKIM_NAMES = 8;
let skim = newSkim();
let skimWorker: Worker | null = null;
/** The frequency asked for (null: the dial), the bin coming. */
let skimTarget: number | null = null;
let skimBin: number | null = null;
/** Samples of this bin since the last look; 4.096 s held already. */
let skimHeld = 0;
let skimFull = false;
let skimBusy = false;
let skimSeq = 0;
/** The namings asked for this look: offset (Hz) -> label id. */
let skimAsked = new Map<number, number>();

/** Labelled only in a view this wide or narrower (Hz): ~34 bins, a few
 * minutes a sweep; wider, the names wouldn't fit either. */
export const SKIM_MAX_SPAN = 1_000_000;

function skimWant(): boolean {
  return sigLabelsOn.value && wideAvail.value && skimView() !== null;
}

/** The waterfall's view (Hz), null if wider than SKIM_MAX_SPAN. */
function skimView(): [number, number] | null {
  const s = st.value;
  const r = radio.value;
  if (!s || !r) return null;
  const span = wfSpan(r.adc_hz, s.wf.decim);
  if (span > SKIM_MAX_SPAN) return null;
  return [s.wf.center_hz - span / 2, s.wf.center_hz + span / 2];
}

function skimShow(): void {
  const v = skimView();
  sigLabels.value = v && sigLabelsOn.value ? shown(skim, v[0], v[1]) : [];
}

export function setSigLabels(on: boolean): void {
  sigLabelsOn.value = on;
  save("sigLabels", on ? "1" : "0");
  if (!on) {
    skimWorker?.terminate();
    skimWorker = null;
    skim = newSkim();
    skimTarget = skimBin = null;
    skimBusy = false;
  } else {
    const v = skimView();
    skimTarget = v ? nextHop(skim, v[0], v[1], st.value!.hz, Date.now()) : null;
  }
  skimShow();
  wideSync();
}

function skimStart(): Worker {
  const w = decoder("sigid-worker.js", sigError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { skimFound?: [number, number, number][] | null; skimTop?: [string, number][]; hz?: number; id?: number; error?: string };
    if (d.error) sigError.value = d.error;
    if (d.id !== skimSeq) return;
    if (d.skimFound !== undefined) {
      if (!d.skimFound || skimBin === null) {
        skimBusy = false;
        return;
      }
      const ids = visit(skim, skimBin, d.skimFound, Date.now(), SKIM_NAMES);
      skimShow();
      skimAsked = new Map();
      for (const id of ids) {
        const off = skim.labels.find((l) => l.id === id)!.rf - skimBin;
        skimAsked.set(off, id);
        w.postMessage({ skimId: off, id: skimSeq });
      }
      if (!ids.length) skimDone();
    } else if (d.skimTop && d.hz !== undefined) {
      const id = skimAsked.get(d.hz);
      skimAsked.delete(d.hz);
      if (id !== undefined) named(skim, id, d.skimTop, Date.now());
      skimShow();
      if (!skimAsked.size) skimDone();
    }
  };
  return w;
}

/** A look done: the next bin, unless another reader holds this one (a
 * view one bin wide stays: its next look in 2 s). */
function skimDone(): void {
  skimBusy = false;
  if (cwWideNow() || rttyWideNow() || dgpsWideNow() || dopWideNow() || recorder !== null) return;
  const v = skimView();
  const s = st.value;
  if (!v || !s) return;
  const next = nextHop(skim, v[0], v[1], s.hz, Date.now());
  if (next !== null && next !== skimTarget) {
    skimTarget = next;
    wideSync();
  }
}

/** The bin's samples: to the worker; a look once 4.1 s of this bin are
 * held (then every 2 s while it stays). */
function skimIq(f: IqFrame): void {
  if (!skimWant()) return;
  skimWorker ??= skimStart();
  if (f.centre !== skimBin) {
    skimBin = f.centre;
    skimHeld = 0;
    skimFull = false;
    skimSeq++; // a look under way was of the last bin
    skimBusy = false;
    skimWorker.postMessage({ iqReset: true });
  }
  const iq = f.iq.slice();
  // (counted before the buffer goes to the worker: it's empty after)
  skimHeld += iq.length / 2;
  skimWorker.postMessage({ iq, rate: f.rate }, [iq.buffer]);
  if (!skimBusy && skimHeld >= (skimFull ? 2 : 4.1) * f.rate) {
    skimBusy = true;
    skimHeld = 0;
    skimFull = true;
    skimWorker.postMessage({ skimFind: [-BIN_HALF, BIN_HALF], id: ++skimSeq });
  }
}

// the labels drawn follow the view
effect(() => {
  void st.value?.wf;
  void radio.value;
  skimShow();
});


// ------------------------------------------------------------ PSK31/63/125

/** The signal whose constellation or eye diagram is open (one at a time),
 * and its symbols as they come (symbols.ts). */
export const symOpen = signal<{ dec: SymDecoder; id: number } | null>(null);
export const symData = signal<Float32Array | null>(null);

export function openSym(o: { dec: SymDecoder; id: number } | null): void {
  const w = { psk: pskWorker, dgps: dgpsWorker, rtty: rttyWorker };
  const was = symOpen.value;
  if (was) w[was.dec]?.postMessage({ sym: null });
  symOpen.value = o;
  symData.value = null;
  if (o) w[o.dec]?.postMessage({ sym: o.id });
}

/** A decoder stopped, or its signals are others now: its diagram closes. */
function closeSym(dec: SymDecoder): void {
  if (symOpen.value?.dec === dec) openSym(null);
}

function gotSym(dec: SymDecoder, d: { sym?: Float32Array; id?: number }): void {
  if (d.sym && symOpen.value?.dec === dec && symOpen.value.id === d.id) symData.value = d.sym;
}

/** PSK31/63/125 decoding of every BPSK signal in this receiver's
 * passband, in this browser (remembered). */
export const pskOn = signal(load("psk") === "1");
export const pskSignals = signal<PskSignal[]>([]);
export const pskError = signal("");
let pskWorker: Worker | null = null;
const pskFeed = new JttyFeed();
let pskKey = "";
let pskBand = "";
let pskGen = 0;
let pskRf: (hz: number) => number = (hz) => hz;

function pskStart(): Worker {
  const w = decoder("psk-worker.js", pskError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: PskRun; gen?: number; error?: string; sym?: Float32Array; id?: number };
    if (d.error) pskError.value = d.error;
    if (d.gen === pskGen) gotSym("psk", d);
    if (!d.run || d.gen !== pskGen) return;
    pskSignals.value = applyPsk(pskSignals.value, d.run, Date.now() / 1000, pskRf);
  };
  return w;
}

function pskAudio(f: AudioFrame): void {
  const s = st.value;
  if (!pskOn.value || !s) return;
  const band = audioBand(s.mode, s.lo, s.hi, s.pitch);
  if (!band) return;
  pskWorker ??= pskStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== pskKey) {
    // retuned: a new stream
    pskKey = key;
    pskGen++;
    closeSym("psk");
    const { mode, hz, pitch } = s;
    pskRf = (a) => rfOf(mode, hz, pitch, a);
    pskSignals.value = retire(pskSignals.value.filter((x) => !x.active));
    pskBand = "";
    pskWorker.postMessage({ reset: true });
  }
  const b = `${band.lo}|${band.hi}`;
  if (b !== pskBand) {
    pskBand = b;
    pskWorker.postMessage({ band: [band.lo, band.hi] });
  }
  const pcm = pskFeed.push(f.pcm, f.rate, f.stereo);
  pskWorker.postMessage({ pcm, gen: pskGen }, [pcm.buffer]);
}

export function setPsk(on: boolean): void {
  pskOn.value = on;
  save("psk", on ? "1" : "0");
  if (!on && pskWorker) {
    closeSym("psk");
    pskWorker.terminate();
    pskWorker = null;
    pskKey = "";
    pskBand = "";
  }
}

export function clearPsk(): void {
  pskSignals.value = pskSignals.value.filter((x) => x.active).map((x) => ({ ...x, text: "", weak: "" }));
}

/** A band's PSK frequency was picked: USB there, a 3 kHz passband, in
 * view. */
export function pickPsk(dial: number): void {
  tune(dial);
  setModePassband("usb", 300, 3000);
  const c = dial + 1500;
  showAt(c, 2000);
}

// ---------------------------------------------------------------- DGPS

/** Maritime DGPS beacons (RTCM over MSK) in this receiver's passband,
 * decoded in this browser (remembered). */
export const dgpsOn = signal(load("dgps") === "1");
export const dgpsBeacons = signal<DgpsBeacon[]>([]);
export const dgpsError = signal("");
let dgpsWorker: Worker | null = null;
const dgpsFeed = new JttyFeed();
let dgpsKey = "";
let dgpsBand = "";
let dgpsGen = 0;
let dgpsRf: (hz: number) => number = (hz) => hz;

function dgpsStart(): Worker {
  const w = decoder("dgps-worker.js", dgpsError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: DgpsRun; gen?: number; error?: string; sym?: Float32Array; id?: number };
    if (d.error) dgpsError.value = d.error;
    if (d.gen === dgpsGen) gotSym("dgps", d);
    if (!d.run || d.gen !== dgpsGen) return;
    dgpsBeacons.value = applyDgps(dgpsBeacons.value, d.run, Date.now() / 1000, dgpsRf);
  };
  return w;
}

function dgpsAudio(f: AudioFrame): void {
  const s = st.value;
  if (!dgpsOn.value || !s) return;
  const band = audioBand(s.mode, s.lo, s.hi, s.pitch);
  if (!band) return;
  dgpsWorker ??= dgpsStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== dgpsKey) {
    // retuned: a new stream
    dgpsKey = key;
    dgpsGen++;
    closeSym("dgps");
    const { mode, hz, pitch } = s;
    dgpsRf = (a) => rfOf(mode, hz, pitch, a);
    dgpsBeacons.value = retire(dgpsBeacons.value).map((x) => ({ ...x, active: false }));
    dgpsBand = "";
    dgpsWorker.postMessage({ wide: null });
  }
  const b = `${band.lo}|${band.hi}`;
  if (b !== dgpsBand) {
    dgpsBand = b;
    dgpsWorker.postMessage({ band: [band.lo, band.hi] });
  }
  const pcm = dgpsFeed.push(f.pcm, f.rate, f.stereo);
  dgpsWorker.postMessage({ pcm, gen: dgpsGen }, [pcm.buffer]);
}

export function setDgps(on: boolean): void {
  dgpsOn.value = on;
  save("dgps", on ? "1" : "0");
  // the receiver's locator, for each beacon's distance
  if (on && !mapInfo.value) void loadMapInfo();
  if (!on && dgpsWorker) {
    closeSym("dgps");
    dgpsWorker.terminate();
    dgpsWorker = null;
    dgpsKey = "";
    dgpsBand = "";
  }
}

/** The DGPS skimmer reads the bin (40 kHz around the dial). */
export function setDgpsWide(on: boolean): void {
  dgpsWide.value = on;
  save("dgpsWide", on ? "1" : "0");
  dgpsKey = "";
}

function dgpsIq(f: IqFrame, iq: Float32Array): void {
  dgpsWorker ??= dgpsStart();
  const key = `wide|${f.centre}|${f.rate}`;
  if (key !== dgpsKey) {
    dgpsKey = key;
    dgpsBand = "";
    dgpsGen++;
    closeSym("dgps");
    const c = f.centre;
    dgpsRf = (a) => c + a;
    dgpsBeacons.value = retire(dgpsBeacons.value).map((x) => ({ ...x, active: false }));
    dgpsWorker.postMessage({ wide: { rate: f.rate, lo: -WIDE_HALF, hi: WIDE_HALF } });
  }
  dgpsWorker.postMessage({ iq, gen: dgpsGen }, [iq.buffer]);
}

export function clearDgps(): void {
  dgpsBeacons.value = dgpsBeacons.value.filter((x) => x.active);
}

/** A part of the beacon band was picked: USB there, a 3 kHz passband. */
export function pickDgps(dial: number): void {
  pickPsk(dial);
}

// the wide IQ stream follows the skimmers' settings and the dial (here,
// after everything it reads is declared)
effect(() => wideSync());

// ---------------------------------------------------------- time codes

/** Time-code stations (DCF77, MSF, WWVB, JJY, WWV/WWVH) read in this
 * browser from this receiver's audio (remembered). */
export const tcOn = signal(load("tc") === "1");
/** The station wanted: a name, or "auto" (whichever the tuning hears). */
export const tcWant = signal(load("tcWant") || "auto");
/** The current minute's seconds as read. */
export const tcSeconds = signal<{ s: string; q: number }[]>([]);
export const tcMinutes = signal<TcMinute[]>([]);
/** The carrier's keying depth (dB), once measured. */
export const tcLevel = signal<number | null>(null);
export const tcError = signal("");
/** What the receiver listens to with this tuning, or what to change. */
export const tcNow = computed(() => {
  const s = st.value;
  if (!s) return { error: "" };
  return tcPlan(tcWant.value, s.mode, s.hz, s.lo, s.hi, s.pitch);
});
let tcWorker: Worker | null = null;
const tcFeed = new JttyFeed();
let tcKey = "";
let tcGen = 0;
let tcIndex = 0;
/** The sample index of the receiver's stream time 0. */
let tcBase = 0;
let tcName = "";
const tcClock = new SampleClock(DIGI_RATE);

function tcStart(): Worker {
  const w = decoder("timecode-worker.js", tcError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: TcRun; gen?: number; error?: string };
    if (d.error) tcError.value = d.error;
    if (!d.run || d.gen !== tcGen) return;
    const run = d.run;
    batch(() => {
      tcLevel.value = run.level;
      if (run.sec.length) tcSeconds.value = applySeconds(tcSeconds.value, run);
      if (run.min.length) {
        const add: TcMinute[] = run.min.flatMap((m) => {
          // when the minute began by the server's clock, less what it says
          // (a station without a time code: the clock's nearest minute)
          const heard = tcClock.utc(tcBase + m.t * DIGI_RATE);
          const named = m.named ?? true;
          const utc = minuteUtc(named, m.utc, heard);
          if (utc === null) return [];
          return [
            {
              station: m.tx ?? tcName,
              utc,
              local: m.local,
              ok: m.ok,
              confirmed: m.confirmed,
              notes: named ? m.notes : [t("named by the clock"), ...m.notes],
              late: heard === null ? null : heard - utc,
              timed: tcClock.timed,
            },
          ];
        });
        tcMinutes.value = [...add.reverse(), ...tcMinutes.value].slice(0, TC_KEEP);
      }
    });
  };
  return w;
}

function tcAudio(f: AudioFrame): void {
  if (!tcOn.value) return;
  const plan = tcNow.value;
  const s = st.value;
  if (!s || !("station" in plan)) {
    tcKey = "";
    return;
  }
  tcWorker ??= tcStart();
  const pcm = tcFeed.push(f.pcm, f.rate, f.stereo);
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}|${plan.station.id}|${plan.tone}`;
  if (key !== tcKey || f.flags & FLAG_GAP) {
    // retuned, or samples lost: a new stream
    tcKey = key;
    tcGen++;
    tcName = tcLabel(plan.station);
    tcBase = tcIndex;
    tcSeconds.value = [];
    tcLevel.value = null;
    tcWorker.postMessage({ start: [plan.station.id, plan.tone] });
  }
  if (pcm.length === 0) return;
  if (f.time !== undefined) tcClock.stamp(tcIndex, f.time);
  tcIndex += pcm.length;
  tcClock.observe(tcIndex, serverClock.now(Date.now() / 1000));
  tcWorker.postMessage({ pcm, gen: tcGen }, [pcm.buffer]);
}

export function setTc(on: boolean): void {
  tcOn.value = on;
  save("tc", on ? "1" : "0");
  if (!on && tcWorker) {
    tcWorker.terminate();
    tcWorker = null;
    tcKey = "";
  }
}

export function setTcWant(name: string): void {
  tcWant.value = name;
  save("tcWant", name);
}

/** A station was picked: tuned (USB with its carrier at 1 kHz, or AM on
 * WWV) and wanted. */
export function pickTc(name: string, carrier: number): void {
  const x = TC_STATIONS.find((v) => v.name === name);
  if (!x) return;
  setTcWant(name);
  const t = tcTuning(x, carrier);
  tune(t.dial);
  setModePassband(t.mode, t.lo, t.hi);
  showAt(carrier, 1500);
}

export function clearTc(): void {
  tcMinutes.value = [];
}

// ---------------------------------------------------------- HFDL

/** HFDL decoding of the channel this receiver is tuned to (USB), in this
 * browser (remembered). */
export const hfdlOn = signal(load("hfdl") === "1");
export const hfdlMsgs = signal<HfdlMsg[]>([]);
export const hfdlStations = signal<HfdlStation[]>([]);
/** Bursts heard and decoded since the last retune. */
export const hfdlCount = signal({ bursts: 0, decoded: 0 });
/** The latest burst's constellation, and whether it is shown. */
export const hfdlSym = signal<HfdlSymbols | null>(null);
export const hfdlSymOn = signal(load("hfdlSym") === "1");
export const hfdlError = signal("");
let hfdlWorker: Worker | null = null;
const hfdlFeed = new JttyFeed();
let hfdlKey = "";
let hfdlGen = 0;
let hfdlRf = 0;

function hfdlStart(): Worker {
  const w = decoder("hfdl-worker.js", hfdlError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: HfdlRun; gen?: number; error?: string; stations?: HfdlStation[] };
    if (d.error) hfdlError.value = d.error;
    if (d.stations) {
      hfdlStations.value = d.stations;
      hfdlKey = ""; // the centre may now be found from the channel list
    }
    if (!d.run || d.gen !== hfdlGen) return;
    hfdlCount.value = { bursts: d.run.bursts, decoded: d.run.decoded };
    hfdlSym.value = hfdlSymbols(d.run) ?? hfdlSym.value;
    hfdlMsgs.value = applyHfdl(hfdlMsgs.value, d.run, Date.now() / 1000, hfdlRf);
  };
  return w;
}

function hfdlAudio(f: AudioFrame): void {
  const s = st.value;
  if (!hfdlOn.value || !s) return;
  hfdlWorker ??= hfdlStart();
  if (s.mode !== "usb") return;
  const key = `${s.hz}|${s.lo}|${s.hi}|${s.listen ?? ""}`;
  if (key !== hfdlKey) {
    // retuned: a new stream, centred on the channel in the passband
    hfdlKey = key;
    hfdlGen++;
    const [centre, rf] = hfdlCentre(hfdlStations.value, s.hz, s.lo, s.hi);
    hfdlRf = rf;
    hfdlCount.value = { bursts: 0, decoded: 0 };
    hfdlSym.value = null;
    hfdlWorker.postMessage({ centre });
  }
  const pcm = hfdlFeed.push(f.pcm, f.rate, f.stereo);
  hfdlWorker.postMessage({ pcm, gen: hfdlGen }, [pcm.buffer]);
}

export function setHfdl(on: boolean): void {
  hfdlOn.value = on;
  save("hfdl", on ? "1" : "0");
  if (!on && hfdlWorker) {
    hfdlWorker.terminate();
    hfdlWorker = null;
    hfdlKey = "";
  }
}

export function setHfdlSym(on: boolean): void {
  hfdlSymOn.value = on;
  save("hfdlSym", on ? "1" : "0");
}

export function clearHfdl(): void {
  hfdlMsgs.value = [];
}

/** An HFDL channel was picked (its listed frequency): USB with the dial
 * there, a passband over the bursts (1440 ± 1200 Hz), in view. */
export function pickHfdl(dial: number): void {
  tune(dial);
  setModePassband("usb", 200, 2800);
  const c = dial + 1440;
  showAt(c, 2000);
}

// ---------------------------------------------------------- 2G ALE

/** 2G ALE decoding of the channel this receiver is tuned to (USB), in
 * this browser (remembered). */
export const aleOn = signal(load("ale") === "1");
export const aleMsgs = signal<AleMsg[]>([]);
export const aleError = signal("");
let aleWorker: Worker | null = null;
const aleFeed = new JttyFeed();
let aleKey = "";
let aleGen = 0;
let aleDial = 0;

function aleStart(): Worker {
  const w = decoder("ale-worker.js", aleError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: AleRun; gen?: number; error?: string };
    if (d.error) aleError.value = d.error;
    if (!d.run || d.gen !== aleGen) return;
    aleMsgs.value = applyAle(aleMsgs.value, d.run, Date.now() / 1000, aleDial, aleGen);
  };
  return w;
}

function aleAudio(f: AudioFrame): void {
  const s = st.value;
  if (!aleOn.value || !s) return;
  aleWorker ??= aleStart();
  if (s.mode !== "usb") return;
  const key = `${s.hz}|${s.listen ?? ""}`;
  if (key !== aleKey) {
    // retuned: a new stream
    aleKey = key;
    aleGen++;
    aleDial = s.hz;
    aleWorker.postMessage({ reset: true });
  }
  const pcm = aleFeed.push(f.pcm, f.rate, f.stereo);
  aleWorker.postMessage({ pcm, gen: aleGen }, [pcm.buffer]);
}

export function setAle(on: boolean): void {
  aleOn.value = on;
  save("ale", on ? "1" : "0");
  if (!on && aleWorker) {
    aleWorker.terminate();
    aleWorker = null;
    aleKey = "";
  }
}

export function clearAle(): void {
  aleMsgs.value = [];
}

/** An ALE channel was picked: USB with the dial there, a passband over
 * the tones (750-2500 Hz) and some mistuning, in view. */
export function pickAle(dial: number): void {
  tune(dial);
  setModePassband("usb", 300, 2900);
  showAt(dial + 1625, 2000);
}

// ------------------------------------------- what VARA and packet stations send

/** The owner lets listeners show it (`[limits] show_data`). */
export const dataAllowed = signal(false);

async function loadDataAllowed(): Promise<void> {
  try {
    const r = await fetch(api("api/info"));
    if (r.ok) dataAllowed.value = ((await r.json()) as { rules: { show_data?: boolean } }).rules.show_data === true;
  } catch {
    // not offered until the next opening
  }
}

// ---------------------------------------------------------- VARA stations

/** Who is on VARA on the channel this receiver is tuned to (USB), found in
 * this browser (remembered). */
export const varaOn = signal(load("vara") === "1");
export const varaHeard = signal<VaraHeard>(VARA_NONE);
export const varaError = signal("");
let varaWorker: Worker | null = null;
const varaFeed = new JttyFeed();
let varaKey = "";
let varaGen = 0;
let varaDial = 0;
/** "Show data" is ticked: never remembered. The frames since then. */
export const varaShow = signal(false);
export const varaFrames = signal<DataFrame[]>([]);
if (varaOn.value) {
  void loadMapInfo();
  void loadDataAllowed();
}

function varaStart(): Worker {
  const w = decoder("vara-worker.js", varaError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: VaraRun; gen?: number; error?: string };
    if (d.error) varaError.value = d.error;
    if (!d.run || d.gen !== varaGen) return;
    if (varaShow.value) varaFrames.value = addData(varaFrames.value, varaData(d.run, Date.now() / 1000, varaDial));
    varaHeard.value = applyVara(varaHeard.value, d.run, Date.now() / 1000, varaDial);
  };
  return w;
}

function varaAudio(f: AudioFrame): void {
  const s = st.value;
  if (!varaOn.value || !s) return;
  if (!varaWorker) {
    varaWorker = varaStart();
    if (varaShow.value) varaWorker.postMessage({ contents: true });
  }
  if (s.mode !== "usb") return;
  const key = `${s.hz}|${s.listen ?? ""}`;
  if (key !== varaKey) {
    // retuned: a new stream
    varaKey = key;
    varaGen++;
    varaDial = s.hz;
    varaWorker.postMessage({ reset: true });
  }
  const pcm = varaFeed.push(f.pcm, f.rate, f.stereo);
  varaWorker.postMessage({ pcm, gen: varaGen }, [pcm.buffer]);
}

export function setVara(on: boolean): void {
  varaOn.value = on;
  save("vara", on ? "1" : "0");
  // the receiver's locator, for distances
  if (on && !mapInfo.value) void loadMapInfo();
  if (on) void loadDataAllowed();
  else showVaraData(false);
  if (!on && varaWorker) {
    varaWorker.terminate();
    varaWorker = null;
    varaKey = "";
  }
}

/** Shows what stations send, from now on; off, what was shown is gone. */
export function showVaraData(on: boolean): void {
  varaShow.value = on && dataAllowed.value;
  varaFrames.value = [];
  varaWorker?.postMessage({ contents: varaShow.value });
}

export function clearVara(): void {
  varaFrames.value = [];
  varaHeard.value = VARA_NONE;
}

/** A calling channel was picked: USB with the dial there, a passband over
 * a 2300 Hz link, in view. */
export function pickVara(dial: number): void {
  tune(dial);
  setModePassband("usb", 200, 2800);
  showAt(dial + 1500, 2300);
}

// ---------------------------------------------------------- packet stations

/** Who is on packet radio in this receiver's audio, found in this browser
 * (remembered). */
export const packetOn = signal(load("packet") === "1");
export const packetStations = signal<PacketStation[]>([]);
export const packetError = signal("");
let packetWorker: Worker | null = null;
const packetFeed = new JttyFeed();
let packetKey = "";
let packetGen = 0;
let packetDial = 0;
let packetSign = 1;
/** "Show data" is ticked: never remembered. The frames since then. */
export const packetShow = signal(false);
export const packetFrames = signal<DataFrame[]>([]);
if (packetOn.value) {
  void loadMapInfo();
  void loadDataAllowed();
}

/** Which way the audio goes from the dial in a mode packet is decoded in
 * (FM: the channel is the dial), or null. */
export function packetSide(mode: Mode): number | null {
  return mode === "usb" ? 1 : mode === "lsb" ? -1 : mode === "nbfm" ? 0 : null;
}

function packetStart(): Worker {
  const w = decoder("packet-worker.js", packetError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: PacketRun; gen?: number; error?: string };
    if (d.error) packetError.value = d.error;
    if (!d.run || d.gen !== packetGen) return;
    if (packetShow.value) packetFrames.value = addData(packetFrames.value, packetData(d.run, Date.now() / 1000, packetDial, packetSign));
    packetStations.value = applyPacket(packetStations.value, d.run, Date.now() / 1000, packetDial, packetSign);
  };
  return w;
}

function packetAudio(f: AudioFrame): void {
  const s = st.value;
  if (!packetOn.value || !s) return;
  if (!packetWorker) {
    packetWorker = packetStart();
    if (packetShow.value) packetWorker.postMessage({ contents: true });
  }
  const side = packetSide(s.mode);
  if (side === null) return;
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== packetKey) {
    // retuned: a new stream
    packetKey = key;
    packetGen++;
    packetDial = s.hz;
    packetSign = side;
    packetWorker.postMessage({ reset: true, vhf: side === 0 });
  }
  const pcm = packetFeed.push(f.pcm, f.rate, f.stereo);
  packetWorker.postMessage({ pcm, gen: packetGen }, [pcm.buffer]);
}

export function setPacket(on: boolean): void {
  packetOn.value = on;
  save("packet", on ? "1" : "0");
  // the receiver's locator, for distances
  if (on && !mapInfo.value) void loadMapInfo();
  if (on) void loadDataAllowed();
  else showPacketData(false);
  if (!on && packetWorker) {
    packetWorker.terminate();
    packetWorker = null;
    packetKey = "";
  }
}

/** Shows what stations send, from now on; off, what was shown is gone. */
export function showPacketData(on: boolean): void {
  packetShow.value = on && dataAllowed.value;
  packetFrames.value = [];
  packetWorker?.postMessage({ contents: packetShow.value });
}

export function clearPacket(): void {
  packetFrames.value = [];
  packetStations.value = [];
}

/** A channel was picked: USB with its tones' middle at 1700 Hz, in view. */
export function pickPacket(middle: number): void {
  tune(middle - PACKET_MIDDLE);
  setModePassband("usb", 400, 2800);
  showAt(middle, 1000);
}

// ---------------------------------------------------------- PACTOR calls

/** Who calls whom on PACTOR in this receiver's audio, found in this browser
 * (remembered). */
export const pactorOn = signal(load("pactor") === "1");
export const pactorCalls = signal<PactorCall[]>([]);
export const pactorError = signal("");
let pactorWorker: Worker | null = null;
const pactorFeed = new JttyFeed();
let pactorKey = "";
let pactorGen = 0;
let pactorDial = 0;
let pactorSign = 1;
if (pactorOn.value) void loadMapInfo();

/** Which way the audio goes from the dial in a mode PACTOR is decoded in, or
 * null. */
export function pactorSide(mode: Mode): number | null {
  return mode === "usb" ? 1 : mode === "lsb" ? -1 : null;
}

function pactorStart(): Worker {
  const w = decoder("pactor-worker.js", pactorError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: PactorRun; gen?: number; error?: string };
    if (d.error) pactorError.value = d.error;
    if (!d.run || d.gen !== pactorGen) return;
    pactorCalls.value = applyPactor(pactorCalls.value, d.run, Date.now() / 1000, pactorDial, pactorSign);
  };
  return w;
}

function pactorAudio(f: AudioFrame): void {
  const s = st.value;
  if (!pactorOn.value || !s) return;
  pactorWorker ??= pactorStart();
  const side = pactorSide(s.mode);
  if (side === null) return;
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== pactorKey) {
    // retuned: a new stream
    pactorKey = key;
    pactorGen++;
    pactorDial = s.hz;
    pactorSign = side;
    pactorWorker.postMessage({ reset: true });
  }
  const pcm = pactorFeed.push(f.pcm, f.rate, f.stereo);
  pactorWorker.postMessage({ pcm, gen: pactorGen }, [pcm.buffer]);
}

export function setPactor(on: boolean): void {
  pactorOn.value = on;
  save("pactor", on ? "1" : "0");
  // (its place, for the map)
  if (on && !mapInfo.value) void loadMapInfo();
  if (!on && pactorWorker) {
    pactorWorker.terminate();
    pactorWorker = null;
    pactorKey = "";
  }
}

export function clearPactor(): void {
  pactorCalls.value = [];
}

// ---------------------------------------------------------- FreeDV

/** FreeDV digital voice (RADE V2) decoded in this browser and played
 * in place of the radio's audio (remembered). */
export const freedvOn = signal(load("freedv") === "1");
/** Silence between overs, not the radio's own sound (remembered). */
export const freedvQuiet = signal(load("freedvQuiet") === "1");
/** The receiver's state (4 times a second); null until it has loaded. */
export const freedvNow = signal<FreedvStatus | null>(null);
export const freedvOvers = signal<FreedvOver[]>([]);
export const freedvError = signal("");
let freedvWorker: Worker | null = null;
const freedvFeed = new JttyFeed();
/** The worker has loaded: what is heard comes from it. */
let freedvReady = false;
let freedvKey = "";
let freedvGen = 0;
let freedvShown = 0;

function freedvStart(): Worker {
  const w = decoder("freedv-worker.js", freedvError);
  freedvReady = false;
  const stopped = w.onerror!;
  w.onerror = (e) => {
    freedvReady = false; // the page plays the audio again
    stopped.call(w, e);
  };
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { ready?: true; error?: string; audio?: Float32Array; status?: number[]; call?: string; gen?: number };
    if (d.error) freedvError.value = d.error;
    if (d.ready) freedvReady = true;
    if (!d.audio || !d.status || d.gen !== freedvGen) return;
    if (d.audio.length > 0) player.push(d.audio, FREEDV_RATE);
    const s = freedvStatus(d.status, d.call);
    const now = Date.now() / 1000;
    if (freedvNow.value && s.sync === freedvNow.value.sync && s.mistuned === freedvNow.value.mistuned && Math.abs(now - freedvShown) < 0.25) return;
    freedvShown = now;
    freedvNow.value = s;
    if (st.value) freedvOvers.value = applyFreedv(freedvOvers.value, s, now, st.value.hz);
  };
  w.postMessage({ quiet: freedvQuiet.value });
  return w;
}

/** Hands the audio to the decoder; true when it gives what is heard. */
function freedvAudio(f: AudioFrame): boolean {
  const s = st.value;
  if (!freedvOn.value || !s) return false;
  freedvWorker ??= freedvStart();
  if ((s.mode !== "usb" && s.mode !== "lsb") || !freedvReady) return false;
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== freedvKey) {
    freedvKey = key;
    freedvGen++;
    freedvWorker.postMessage({ reset: true });
  }
  const pcm = freedvFeed.push(f.pcm, f.rate, f.stereo);
  freedvWorker.postMessage({ pcm, gen: freedvGen }, [pcm.buffer]);
  return true;
}

export function setFreedv(on: boolean): void {
  freedvOn.value = on;
  save("freedv", on ? "1" : "0");
  if (!on && freedvWorker) {
    freedvWorker.terminate();
    freedvWorker = null;
    freedvReady = false;
    freedvGen++;
    freedvNow.value = null;
    freedvOvers.value = freedvOvers.value.map((o) => (o.live ? { ...o, live: false } : o));
  }
}

export function setFreedvQuiet(on: boolean): void {
  freedvQuiet.value = on;
  save("freedvQuiet", on ? "1" : "0");
  freedvWorker?.postMessage({ quiet: on });
}

export function clearFreedv(): void {
  freedvOvers.value = [];
}

/** FreeDV's other sideband, at the same dial. */
export function setFreedvSide(side: "usb" | "lsb"): void {
  if (side === "lsb") setModePassband("lsb", -2700, -300);
  else setModePassband("usb", 300, 2700);
}

/** A FreeDV frequency was picked (Hz): the dial there, in view, in the
 * sideband given, else in USB unless LSB is chosen. */
export function pickFreedv(dial: number, sideband?: "usb" | "lsb"): void {
  const side = sideband ?? (st.value?.mode === "lsb" ? "lsb" : "usb");
  tune(dial);
  setFreedvSide(side);
  const c = dial + (side === "lsb" ? -1500 : 1500);
  showAt(c, 2000);
}

// ---------------------------------------------------------- DRM

/** DRM broadcasts decoded in this browser from the channel's I/Q and
 * played in place of it (remembered). */
export const drmOn = signal(load("drm") === "1");
/** The receiver's state (4 times a second); null until it has loaded. */
export const drmNow = signal<DrmStatus | null>(null);
/** The part of the last seconds' audio that came through; null: none. */
export const drmHeard = signal<number | null>(null);
/** The last frame's cells (re, im...). */
export const drmCells = signal<Float32Array | null>(null);
export const drmError = signal("");
/** False: this receiver doesn't have the sound's decoder. */
export const drmSound = signal(true);
/** The service chosen (short id); null: the first. */
export const drmService = signal<number | null>(null);
let drmWorker: Worker | null = null;
let drmReady = false;
let drmKey = "";
let drmGen = 0;
let drmPast: [number, number][] = [];
/** The tuning to go back to when DRM is turned off. */
let drmSaved: { mode: Mode; lo: number; hi: number; rate: number } | null = null;

function drmStart(): Worker {
  const w = decoder("drm-worker.js", drmError);
  drmReady = false;
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { ready?: true; sound?: boolean; error?: string; audio?: Float32Array; rate?: number; stereo?: boolean; status?: DrmStatus; cells?: Float32Array; gen?: number };
    if (d.error) drmError.value = d.error;
    if (d.ready) {
      drmReady = true;
      drmSound.value = d.sound !== false;
    }
    if (d.gen !== drmGen) return;
    if (d.audio?.length && d.rate) player.push(d.audio, d.rate, d.stereo);
    if (d.cells) drmCells.value = d.cells;
    if (d.status) {
      drmNow.value = d.status;
      // the first frames come before the interleaver is full: not a fault
      if (d.status.audio[1] === 0) drmPast = [];
      drmPast.push(d.status.audio);
      if (drmPast.length > 20) drmPast.shift(); // 5 s
      drmHeard.value = drmPart(drmPast[0], d.status.audio);
    }
  };
  if (drmService.value !== null) w.postMessage({ service: drmService.value });
  return w;
}

/** Whether the receiver is set to give what DRM needs. */
export function drmTuned(s: { mode: Mode; audio_rate?: number }): boolean {
  return s.mode === "iq" && (s.audio_rate ?? audioRate) === DRM_RATE;
}

function drmForget(): void {
  drmGen++;
  drmPast = [];
  drmNow.value = null;
  drmHeard.value = null;
  drmCells.value = null;
}

/** Hands the I/Q to the decoder; true when it gives what is heard (the
 * I/Q itself is only noise to the ear). */
function drmAudio(f: AudioFrame): boolean {
  const s = st.value;
  if (!drmOn.value || !s) return false;
  drmWorker ??= drmStart();
  if (!drmTuned(s) || !f.stereo || f.rate !== DRM_RATE) return false;
  if (!drmReady) return true;
  const key = `${s.hz}|${s.listen ?? ""}`;
  if (key !== drmKey) {
    drmKey = key;
    drmForget();
    drmService.value = null;
    drmWorker.postMessage({ reset: true, service: null });
  }
  const iq = f.pcm.slice();
  drmWorker.postMessage({ iq, gen: drmGen }, [iq.buffer]);
  return true;
}

/** The receiver to I/Q at 24 kS/s, where it can. */
export function drmTune(): void {
  const s = st.value;
  if (!s || !audioRates.value.includes(DRM_RATE)) return;
  if (s.mode !== "iq") drmSaved = { mode: s.mode, lo: s.lo, hi: s.hi, rate: s.audio_rate ?? audioRate };
  if ((s.audio_rate ?? audioRate) !== DRM_RATE) setAudio({ audio_rate: DRM_RATE });
  setModePassband("iq", -DRM_HALF, DRM_HALF);
}

export function setDrm(on: boolean): void {
  drmOn.value = on;
  save("drm", on ? "1" : "0");
  if (on) {
    drmTune();
    return;
  }
  drmWorker?.terminate();
  drmWorker = null;
  drmReady = false;
  drmKey = "";
  drmForget();
  const was = drmSaved ?? { mode: "am" as Mode, lo: -4500, hi: 4500, rate: 12000 };
  drmSaved = null;
  if (st.value?.mode !== "iq") return;
  if ((st.value.audio_rate ?? audioRate) !== was.rate) setAudio({ audio_rate: was.rate });
  setModePassband(was.mode, was.lo, was.hi);
}

export function setDrmService(i: number): void {
  drmService.value = i;
  drmPast = [];
  drmWorker?.postMessage({ service: i });
}

/** A DRM broadcast was picked (Hz). */
export function pickDrm(hz: number): void {
  if (!drmOn.value) setDrm(true);
  else drmTune();
  tuneInView(hz);
}

// ---------------------------------------------------------- JS8

/** JS8 decoding (every submode, the whole passband) in this browser
 * (remembered). */
export const js8On = signal(load("js8") === "1");
export const js8Msgs = signal<Js8Msg[]>([]);
export const js8Error = signal("");
/** Periods waiting and decoded, frames found (since JS8 was turned on). */
export const js8Status = signal({ pending: 0, clock: false, periods: 0, frames: 0 });
let js8Worker: Worker | null = null;
const js8Feed = new JttyFeed();
const js8Clock = new SampleClock(DIGI_RATE);
let js8Slotters: Slotter[] = [];
let js8Index = 0;
let js8Key = "";
let js8Gen = 0;
let js8Rf: (hz: number) => number = (hz) => hz;

function js8Start(): Worker {
  const w = decoder("js8-worker.js", js8Error);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { result?: Js8Result; sub?: number; start?: number; gen?: number; error?: string };
    if (d.error) js8Error.value = d.error;
    if (!d.result || d.start === undefined || d.sub === undefined) return;
    const s0 = js8Status.value;
    js8Status.value = { ...s0, pending: Math.max(0, s0.pending - 1), periods: s0.periods + 1, frames: s0.frames + d.result.frames.length };
    if (d.gen !== js8Gen) return;
    const sub = JS8_SUBMODES.find((m) => m.id === d.sub)!.name;
    js8Msgs.value = applyJs8(js8Msgs.value, sub, d.result.frames, d.start, js8Rf);
  };
  return w;
}

function js8Restart(): void {
  for (const s of js8Slotters) s.reset();
  js8Clock.reset();
  js8Index = 0;
}

function js8Audio(f: AudioFrame): void {
  const s = st.value;
  if (!js8On.value || !s) return;
  js8Worker ??= js8Start();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== js8Key) {
    // retuned: a new stream; the messages heard so far stay listed
    js8Key = key;
    js8Gen++;
    const dial = s.hz;
    js8Rf = (a) => dial + a;
    js8Slotters = JS8_SUBMODES.map((m) => new Slotter(m.period, m.collect));
    js8Restart();
  }
  if (f.flags & FLAG_GAP) js8Restart();
  if (s.mode !== "usb") return;
  const pcm = js8Feed.push(f.pcm, f.rate, f.stereo);
  if (pcm.length === 0) return;
  const first = js8Index;
  if (f.time !== undefined) js8Clock.stamp(first, f.time);
  js8Index += pcm.length;
  js8Clock.observe(js8Index, serverClock.now(Date.now() / 1000));
  let pending = js8Status.value.pending;
  js8Slotters.forEach((sl, i) => {
    // each slotter keeps its own copy (they trim at their own pace)
    for (const slot of sl.push(first, pcm.slice(), js8Clock)) {
      js8Worker!.postMessage({ slot: slot.audio, sub: JS8_SUBMODES[i].id, start: slot.start, gen: js8Gen }, [slot.audio.buffer]);
      pending++;
    }
  });
  if (pending !== js8Status.value.pending || serverClock.known !== js8Status.value.clock) js8Status.value = { ...js8Status.value, pending, clock: serverClock.known };
}

export function setJs8(on: boolean): void {
  js8On.value = on;
  save("js8", on ? "1" : "0");
  if (!on && js8Worker) {
    js8Worker.terminate();
    js8Worker = null;
    js8Key = "";
    js8Status.value = { pending: 0, clock: serverClock.known, periods: 0, frames: 0 };
  }
}

export function clearJs8(): void {
  js8Msgs.value = [];
}

/** A band's JS8 frequency was picked: USB there, a 3 kHz passband, in
 * view. */
export function pickJs8(dial: number): void {
  tune(dial);
  setModePassband("usb", 100, 3000);
  const c = dial + 1500;
  showAt(c, 2000);
}

// ---------------------------------------------------------- FAX / SSTV

/** HF fax and SSTV decoding of this receiver's audio (USB), in this
 * browser (remembered). */
export const imgOn = signal(load("img") === "1");
/** The pictures (mutated in place; `imgVersion` tells of changes). */
export const imgState: ImgState = { fax: null, sstv: null, gallery: [], status: null };
export const imgVersion = signal(0);
export const imgError = signal("");
/** Manual fax slant (ppm) and shift (fraction of a line). */
export const faxTrim = signal({ ppm: 0, shift: 0 });
let imgWorker: Worker | null = null;
const imgFeed = new JttyFeed();
let imgKey = "";
let imgGen = 0;
let imgDial = 0;

function imgStart(): Worker {
  const w = decoder("img-worker.js", imgError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: ImgRun; blob?: Uint8Array; gen?: number; error?: string };
    if (d.error) imgError.value = d.error;
    if (!d.run || !d.blob || d.gen !== imgGen) return;
    applyImg(imgState, d.run, d.blob, Date.now() / 1000, imgDial);
    imgVersion.value++;
  };
  return w;
}

function imgAudio(f: AudioFrame): void {
  const s = st.value;
  if (!imgOn.value || !s || s.mode !== "usb") return;
  imgWorker ??= imgStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== imgKey) {
    imgKey = key;
    imgGen++;
    imgDial = s.hz;
    imgWorker.postMessage({ reset: true });
    imgWorker.postMessage({ cmd: "faxAdjust", ppm: faxTrim.value.ppm, shift: faxTrim.value.shift });
    for (const k of ["fax", "sstv"] as const) {
      const p = imgState[k];
      if (p && !p.done) {
        p.done = true;
        if (p.rows > 0) imgState.gallery = [p, ...imgState.gallery].slice(0, 12);
      }
    }
    imgVersion.value++;
  }
  const pcm = imgFeed.push(f.pcm, f.rate, f.stereo);
  imgWorker.postMessage({ pcm, gen: imgGen }, [pcm.buffer]);
}

export function setImg(on: boolean): void {
  imgOn.value = on;
  save("img", on ? "1" : "0");
  if (!on && imgWorker) {
    imgWorker.terminate();
    imgWorker = null;
    imgKey = "";
  }
}

export function imgCmd(cmd: "faxStart" | "faxStop" | "sstvStop"): void {
  imgWorker?.postMessage({ cmd });
}

/** Nudge the fax's slant (ppm) or shift (fraction of a line). */
export function trimFax(dppm: number, dshift: number): void {
  const t = faxTrim.value;
  const v = { ppm: t.ppm + dppm, shift: (((t.shift + dshift) % 1) + 1) % 1 };
  faxTrim.value = v;
  imgWorker?.postMessage({ cmd: "faxAdjust", ppm: v.ppm, shift: v.shift });
}

/** A fax carrier or SSTV dial was picked: USB with a 3 kHz passband. */
export function pickImg(dial: number, fax: boolean): void {
  const usb = fax ? dial - FAX_OFFSET : dial;
  tune(usb);
  setModePassband("usb", 300, 3300);
  showAt(usb + 1800, 2000);
}

// ------------------------------------------------- FT8, FT4, FT2, WSPR (browser)

/** The server's UTC, from the waterfall lines' times (the slots follow
 * it, not this computer's clock). */
const serverClock = new ServerClock();

/** FT8/FT4/FT2/WSPR decoding of this receiver's audio in this browser
 * (remembered); nothing decoded here is reported anywhere. */
export const digiOn = signal(load("digi") === "1");
export const digiMode = signal<DigiMode>(((m) => (m && m in DIGI_MODES ? (m as DigiMode) : "ft8"))(load("digiMode")));
/** The deeper search (more CPU, a few more decodes). */
export const digiDeep = signal(load("digiDeep") === "1");
export const digiRows = signal<DigiRow[]>([]);
export const digiError = signal("");
/** The next slot's start (UTC), and the last slot decoded. */
export const digiStatus = signal<{
  next: number | null;
  last: { start: number; ms: number; cut: boolean; n: number } | null;
  /** Slots handed to the decoder and not back yet. */
  pending: number;
  /** The server's clock is known (else this computer's is used). */
  clock: boolean;
}>({ next: null, last: null, pending: 0, clock: false });
let digiWorker: Worker | null = null;
const digiFeed = new JttyFeed();
let digiSlotter: Slotter | null = null;
const digiClock = new SampleClock(DIGI_RATE);
/** The stream's sample count; dial, mode and listen-along of the stream
 * (a change starts it over; `digiGen` tells late results from it). */
let digiIndex = 0;
let digiKey = "";
let digiDial = 0;
let digiGen = 0;
/** The mode and dial of each generation's slots. */
const digiOf = new Map<number, { mode: DigiMode; dial: number }>();

function digiStart(): Worker {
  const w = decoder("digi-worker.js", digiError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { result?: DigiResult; start?: number; gen?: number; error?: string };
    if (d.error) digiError.value = d.error;
    if (!d.result || d.start === undefined || d.gen === undefined) return;
    const st0 = digiStatus.value;
    const pending = Math.max(0, st0.pending - 1);
    const of = digiOf.get(d.gen);
    if (d.gen !== digiGen || !of) {
      digiStatus.value = { ...st0, pending };
      return;
    }
    const rows = digiRowsOf(d.result, of.mode, of.dial, d.start);
    const all = digiRows.value.concat(rows);
    digiRows.value = all.length > DIGI_KEEP ? all.slice(all.length - DIGI_KEEP) : all;
    digiStatus.value = {
      ...st0,
      pending,
      last: { start: d.start, ms: d.result.ms, cut: d.result.cut, n: rows.length },
    };
  };
  return w;
}

function digiRestart(): void {
  digiSlotter?.reset();
  digiClock.reset();
  digiIndex = 0;
}

function digiAudio(f: AudioFrame): void {
  const s = st.value;
  if (!digiOn.value || !s) return;
  digiWorker ??= digiStart();
  const mode = digiMode.value;
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}|${mode}`;
  if (key !== digiKey) {
    // another band: the callsigns heard on the last one don't help
    if (Math.abs(s.hz - digiDial) > 1e6) digiWorker.postMessage({ reset: true });
    digiKey = key;
    digiDial = s.hz;
    digiGen++;
    digiOf.clear();
    digiOf.set(digiGen, { mode, dial: s.hz });
    const m = DIGI_MODES[mode];
    digiSlotter = new Slotter(m.period, m.collect);
    digiRestart();
  }
  // lost samples break the timeline
  if (f.flags & FLAG_GAP) digiRestart();
  // the signals' tones go up in frequency in USB only
  if (s.mode !== "usb" || !digiSlotter) return;
  const pcm = digiFeed.push(f.pcm, f.rate, f.stereo);
  if (pcm.length === 0) return;
  const first = digiIndex;
  if (f.time !== undefined) digiClock.stamp(first, f.time);
  digiIndex += pcm.length;
  digiClock.observe(digiIndex, serverClock.now(Date.now() / 1000));
  const slots = digiSlotter.push(first, pcm, digiClock);
  let pending = digiStatus.value.pending;
  for (const slot of slots) {
    digiWorker.postMessage(
      { slot: slot.audio, mode: DIGI_MODES[mode].id, deep: digiDeep.value, budget: budgetMs(mode), start: slot.start, gen: digiGen },
      [slot.audio.buffer],
    );
    pending++;
  }
  const next = digiSlotter.next;
  const old = digiStatus.value;
  if (slots.length || next !== old.next || serverClock.known !== old.clock) {
    digiStatus.value = { ...old, next, pending, clock: serverClock.known };
  }
}

export function setDigi(on: boolean): void {
  digiOn.value = on;
  save("digi", on ? "1" : "0");
  if (!on && digiWorker) {
    digiWorker.terminate();
    digiWorker = null;
    digiKey = "";
    digiDial = 0;
    digiStatus.value = { next: null, last: null, pending: 0, clock: serverClock.known };
  }
}

/** Another mode; on one of the old mode's dials, the new one's on the same
 * band. */
export function setDigiMode(mode: DigiMode): void {
  const old = DIGI_MODES[digiMode.value];
  digiMode.value = mode;
  save("digiMode", mode);
  const band = old.dials.find((d) => d.hz === st.value?.hz)?.band;
  const dial = DIGI_MODES[mode].dials.find((d) => d.band === band);
  if (dial) pickDigi(dial.hz);
}

export function setDigiDeep(on: boolean): void {
  digiDeep.value = on;
  save("digiDeep", on ? "1" : "0");
}

/** A dial frequency was picked: USB with the mode's passband, the signals
 * in view. */
export function pickDigi(dial: number): void {
  const m = DIGI_MODES[digiMode.value];
  tune(dial);
  setModePassband("usb", m.passband.lo, m.passband.hi);
  const mid = dial + (m.passband.lo + m.passband.hi) / 2;
  showAt(mid, 1600);
}

export function clearDigi(): void {
  digiRows.value = [];
}

export function showSpots(on: boolean): void {
  spotsOpen.value = on;
  save("spotsOpen", on ? "1" : "0");
}

/** A spot was picked: tune to its skimmer's dial (USB) and bring the
 * signal into view. */
export function pickSpot(s: Spot): void {
  if (st.value?.mode !== "usb") setMode("usb");
  tune(s.dial);
  const v = st.value?.wf;
  const r = radio.value;
  if (!v || !r) return;
  const span = wfSpan(r.adc_hz, v.decim);
  if (Math.abs(s.hz - v.center_hz) > 0.45 * span) setView({ ...v, center_hz: s.dial + 1500 });
}

/** A skimmer was picked: tune to its dial (USB) and bring its range
 * into view. */
export function pickSkimmer(k: SkimMark): void {
  if (st.value?.mode !== "usb") setMode("usb");
  tune(k.dial);
  const v = st.value?.wf;
  const r = radio.value;
  if (!v || !r) return;
  const span = wfSpan(r.adc_hz, v.decim);
  const mid = (k.lo + k.hi) / 2;
  if (Math.abs(mid - v.center_hz) > span / 2 - (k.hi - k.lo) / 2) setView({ ...v, center_hz: mid });
}

// ------------------------------------------------------ SIGNAL ID

/** The signals in this receiver's passband named by the identifier, in
 * this browser (remembered). */
export const sigOn = signal(load("sigid") === "1");
export const sigRows = signal<SigRow[]>([]);
/** Transmissions announced by RSID in this passband, newest first. */
export const rsidRows = signal<RsidRow[]>([]);
export const sigError = signal("");
let sigWorker: Worker | null = null;
const sigFeed = new JttyFeed();
let sigKey = "";
let sigBand = "";
let sigGen = 0;
let sigRf: (hz: number) => number = (hz) => hz;

function sigStart(): Worker {
  const w = decoder("sigid-worker.js", sigError);
  w.onmessage = (e: MessageEvent) => {
    const d = e.data as { run?: SigRun; rsid?: RsidRun["rsid"]; gen?: number; error?: string; an?: SigAn | null; id?: number; wait?: number };
    if (d.error) sigError.value = d.error;
    const ask = sigAsk.value;
    if (ask && d.id === ask.id) {
      if (d.wait !== undefined) sigAsk.value = { ...ask, left: d.wait };
      else if (d.an !== undefined && (ask.wide || d.gen === sigGen)) {
        // a wide look: its IQ is Hz from the dial it was measured at
        const rf = ask.wide ? (h: number) => ask.wide!.dial + h : sigRf;
        sigAsk.value = {
          ...ask,
          left: 0,
          desc: d.an ? describeSig(d.an, { rf, plan: bandPlan.value, markers: freqMarkers.value }) : null,
        };
        if (ask.wide) restoreWide();
      }
      return;
    }
    if (d.gen !== sigGen) return;
    if (d.rsid) rsidRows.value = addRsid(rsidRows.value, d.rsid, sigRf, Date.now());
    if (!d.run) return;
    sigRows.value = toSigRows(d.run, sigRf);
  };
  return w;
}

function sigAudio(f: AudioFrame): void {
  const s = st.value;
  if (!sigOn.value || !s) return;
  const ask = sigAsk.value;
  if (ask?.wide && ask.desc === undefined) {
    // a wide look: the channel's IQ (I, Q interleaved) at the wide rate
    if (s.mode !== "iq" || !f.stereo || f.rate !== ask.wide.rate || s.hz !== ask.wide.dial) return;
    sigWorker ??= sigStart();
    const iq = f.pcm.slice();
    sigWorker.postMessage({ iq, rate: f.rate }, [iq.buffer]);
    if (askPending) {
      const d = ask.wide.dial;
      sigWorker.postMessage({ iqReset: true });
      sigWorker.postMessage({
        analyseIq: [askPending.rfLo - d, askPending.rfHi - d, s.lo + 100, s.hi - 100],
        id: askPending.id,
        gen: sigGen,
      });
      askPending = null;
    }
    return;
  }
  const band = audioBand(s.mode, s.lo, s.hi, s.pitch);
  if (!band) return;
  sigWorker ??= sigStart();
  const key = `${s.hz}|${s.mode}|${s.listen ?? ""}`;
  if (key !== sigKey) {
    sigKey = key;
    sigGen++;
    const { mode, hz, pitch } = s;
    sigRf = (a) => rfOf(mode, hz, pitch, a);
    sigRows.value = [];
    sigBand = "";
    sigWorker.postMessage({ reset: true });
    sigWorker.postMessage({ lsb: mode === "lsb" });
  }
  const b = `${band.lo}|${band.hi}`;
  if (b !== sigBand) {
    sigBand = b;
    sigWorker.postMessage({ band: [band.lo, band.hi] });
  }
  if (askPending) {
    // the tuning that hears it is in effect: what is in the audio there
    const p = askPlan(s, band, askPending.rfLo, askPending.rfHi);
    const [a, b] = "audio" in p ? p.audio : [band.lo, band.hi];
    sigWorker.postMessage({ analyse: [a, b], id: askPending.id, gen: sigGen });
    askPending = null;
  }
  const pcm = sigFeed.push(f.pcm, f.rate, f.stereo);
  sigWorker.postMessage({ pcm, gen: sigGen }, [pcm.buffer]);
}

/** "What is this?": an RF range asked about; while it waits for audio,
 * `left` s to go; then its description (null: nothing stands out of the
 * noise there). */
export interface SigAsk {
  id: number;
  rfLo: number;
  rfHi: number;
  /** The receiver was retuned to hear it. */
  retuned: boolean;
  left: number;
  desc?: Desc | null;
  /** A wide look: measured from the channel's IQ (this dial and rate). */
  wide?: { dial: number; rate: number };
}
export const sigAsk = signal<SigAsk | null>(null);
let askId = 0;
let askPending: { rfLo: number; rfHi: number; id: number } | null = null;
/** The tuning to go back to after a wide look. */
let wideSaved: { hz: number; mode: Mode; lo: number; hi: number; rate: number } | null = null;

function restoreWide(): void {
  const w = wideSaved;
  wideSaved = null;
  const s = st.value;
  if (!w || !s) return;
  if ((s.audio_rate ?? audioRate) !== w.rate) setAudio({ audio_rate: w.rate });
  setModePassband(w.mode, w.lo, w.hi);
  tune(w.hz);
  sigKey = "";
}

/** A wide look at `rfLo..rfHi`: the channel in IQ for 4 s (±10 kHz at
 * 24 kS/s where the receiver offers it, else ±5 kHz), then back. */
export function whatIsWide(rfLo: number, rfHi: number): void {
  const s = st.value;
  if (!s) return;
  if (!sigOn.value) setSig(true);
  const rate = audioRates.value.includes(24000) ? 24000 : 12000;
  const half = rate === 24000 ? 10000 : 5000;
  const c = Math.round((rfLo + rfHi) / 2);
  // at least the middle 12 kHz (an AM station's both sidebands), within the IQ
  const w = Math.min(2 * half - 600, Math.max(rfHi - rfLo, Math.min(12000, 2 * half - 600)));
  [rfLo, rfHi] = [c - w / 2, c + w / 2];
  wideSaved ??= { hz: s.hz, mode: s.mode, lo: s.lo, hi: s.hi, rate: s.audio_rate ?? audioRate };
  if ((s.audio_rate ?? audioRate) !== rate) setAudio({ audio_rate: rate });
  setModePassband("iq", -half, half);
  tune(c);
  const id = ++askId;
  askPending = { rfLo, rfHi, id };
  sigAsk.value = { id, rfLo, rfHi, retuned: true, left: 5, wide: { dial: c, rate } };
}

/** Ask what is in `rfLo..rfHi` (Hz): measured in this browser from the
 * next 4 s of audio, the identifier turned on, and the receiver retuned
 * (and its passband widened) if the range isn't in the audio now. */
export function whatIs(rfLo: number, rfHi: number): void {
  const s = st.value;
  if (!s) return;
  // wider than the audio holds: a wide look
  if (rfHi - rfLo > 4600) {
    whatIsWide(rfLo, rfHi);
    return;
  }
  if (!sigOn.value) setSig(true);
  if (wideSaved) restoreWide();
  const p = askPlan(s, audioBand(s.mode, s.lo, s.hi, s.pitch), rfLo, rfHi);
  const id = ++askId;
  if ("tune" in p) {
    setModePassband(p.tune.mode, p.tune.lo, p.tune.hi);
    tune(p.tune.dial);
    // a new stream: the audio from before the retune isn't this
    sigKey = "";
  }
  askPending = { rfLo, rfHi, id };
  sigAsk.value = { id, rfLo, rfHi, retuned: "tune" in p, left: 5 };
}

export function closeAsk(): void {
  askPending = null;
  sigAsk.value = null;
  if (wideSaved) restoreWide();
}

export function setSig(on: boolean): void {
  sigOn.value = on;
  save("sigid", on ? "1" : "0");
  if (!on && sigWorker) {
    sigWorker.terminate();
    sigWorker = null;
    sigKey = "";
    sigBand = "";
    sigRows.value = [];
    rsidRows.value = [];
    closeAsk();
  }
}

/** What an identified signal opens: its decoder (which reads the whole
 * passband), or for speech the receiver tuned to it (SSB: the sideband
 * by the usual convention, LSB below 10 MHz). */
export function openSig(row: SigRow, cls: SigClass): void {
  switch (cls) {
    case "cw":
      setCw(true);
      break;
    case "fsk":
      setRtty(true);
      break;
    case "psk31":
      setPsk(true);
      break;
    case "sstv":
    case "fax":
      setImg(true);
      break;
    case "ft8":
    case "ft4":
    case "ft2":
    case "wspr":
      if (digiMode.value !== cls) {
        digiMode.value = cls;
        save("digiMode", cls);
      }
      setDigi(true);
      break;
    case "hfdl": {
      // the listed channel (integer kHz) whose bursts sit 1440 Hz above it
      const want = row.rf - 1440;
      const chans = hfdlChannels(hfdlStations.value).map((c) => c.khz * 1000);
      const near = chans.reduce((b, f) => (Math.abs(f - want) < Math.abs(b - want) ? f : b), Math.round(want / 1000) * 1000);
      setHfdl(true);
      pickHfdl(Math.abs(near - want) <= 1000 ? near : Math.round(want / 1000) * 1000);
      break;
    }
    case "ale":
      // the tones' middle is 1625 Hz above the dial, on a round 100 Hz
      setAle(true);
      pickAle(Math.round((row.rf - 1625) / 100) * 100);
      break;
    case "ssb": {
      const lsb = row.rf < 10e6;
      tune(lsb ? row.rf + 1500 : row.rf - 1500);
      // (LSB's passband is below the dial)
      if (lsb) setModePassband("lsb", -2700, -300);
      else setModePassband("usb", 300, 2700);
      showAt(row.rf, 2000);
      break;
    }
    case "am":
      tuneInView(row.rf);
      setMode("am");
      break;
  }
}

export function setMode(mode: Mode): void {
  pbtReset();
  link?.send({ type: "mode", mode });
}

/** The AM button (and key): AM from another mode, else the next of the
 * AM family. */
export function cycleAm(): void {
  const m = st.value?.mode;
  const i = m ? AM_MODES.indexOf(m) : -1;
  setMode(i < 0 ? "am" : AM_MODES[(i + 1) % AM_MODES.length]);
}

/** A mode with its passband, in one request (`setMode` then
 * `setPassband` would send the old mode with the passband: the local
 * state follows the server's answer). */
export function setModePassband(mode: Mode, lo: number, hi: number): void {
  const s = st.value;
  if (!s) return;
  pbtReset();
  update({ mode, lo, hi });
  link?.send({ type: "mode", mode, lo, hi, pitch: s.pitch });
}

/** A passband exactly (a decoder's, a band plan's): twin PBT cleared. */
export function setPassband(lo: number, hi: number): void {
  pbtReset();
  sendPassband(lo, hi);
}

function sendPassband(lo: number, hi: number): void {
  const s = st.value;
  if (!s) return;
  update({ lo, hi });
  link?.send({ type: "mode", mode: s.mode, lo, hi, pitch: s.pitch });
}

/** Twin passband tuning (Icom-style PBT1/PBT2): how far the low and the
 * high edge are moved (Hz) from the base passband: the preset picked, or
 * the passband set before the first turn. A preset pick keeps them; a
 * mode change or a passband set exactly (decoders) clears them. */
export const pbt = signal<{ lo: number; hi: number }>({ lo: 0, hi: 0 });
let pbtBase: { mode: Mode; lo: number; hi: number } | null = null;
let pbtTimer: ReturnType<typeof setTimeout> | null = null;
let pbtSent = 0;

function pbtReset(): void {
  pbtBase = null;
  if (pbtTimer) clearTimeout(pbtTimer);
  pbtTimer = null;
  if (pbt.value.lo || pbt.value.hi) pbt.value = { lo: 0, hi: 0 };
}

/** The passband twin PBT works from (the one shown as the preset). */
export function passBase(): { lo: number; hi: number } | null {
  const s = st.value;
  if (!s) return null;
  return pbtBase && pbtBase.mode === s.mode ? pbtBase : { lo: s.lo, hi: s.hi };
}

/** Sends the passband with twin PBT applied: at once, then at most every
 * 80 ms while a knob turns (the last value always goes). */
function pbtApply(): void {
  const s = st.value;
  const b = passBase();
  if (!s || !b) return;
  const [lo, hi] = pbtEdges(b, pbt.value, s.audio_rate);
  update({ lo, hi });
  const go = () => {
    pbtTimer = null;
    pbtSent = performance.now();
    const v = st.value;
    const bb = passBase();
    if (!v || !bb) return;
    const [l, h] = pbtEdges(bb, pbt.value, v.audio_rate);
    sendPassband(l, h);
  };
  if (pbtTimer) return;
  const wait = 80 - (performance.now() - pbtSent);
  if (wait <= 0) go();
  else pbtTimer = setTimeout(go, wait);
}

/** Twin PBT moved (Hz offsets of the low and high edge; 0, 0: clear). */
export function setPbt(lo: number, hi: number): void {
  const s = st.value;
  if (!s) return;
  if (!pbtBase || pbtBase.mode !== s.mode) pbtBase = { mode: s.mode, lo: s.lo, hi: s.hi };
  pbt.value = { lo: clampPbt(lo), hi: clampPbt(hi) };
  pbtApply();
}

const clampPbt = (v: number) => Math.round(clamp(v, -PBT_MAX, PBT_MAX));

/** A preset picked: twin PBT, if set, stays on top of it. */
export function pickPassband(lo: number, hi: number): void {
  const s = st.value;
  if (!s) return;
  if (!pbt.value.lo && !pbt.value.hi) {
    setPassband(lo, hi);
    return;
  }
  pbtBase = { mode: s.mode, lo, hi };
  pbtApply();
}

export function setAgc(agc: boolean, gain_db?: number): void {
  setAudio({ agc, ...(gain_db !== undefined ? { gain_db } : {}) });
}

/** AGC, noise blanker, noise reduction, squelch. */
export function setAudio(p: AudioReq): void {
  update(p);
  link?.send({ type: "audio", ...p });
}

/** Keep the view inside the tunable range: its edges, not just its
 * centre (a span wider than the range sits in the middle). */
function clampCenter(center: number, decim: number, r: RadioInfo): number {
  const half = wfSpan(r.adc_hz, clamp(decim, r.wf_decim_min, r.wf_decim_max)) / 2;
  if (2 * half >= r.rf_hi - r.rf_lo) return (r.rf_lo + r.rf_hi) / 2;
  return clamp(center, r.rf_lo + half, r.rf_hi - half);
}

/** Throttled: dragging sends at most every 100 ms, and always the last. */
let viewTimer: number | undefined;
let viewPending: WfReq | null = null;
export function setView(w: WfReq): void {
  const r = radio.value;
  if (r) {
    w = {
      ...w,
      decim: clamp(w.decim, r.wf_decim_min, r.wf_decim_max),
      center_hz: clampCenter(w.center_hz, w.decim, r),
    };
  }
  // (the server's answer to a tune just before this still has the view
  // being left: not a change of its own)
  if (st.value) views.note(st.value.wf, performance.now());
  // lines packed (lossless; older servers ignore it); the data saver's rate
  w = { ...w, pack: true, fps: dataSaver.value ? Math.min(w.fps, SAVER_FPS) : w.fps };
  update({ wf: w });
  viewPending = w;
  if (viewTimer === undefined) {
    flushView();
    viewTimer = window.setTimeout(() => {
      viewTimer = undefined;
      if (viewPending) flushView();
    }, 100);
  }
}
function flushView(): void {
  if (viewPending) {
    views.note(viewPending, performance.now());
    link?.send({ type: "wf", ...viewPending });
  }
  viewPending = null;
}

export async function startAudio(): Promise<void> {
  try {
    await player.start();
    player.setVolume(muted.value ? 0 : volume.value);
    audioOn.value = true;
    audioError.value = "";
  } catch (e) {
    audioError.value = e instanceof Error ? e.message : String(e);
  }
}

export function setVolume(v: number, mute = muted.value): void {
  volume.value = v;
  muted.value = mute;
  player.setVolume(mute ? 0 : v);
}

/** A phone or a tablet: the screen locks by itself. */
export const touchDevice = window.matchMedia("(pointer: coarse)").matches;
/** The browser can keep the screen on (over HTTPS only). */
export const canAwake = "wakeLock" in navigator;
/** How long the screen stays on while audio plays (remembered). */
export const awakeMode = signal<AwakeMode>(AWAKE_MODES.find((m) => m === load("awake")) ?? "30");
export function setAwake(m: AwakeMode): void {
  awakeMode.value = m;
  save("awake", m);
}
if (touchDevice && canAwake) {
  const awake = new Awake(() => navigator.wakeLock.request("screen"));
  const visible = signal(!document.hidden);
  document.addEventListener("visibilitychange", () => (visible.value = !document.hidden));
  for (const e of ["pointerdown", "keydown"]) window.addEventListener(e, () => awake.touch(), { capture: true, passive: true });
  effect(() => {
    const playing = audioOn.value && !muted.value && (conn.value === "open" || conn.value === "connecting");
    awake.set(awakeMode.value, playing, visible.value);
  });
}

// -------------------------------------------------------------- labels

/** The label sources shown, the band ribbon, and the IARU region (0: the
 * receiver's), remembered in this browser. */
export const labelSources = signal<string[]>(parseSources(load("labels")));
export const ribbonOn = signal(load("ribbon") !== "0");
export const region = signal([1, 2, 3].includes(Number(load("region"))) ? Number(load("region")) : 0);
/** The labels around the view, and the region's band plan. */
export const freqMarkers = signal<FreqMarker[]>([]);
export const bandPlan = signal<BandPlan | null>(null);

export function setLabelSources(ids: string[]): void {
  labelSources.value = ids;
  save("labels", ids.join(","));
}

export function setRibbon(on: boolean): void {
  ribbonOn.value = on;
  save("ribbon", on ? "1" : "0");
}

export function setRegion(r: number): void {
  region.value = r;
  save("region", String(r));
}

/** A label was picked: its mode, then its dial (brought into view). */
export function pickMarker(m: FreqMarker): void {
  if (m.emission === "drm" && audioRates.value.includes(DRM_RATE)) return pickDrm(m.hz);
  const t = tuneTo(m);
  if (st.value?.mode !== t.mode) setMode(t.mode);
  tuneInView(t.hz);
}

/** Bumped every 5 minutes: what is on the air changes with the schedule;
 * every minute with the live DX spots shown. */
const labelTick = signal(0);
let labelTicks = 0;
window.setInterval(() => {
  labelTicks++;
  if (labelTicks % 5 === 0 || labelSources.peek().includes("dx")) labelTick.value++;
}, 60_000);

let fetched: { range: [number, number]; key: string } | null = null;
let labelTimer: number | undefined;
effect(() => {
  const s = st.value;
  const r = radio.value;
  const src = labelSources.value;
  const key = `${src.join(",")} ${region.value} ${labelTick.value}`;
  if (!s || !r) return;
  const span = wfSpan(r.adc_hz, s.wf.decim);
  const lo = s.wf.center_hz - span / 2;
  const hi = lo + span;
  if (span > LABEL_MAX_SPAN || !src.length) {
    fetched = null;
    if (freqMarkers.peek().length) freqMarkers.value = [];
    return;
  }
  if (fetched && fetched.key === key && covered(lo, hi, fetched.range)) return;
  const range = fetchRange(lo, hi);
  fetched = { range, key };
  // the view settles first (a drag sends many)
  window.clearTimeout(labelTimer);
  labelTimer = window.setTimeout(() => void loadLabels(range, src, region.peek()), 250);
});

async function loadLabels(range: [number, number], src: string[], reg: number): Promise<void> {
  const q = new URLSearchParams({ lo: String(Math.round(range[0])), hi: String(Math.round(range[1])), src: src.join(",") });
  if (reg) q.set("region", String(reg));
  try {
    const r = await fetch(api(`api/markers?${q}`));
    if (!r.ok) return;
    const d = (await r.json()) as { markers: FreqMarker[]; pending?: number };
    freqMarkers.value = d.markers;
    // the DX spots' forecasts are being computed: again soon
    if (d.pending) window.setTimeout(() => labelTick.value++, 5000);
  } catch {
    // the next view change or tick tries again
    fetched = null;
  }
}

// the band plan, when the ribbon is on and the region changes
effect(() => {
  const reg = region.value;
  if (!ribbonOn.value || !radio.value) return;
  void (async () => {
    try {
      const r = await fetch(api(reg ? `api/bandplan?region=${reg}` : "api/bandplan"));
      if (r.ok) bandPlan.value = (await r.json()) as BandPlan;
    } catch {
      // drawn without a ribbon until the next change
    }
  })();
});

// ----------------------------------------------------------------- map

/** The map's options, remembered in this browser. */
export interface MapOpts {
  /** "azim": azimuthal equidistant (great circles from its centre are
   * straight lines); "globe": the globe (orthographic); "merc": Mercator. */
  proj: "merc" | "azim" | "globe";
  layers: Layer[];
  /** Minutes back. */
  age: number;
  /** "" for all. */
  band: string;
  lines: boolean;
  greyline: boolean;
}

const MAP_DEFAULTS: MapOpts = { proj: "azim", layers: ["skimmer", "browser", "dx"], age: 15, band: "", lines: true, greyline: true };

function loadMapOpts(): MapOpts {
  try {
    return { ...MAP_DEFAULTS, ...(JSON.parse(load("map") ?? "{}") as Partial<MapOpts>) };
  } catch {
    return MAP_DEFAULTS;
  }
}

export const mapOpen = signal(load("mapOpen") === "1");
export const mapOpts = signal<MapOpts>(loadMapOpts());
/** The receiver's locator and call (`/api/map/info`), and the live DX
 * spots with places (`/api/map/dx`, every minute while shown). */
export const mapInfo = signal<{ locator: string; call: string } | null>(null);
export const mapDx = signal<DxMapSpot[]>([]);

export function showMap(on: boolean): void {
  mapOpen.value = on;
  save("mapOpen", on ? "1" : "0");
}

export function setMapOpts(o: Partial<MapOpts>): void {
  mapOpts.value = { ...mapOpts.value, ...o };
  save("map", JSON.stringify(mapOpts.value));
}

/** A station on the map was clicked: tune to it (a skimmer spot as from
 * the list; a DX spot in its mode). */
export function pickMapPoint(p: MapPoint): void {
  if (p.spot) pickSpot(p.spot);
  else if (p.band === "HFDL" && p.tune) pickHfdl(p.tune.hz);
  else if (p.tune) tuneMode(p.tune.hz, p.tune.mode);
}

/** A DX spot was picked from the list: tune to it in its mode. */
export function pickDxSpot(d: DxMapSpot): void {
  tuneMode(d.hz, d.tune);
}

function tuneMode(hz: number, mode: Mode): void {
  if (st.value?.mode !== mode) setMode(mode);
  tuneInView(hz);
}

async function loadMapInfo(): Promise<void> {
  try {
    const r = await fetch(api("api/map/info"));
    if (r.ok) mapInfo.value = (await r.json()) as { locator: string; call: string };
  } catch {
    // drawn without the receiver until the next opening
  }
}

/** Seconds until the DX spots are worth asking for again: soon while the
 * receiver computes their forecasts. */
let mapDxNext = 60;

async function loadMapDx(): Promise<void> {
  mapDxNext = 60;
  try {
    const r = await fetch(api("api/map/dx"));
    if (!r.ok) return;
    const d = (await r.json()) as { spots: DxMapSpot[]; pending?: number };
    mapDx.value = d.spots;
    if (d.pending) mapDxNext = 5;
  } catch {
    // the next minute tries again
  }
}

effect(() => {
  if (!mapOpen.value || !radio.value) return;
  void loadMapInfo();
});
/** The server follows live DX spots (`/api/markers/info`). */
export const dxAvail = signal(false);
/** What the spot list shows (remembered in this browser). */
const SOURCES: SpotSource[] = ["skim", "dx", "both"];
export const spotsSrc = signal<SpotSource>(SOURCES.find((s) => s === load("spotsSrc")) ?? "skim");

export function setSpotsSrc(s: SpotSource): void {
  spotsSrc.value = s;
  save("spotsSrc", s);
}

/** The list's source as it can be: without skimmers only DX spots,
 * without DX spots only the skimmers'. */
export const spotsSrcNow = computed<SpotSource>(() => (!dxAvail.value ? "skim" : !spotsAvail.value ? "dx" : spotsSrc.value));

effect(() => {
  if (!radio.value) return;
  void (async () => {
    try {
      const r = await fetch(api("api/markers/info"));
      if (!r.ok) return;
      const info = (await r.json()) as { sources: { id: string; enabled?: boolean }[] };
      dxAvail.value = !!info.sources.find((s) => s.id === "dx")?.enabled;
    } catch {
      // the list without DX spots
    }
  })();
});

effect(() => {
  if (!radio.value) return;
  const onMap = mapOpen.value && mapOpts.value.layers.includes("dx");
  const inList = spotsOpen.value && dxAvail.value && spotsSrcNow.value !== "skim";
  if (!onMap && !inList) return;
  let id = 0;
  let gone = false;
  const again = () =>
    void loadMapDx().then(() => {
      if (!gone) id = window.setTimeout(again, mapDxNext * 1000);
    });
  again();
  return () => {
    gone = true;
    window.clearTimeout(id);
  };
});

// ---- a newer OS release (server crates/web/src/update.rs, GET /api/update) ----

/** The newer OS release the unit's update check found, for the status bar
 * (`installed`: it waits for a reboot). Null: none, or updates are off. */
export const osUpdate = signal<{ version: string; installed: boolean } | null>(null);

async function loadOsUpdate(): Promise<void> {
  try {
    const r = await fetch(api("api/update"));
    if (!r.ok) return;
    const u = (await r.json()) as { newer: string | null; installed: boolean };
    osUpdate.value = u.newer ? { version: u.newer, installed: !!u.installed } : null;
  } catch {
    // the next hour tries again
  }
}

effect(() => {
  // once connected (the listener password is known by then), then hourly
  if (!radio.value) return;
  void loadOsUpdate();
  const id = window.setInterval(() => void loadOsUpdate(), 3_600_000);
  return () => window.clearInterval(id);
});

// ---- the audio's codec (server crates/web/src/codec.rs) ----

/** What the listener chose: "auto" (Opus, mu-law while a decoder reads
 * the audio), "mulaw" or "pcm16". */
export type CodecPref = "auto" | "mulaw" | "pcm16";
export const codecPref = signal<CodecPref>(((v) => (v === "mulaw" || v === "pcm16" ? v : "auto"))(load("codec")));
export function setCodecPref(p: CodecPref): void {
  codecPref.value = p;
  save("codec", p);
}

/** The codecs the server sends (its hello). */
export const serverCodecs = signal<string[]>(["pcm16"]);
/** What the server can do (protocol 3's hello). */
export const serverFeatures = signal<string[]>([]);
/** The receiver's clock, as its last timebase message said. */
export const timebase = signal<{ source: string; uncertainty?: number; adc_ppm?: number } | null>(null);

/** Audio frames with their times: for the decoders that care when a
 * signal came (the time codes, FT8/FT4/FT2/WSPR, JS8). */
export const timedAudio = computed(
  // an IQ recording: for the timebase messages (its frames carry their own times)
  () => serverFeatures.value.includes("timestamps") && (tcOn.value || digiOn.value || js8On.value || iqRec.value !== null),
);

// ask until the session's state says it
effect(() => {
  const want = timedAudio.value;
  const have = st.value?.timestamps ?? false;
  if (st.value && want !== have) link?.send({ type: "audio", timestamps: want });
});
/** The neural noise reduction (nr.wasm), loaded when first turned on:
 * on or off, its strength (0.3..3), and whether it applies now (USB or
 * LSB: the SSB voice model; CW: the CW model; AM, SAM, SAL, SAR: the AM
 * broadcast model; 12 kHz mono audio). */
export const nnOn = signal(load("nn") === "1");
export const nnStrength = signal(Number(load("nnStrength") ?? "1"));
export const nnNet = signal<NeuralNr | null | undefined>(undefined);
const NN_AM: Mode[] = ["am", "sam", "sal", "sar"];
export const nnKind = computed<NnKind>(() => {
  const m = st.value?.mode;
  return m === "cw" ? "cw" : m && NN_AM.includes(m) ? "am" : "voice";
});
export const nnApplies = computed(() => {
  const s = st.value;
  return (
    !!s &&
    (s.mode === "usb" || s.mode === "lsb" || s.mode === "cw" || NN_AM.includes(s.mode)) &&
    (s.audio_rate ?? audioRate) === NN_RATE
  );
});
/** Models to compare (nr-models.json in the UI directory; none in a
 * release) and the one chosen for each kind ("" = the built-in one).
 * Each gets its own nr.wasm instance, loaded once. */
export const nnModelList = signal<NnModel[]>([]);
export const nnModel = signal(load("nnModel") ?? "");
export const nnModelCw = signal(load("nnModelCw") ?? "");
export const nnModelAm = signal(load("nnModelAm") ?? "");
/** The chosen-model signal for the current kind. */
export const nnChoice = computed(() => ({ voice: nnModel, cw: nnModelCw, am: nnModelAm })[nnKind.value]);
/** The models to compare for the current kind. */
export const nnKindModels = computed(() => nnModelList.value.filter((m) => (m.kind ?? "voice") === nnKind.value));
/** The generative voice restorer after the mask ("Gen": may invent;
 * nrgen.bin, fetched when first wanted; USB and LSB only). */
export const nnRestore = signal(load("nnRestore") === "1");
const nnGen = computed(() => nnRestore.value && nnKind.value === "voice");
/** Its flow steps: 1. More scored worse on every model so far (gen3f,
 * Whisper WER: 1 step 61.9 %, 2 64.8 %, 4 70.1 %; m8 §5.4), and the
 * direct predictors are trained for exactly one. */
const NN_STEPS = 1;
const nnNets = new Map<string, NeuralNr | null>();
let nnList: Promise<NnModel[]> | null = null;
function nnListed(): Promise<NnModel[]> {
  nnList ??= nnModels().then((m) => (nnModelList.value = m));
  return nnList;
}
async function nnInstance(kind: NnKind, name: string, gen: boolean): Promise<NeuralNr | null> {
  const key = `${kind}/${name}${gen ? "+gen" : ""}`;
  if (nnNets.has(key)) return nnNets.get(key)!;
  nnNets.set(key, null);
  const m = (await nnListed()).find((v) => v.name === name && (v.kind ?? "voice") === kind);
  const n = await NeuralNr.load("nr.wasm");
  const ok =
    n &&
    n.useBuiltin(kind) &&
    (name === "" || (m && (await n.loadWeights(m.file)))) &&
    (!gen || (await n.loadRestorer("nrgen.bin", NN_STEPS)));
  nnNets.set(key, ok ? n : null);
  return ok ? n : null;
}
let nnLive = false;
effect(() => {
  save("nn", nnOn.value ? "1" : "0");
  save("nnStrength", String(nnStrength.value));
  save("nnModel", nnModel.value);
  save("nnModelCw", nnModelCw.value);
  save("nnModelAm", nnModelAm.value);
  save("nnRestore", nnRestore.value ? "1" : "0");
  const kind = nnKind.value;
  const gen = nnGen.value;
  const choice = nnChoice.value;
  const name = choice.value;
  if (!nnOn.value) return;
  void nnListed();
  const key = `${kind}/${name}${gen ? "+gen" : ""}`;
  const have = nnNets.get(key);
  if (have) {
    if (nnNet.peek() !== have) {
      nnNet.value = have;
      nnLive = false; // a new stream for the model switched to
    }
  } else if (have === undefined) {
    void nnInstance(kind, name, gen).then((n) => {
      if (n) {
        if (nnKind.peek() === kind && choice.peek() === name && nnGen.peek() === gen) {
          nnNet.value = n;
          nnLive = false;
        }
      } else if (gen) nnRestore.value = false;
      else if (name === "") nnOn.value = false;
      else choice.value = "";
    });
  }
});
effect(() => nnNet.value?.setStrength(nnStrength.value));

/** The audio for the player: through the network when it applies. */
function nnApply(f: AudioFrame): Float32Array {
  const net = nnNet.value;
  const on = nnOn.value && !!net && nnApplies.value && !f.stereo && f.rate === NN_RATE;
  if (on && !nnLive) net!.reset();
  nnLive = on;
  return on ? net!.process(f.pcm) : f.pcm;
}

/** The Opus decoder (opus.wasm), once loaded; null when it can't load. */
export const opusDec = signal<OpusDec | null>(null);
void OpusDec.load("opus.wasm").then((d) => (opusDec.value = d));

/** A decoder panel reads the audio (the wide skimmers read IQ): Opus
 * would cost it decodes (/data/iq/codecs: FT8 -10 % at 24 kbit/s). */
export const decodersOnAudio = computed(
  () =>
    jttyOn.value ||
    (cwOn.value && !cwWideNow()) ||
    (rttyOn.value && !rttyWideNow()) ||
    pskOn.value ||
    (dgpsOn.value && !dgpsWideNow()) ||
    tcOn.value ||
    hfdlOn.value ||
    aleOn.value ||
    varaOn.value ||
    packetOn.value ||
    pactorOn.value ||
    freedvOn.value ||
    js8On.value ||
    imgOn.value ||
    digiOn.value ||
    sigOn.value,
);

/** The codec to ask for now. */
export const codecNow = computed<Codec>(() => {
  const has = (c: Codec) => serverCodecs.value.includes(c);
  const mulaw: Codec = has("mulaw") ? "mulaw" : "pcm16";
  switch (codecPref.value) {
    case "pcm16":
      return "pcm16";
    case "mulaw":
      return mulaw;
    default:
      // I/Q: linear, both channels as they are (Opus and μ-law would
      // bend them apart)
      if (st.value?.mode === "iq") return "pcm16";
      return !decodersOnAudio.value && opusDec.value && has("opus") ? "opus" : mulaw;
  }
});

// ask until the session's state says it (a new session starts at pcm16)
effect(() => {
  const want = codecNow.value;
  const have = st.value?.codec ?? "pcm16";
  if (st.value && want !== have) link?.send({ type: "audio", codec: want });
});

/** Opus asked for, μ-law comes: the server is short of CPU. */
export const opusRelieved = signal(false);

/** The audio's data rate (kbit/s), over the last 2 s. */
export const audioKbps = signal<number | null>(null);
let audioBytes = 0;
setInterval(() => {
  audioKbps.value = conn.value === "open" ? (8 * audioBytes) / 2000 : null;
  audioBytes = 0;
}, 2000);

// ---- data saver: fewer waterfall lines and bins ----

/** Waterfall lines a second with the data saver (else the server's 20). */
export const SAVER_FPS = 10;
const FULL_FPS = 20;
/** Half the lines a second and a bin per two pixels (view/pane.tsx). */
export const dataSaver = signal(load("dataSaver") === "1");
export function setDataSaver(on: boolean): void {
  dataSaver.value = on;
  save("dataSaver", on ? "1" : "0");
  const s = st.value;
  // the pane asks for its bins again (it watches the signal)
  if (s) setView({ ...s.wf, fps: on ? SAVER_FPS : FULL_FPS });
}

// few bits wanted: Opus stays Opus
effect(() => {
  const on = dataSaver.value;
  if (conn.value === "open") link?.hello(on);
});

/** Ask once a session for packed lines (the first view is the server's,
 * unpacked; an older server never says pack, so only once). */
let packAsked = false;
effect(() => {
  const s = st.value;
  if (s && !s.wf.pack && !packAsked) {
    packAsked = true;
    setView({ ...s.wf });
  }
});

/** The waterfall's data rate (kbit/s), over the last 2 s. */
export const wfKbps = signal<number | null>(null);
let wfBytes = 0;
setInterval(() => {
  wfKbps.value = conn.value === "open" ? (8 * wfBytes) / 2000 : null;
  wfBytes = 0;
}, 2000);

// ---------------------------------------------------- waterfall display

/** The waterfall's palette (remembered). */
export const palette = signal<Palette>(((p) => (isPalette(p) ? p : "web888"))(load("palette")));
export function setPalette(p: Palette): void {
  palette.value = p;
  save("palette", p);
}

/** Peak hold on the spectrum (remembered; cleared by `clearPeak`). */
export const peakHold = signal(load("peak") === "1");
export function setPeakHold(on: boolean): void {
  peakHold.value = on;
  save("peak", on ? "1" : "0");
  paneHooks.clearPeak?.();
}

/** Time marks (UTC) along the waterfall's left edge (remembered). */
export const wfTimes = signal(load("wfTimes") === "1");
export function setWfTimes(on: boolean): void {
  wfTimes.value = on;
  save("wfTimes", on ? "1" : "0");
}

/** What the spectrum/waterfall pane offers the controls, while it is up. */
export const paneHooks: { clearPeak: (() => void) | null; saveImage: (() => void) | null } = { clearPeak: null, saveImage: null };

// ------------------------------------------------ memories, VFO A/B

function loadJson(key: string): unknown {
  try {
    return JSON.parse(load(key) ?? "null");
  } catch {
    return null;
  }
}

/** Frequency memories (this browser's). */
export const memories = signal<Memory[]>(((v) => (Array.isArray(v) ? merge([], v.map(asMemory).filter((m): m is Memory => m !== null)) : []))(loadJson("memories")));
function keepMemories(list: Memory[]): void {
  memories.value = list;
  save("memories", JSON.stringify(list));
}

/** The dial now, as a tuning. */
export function tuningNow(): Tuning | null {
  const s = st.value;
  return s ? { hz: s.hz, mode: s.mode, lo: s.lo, hi: s.hi } : null;
}

/** Tune to `t`: mode and passband in one go, the view along. */
export function recall(t: Tuning): void {
  const s = st.value;
  if (!s) return;
  if (s.mode !== t.mode || s.lo !== t.lo || s.hi !== t.hi) setModePassband(t.mode, t.lo, t.hi);
  tuneInView(t.hz);
}

/** Store the dial as a memory named `name`. */
export function storeMemory(name: string): void {
  const t = tuningNow();
  if (t) keepMemories(store(memories.value, { ...t, name: cleanMemName(name) }));
}

export function deleteMemory(m: Memory): void {
  keepMemories(remove(memories.value, m));
}

/** Add the memories of an exported file; how many it had. */
export function importMemories(text: string): number {
  const more = parseMemories(text);
  keepMemories(merge(memories.value, more));
  return more.length;
}

/** The other VFO: where "A/B" goes (remembered). */
export const vfoOther = signal<Tuning | null>(asTuning(loadJson("vfoOther")));
/** Which VFO the dial is: A or B. */
export const vfoName = signal<"A" | "B">(load("vfoName") === "B" ? "B" : "A");
function keepVfo(t: Tuning | null, name: "A" | "B"): void {
  vfoOther.value = t;
  vfoName.value = name;
  save("vfoOther", JSON.stringify(t));
  save("vfoName", name);
}

/** Swap the dial with the other VFO (the first time: the other becomes
 * a copy of this one). */
export function swapVfo(): void {
  const now = tuningNow();
  if (!now) return;
  const other = vfoOther.value;
  keepVfo(now, vfoName.value === "A" ? "B" : "A");
  if (other) recall(other);
}

/** The other VFO to this one's tuning (A=B). */
export function equalVfo(): void {
  keepVfo(tuningNow(), vfoName.value);
}

// ---------------------------------------------------- audio recording

/** The audio recording under way: how far, how much silence was left out. */
export const audioRec = signal<{ seconds: number; maxS: number; skippedS: number } | null>(null);
/** The last recording's file name, or why there was none. */
export const audioRecDone = signal("");
/** Leave out silence (squelch closed) (remembered). */
export const audioRecSkip = signal(load("arecSkip") === "1");
let aRecorder: AudioRecorder | null = null;

export function setAudioRecSkip(on: boolean): void {
  audioRecSkip.value = on;
  save("arecSkip", on ? "1" : "0");
}

/** Record the audio for up to `maxS` seconds. */
export function startAudioRec(maxS: number): void {
  const s = st.value;
  if (!s || aRecorder) return;
  aRecorder = new AudioRecorder(Date.now(), s.hz, s.mode, Math.min(maxS, AREC_MAX_S), audioRecSkip.value);
  audioRecDone.value = "";
  audioRec.value = { seconds: 0, maxS: aRecorder.maxS, skippedS: 0 };
}

/** Stop; `keep`: save what was recorded as a WAV file. */
export function stopAudioRec(keep = true): void {
  const r = aRecorder;
  if (!r) return;
  aRecorder = null;
  audioRec.value = null;
  if (!keep) return;
  if (r.frames === 0) {
    audioRecDone.value = r.skippedS > 0 ? t("only silence was heard") : t("nothing was received");
    return;
  }
  const { bytes, name } = r.file();
  const url = URL.createObjectURL(new Blob([bytes as BlobPart], { type: "audio/wav" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  const skipped = r.skippedS >= 1 ? t(", {s} s of silence left out", { s: r.skippedS.toFixed(0) }) : "";
  const ended = r.ended ? t("; ended when the audio format changed") : "";
  audioRecDone.value = t("{name} ({s} s{skipped}{ended})", { name, s: r.seconds.toFixed(1), skipped, ended });
}

function recAudio(f: AudioFrame): void {
  const r = aRecorder;
  if (!r) return;
  const going = r.push(f.pcm, f.rate, f.stereo);
  const v = audioRec.value;
  if (!v || r.seconds - v.seconds >= 0.25 || r.skippedS - v.skippedS >= 1) audioRec.value = { seconds: r.seconds, maxS: r.maxS, skippedS: r.skippedS };
  if (!going) stopAudioRec();
}

// ---------------------------------------------------- audio spectrum

/** Views of the audio as it arrives (the AF spectrum). */
const audioTaps = new Set<(f: AudioFrame) => void>();
/** Hear the audio frames from now on; the returned function stops it. */
export function tapAudio(f: (f: AudioFrame) => void): () => void {
  audioTaps.add(f);
  return () => audioTaps.delete(f);
}

/** The audio spectrum panel is open (remembered). */
export const afOn = signal(load("af") === "1");
export function setAf(on: boolean): void {
  afOn.value = on;
  save("af", on ? "1" : "0");
}

