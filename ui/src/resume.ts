// SPDX-License-Identifier: GPL-3.0-or-later
// A reconnect (the server restarted, the network went away, "Reconnect"
// after a limit, a visitor's login) starts a new session with the
// server's defaults. The listener goes on where they were: the page
// sends its settings again and shows the new session's state once they
// are in. Pure, unit-tested.

import type { AudioReq, ClientMsg, RadioInfo, State } from "./proto.ts";

/** The request id of the last message sent to resume: the state that
 * carries it is the first with all the settings in. */
export const RESUME_ID = "resume";

/** The state to go on with: `old`'s settings in a session that starts as
 * `fresh`. The dial and view stay the new session's if the radio no
 * longer covers the old dial (another band's bitstream). Listening along
 * ends (the other user's number may be someone else's now); the codec
 * and time stamps are asked for by their own effects. */
export function resumeState(old: State, fresh: State, radio: Pick<RadioInfo, "rf_lo" | "rf_hi">): State {
  const inRange = old.hz >= radio.rf_lo && old.hz <= radio.rf_hi;
  return {
    ...fresh,
    hz: inRange ? old.hz : fresh.hz,
    mode: old.mode,
    lo: old.lo,
    hi: old.hi,
    pitch: old.pitch,
    ...audioOf(old),
    share: old.share,
    wf: { ...(inRange ? old.wf : { ...fresh.wf, bins: old.wf.bins, fps: old.wf.fps }), pack: true },
  };
}

/** The messages that bring a new session to `s` (the last one with
 * `RESUME_ID`). Sharing first: a listener who hides their frequency
 * shouldn't show it on the way. The audio settings before the mode: a
 * wide passband needs its sample rate. */
export function resumeMsgs(s: State): (ClientMsg & { id?: string })[] {
  return [
    { type: "share", on: s.share },
    { type: "audio", ...audioOf(s) },
    { type: "mode", mode: s.mode, lo: s.lo, hi: s.hi, pitch: s.pitch },
    { type: "tune", hz: s.hz },
    { type: "wf", ...s.wf, id: RESUME_ID },
  ];
}

function audioOf(s: State): Required<Pick<State, "agc" | "gain_db" | "agc_speed" | "nb" | "nr" | "notch" | "squelch" | "squelch_db" | "audio_rate">> & AudioReq {
  return {
    agc: s.agc,
    gain_db: s.gain_db,
    agc_speed: s.agc_speed,
    ...(s.agc_hang_ms !== undefined ? { agc_hang_ms: s.agc_hang_ms } : {}),
    ...(s.agc_decay_db_s !== undefined ? { agc_decay_db_s: s.agc_decay_db_s } : {}),
    nb: s.nb,
    nr: s.nr,
    notch: s.notch,
    squelch: s.squelch,
    squelch_db: s.squelch_db,
    audio_rate: s.audio_rate,
  };
}
