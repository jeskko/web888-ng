# web888d API for external applications

Status: **in use** (drafted 2026-11-19, updated 2026-12-25). Sections 2-7 describe what web888d does; §8 says which
proposals are built (**Built**) and which are not yet (**Proposed**). Protocol version 3 is served from server
0.17.0; version 2 clients are still served.

## 1. Why

Before this, programs other than the web page could use the receiver only
through compatibility protocols: Kiwi (`doc/m5-kiwi.md`: kiwirecorder,
wsprdaemon) and HPSDR Protocol 1 (`crates/hpsdr`). They work, but they
are other projects' designs, and nothing web888-specific fits in them:
the skimmers' spots, frequency labels, listening along with another
user, the queue for a receiver, the channelizer's wide IQ, propagation,
the overload and status figures.

The web page itself talks to web888d over a small WebSocket protocol
and a set of JSON endpoints. That protocol already has a TypeScript
and a Rust side checked against the same fixtures
(`crates/web/tests/proto/`), so this is not a new API but the existing
one made public:

* document it (this file), version it, and say which parts are stable;
* let programs authenticate without a browser login (tokens, §8);
* keep it honest with a reference client (§9) and the shared fixtures.

The page stays an ordinary client of the same protocol: anything it can
do, a program can do, except what the page does locally (§7).

## 2. Interfaces at a glance

| interface | where | for | stability (proposed) |
|---|---|---|---|
| Listener protocol | WebSocket `/ws` | tuning, audio, waterfall, wide IQ, users, spots, status | **stable** from v3 (§4-6) |
| Public JSON | `GET /api/...` | spots, labels, band plan, info, propagation, map, status | **stable** where marked (§7.1) |
| Admin JSON | `/api/admin/...` | config, sessions, logs, updates | documented, **unstable** (§7.2) |
| Metrics | `GET /metrics` | Prometheus text (`doc/metrics.md`) | metric names stable, additions any time |
| Kiwi | `/<ts>/SND`, `/<ts>/W/F`, `/status`, `/VER` | Kiwi clients | as Kiwi's (`doc/m5-kiwi.md`) |
| HPSDR P1 | UDP 1024 | SDR programs (up to 7 receivers, 48 kS/s) | as the protocol's |

HTTP and HTTPS share one port (a TLS handshake is told apart by its first
byte); behind a reverse proxy `[web] trusted_proxies` makes the limits
see the real client.

## 3. Conventions

* JSON in WebSocket text frames, binary data (audio, waterfall, IQ) in
  binary frames, **little endian**.
* Frequencies are **Hz** as JSON numbers (floats allowed), times are
  **UTC**: seconds since 1970 in JSON (`t`), milliseconds in binary
  headers. Levels are dB; `dBFS` is relative to the ADC's full scale.
* Frequencies are the receiver's own. With a converter
  (`radio.freq_offset_hz` in `hello`), the frequency on the air is the
  receiver's plus the offset; clients show that, and tune with the
  receiver's.
* Unknown fields in a message are ignored on both sides; a client must
  ignore unknown message `type`s and unknown binary `kind`s (§8 makes
  this the rule for additions).

## 4. Session

```mermaid
sequenceDiagram
    participant C as client
    participant S as web888d
    C->>S: GET /ws upgrade, with a login cookie or a token
    alt refused (address limit, blocked, daily time)
        S-->>C: busy {msg}, close
    else admitted
        S-->>C: hello {proto, radio, limits, codecs, session, ...}
        S-->>C: state {hz, mode, wf, ...}
        S-->>C: lease {granted, position}
        C->>S: hello {proto: 2, codecs}
        C->>S: tune / mode / audio / wf ...
        S-->>C: state (after each change)
        loop every second
            S-->>C: status, and users / skimmers / spots when changed
        end
        S-->>C: binary audio, waterfall, wide IQ frames
    end
```

* The server speaks first: `hello`, the session's `state` (defaults:
  the receiver's default frequency and mode), then `lease`.
* The client's `hello` names the protocol it speaks (2 or 3); another
  number gets an `error` and close 4004.
* **Receivers are leased.** A session gets an RX channel when one is
  free; otherwise it waits in a queue (`lease {granted: false,
  position: n}`, 1 = next) and can meanwhile listen along with another
  user (`listen`). Audio flows only with a lease or while listening
  along. The waterfall doesn't need a lease.
* Every change the client asks for is answered with the whole new
  `state`, after the server has clamped it to what the receiver can do
  (frequency inside `rf_lo..rf_hi`, waterfall limits, rates). The client
  takes `state` as the truth, not its own request.
* **Limits** (`[limits]`, shown in `GET /api/info`): sessions per
  address, a session time limit, an idle limit (pings don't count as
  activity), daily minutes per address. A minute before a limit the
  server sends an `error` as a warning; at the limit it closes with a
  code from §6.3. Admin sessions have no time limits.

## 5. Messages (protocol 2)

### 5.1 Client to server

| type | fields | what it does |
|---|---|---|
| `hello` | `proto` (2), `codecs` (list) | the protocol the client speaks and the codecs it reads. With `mulaw` among them, audio asked for as `opus` may come as mu-law while the server is short of CPU (each frame's flags say which; `state.codec` stays `opus`). May be sent again to change the list |
| `tune` | `hz` | dial (the carrier); stops listening along |
| `mode` | `mode`, `lo`, `hi`, `pitch` (all but `mode` optional) | demodulator and passband relative to the dial (Hz; missing: the mode's defaults, which `state` then reports); `pitch`: CW tone |
| `audio` | any of: `agc`, `gain_db`, `agc_speed`, `agc_hang_ms`, `agc_decay_db_s`, `nb`, `nr`, `notch`, `squelch`, `squelch_db`, `audio_rate`, `codec` | audio chain; only the fields given change (below) |
| `wf` | `center_hz`, `decim`, `bins`, `fps`, `pack` | the waterfall view (§6.2) |
| `ping` | `t` | answered with `pong {t}` (round-trip time) |
| `share` | `on` | show my frequency to others and let them listen along (default on) |
| `listen` | `user` (a session id, or `null`) | listen along to another user's receiver, or stop |
| `spots` | `on` | the skimmers' spots: the last 30 min (at most 1000), then new ones |
| `name` | `name` | callsign or nickname others see (at most 8 characters; `""`: none) |
| `wide` | `on`, `hz` (default: the dial), `bits` (8 default, or 16), `timestamps` (v3) | wide IQ: the channelizer bin nearest `hz` (§6.4), when `hello.wide` |

Modes: `usb`, `lsb`, `cw`, `am`, `sam` (synchronous AM), `sal`, `sar`
(lower, upper sideband), `sas` (stereo: lower left, upper right), `iq`
(the channel's I/Q as stereo audio), `nbfm`.

`audio` fields:

| field | values |
|---|---|
| `agc` | on/off |
| `gain_db` | without AGC the fixed gain; with it the maximum gain |
| `agc_speed` | `fast`, `medium`, `slow`, `custom` |
| `agc_hang_ms`, `agc_decay_db_s` | with `custom`: hang 0-5000 ms, recovery 1-200 dB/s |
| `nb` | noise blanker threshold (impulse / mean level); 0: off |
| `nr` | noise reduction 0..1; 0: off |
| `notch` | automatic notch (steady carriers out) |
| `squelch`, `squelch_db` | squelch on/off and threshold (channel power, dBFS) |
| `audio_rate` | one of `hello.audio_rates` (12000 default, 24000 where the receiver allows); another value gives the default |
| `codec` | one of `hello.codecs`: `pcm16` (default), `mulaw`, `opus` |

### 5.2 Server to client

| type | fields | when |
|---|---|---|
| `hello` | `proto`, `server` (name and version), `codec`, `audio_rate`, `audio_rates`, `codecs`, `radio`, `limits`, `session`, `class`, `spots`, `wide` | first |
| `state` | `hz`, `mode`, `lo`, `hi`, `pitch`, `agc`, `gain_db`, `agc_speed`, `agc_hang_ms`, `agc_decay_db_s`, `nb`, `nr`, `notch`, `squelch`, `squelch_db`, `audio_rate`, `codec`, `wf`, `share`, `listen`, `name` | after connecting and every change, also one the server makes (listening along, a followed user's move) |
| `lease` | `granted`, `position` | after connecting and when it changes |
| `users` | `users`: `[{id, name?, hz?, mode?, rx}]` | when the list changes: others who share (`hz`, `mode` when they do; `rx`: they have a receiver) |
| `skimmers` | `skimmers`: `[{mode, dial, lo, hi, on}]` | when changed: the background decoders and the RF range each decodes (`on`: it has a channel) |
| `spots` | `spots`: `[{t, mode, band, dial, hz, snr, dt, msg, call?, grid?, drift?, dbm?, uncertain?}]` | after `spots {on: true}` and with each new batch, oldest first |
| `status` | `adc_overloads`, `clock_ppm`, `audio_drops`, `wf_drops`, `hw_rate_ok`, `cpu?`, `temp_c?`, `rf_atten_db?` | every second |
| `pong` | `t` | after `ping` |
| `busy` | `msg` | admission refused, before the close |
| `error` | `msg` | a bad message, a refused request, a limit's warning, a kick |

`hello` details:

* `radio`: `backend`, `variant` (`hf`, `vhf`), `adc_hz`, `rx_rate`,
  `rf_lo`, `rf_hi` (the tunable range), `wf_decim_min`, `wf_decim_max`,
  `freq_offset_hz` (absent: 0).
* `limits`: `bins_max`, `fps_max` for the waterfall.
* `session`: this session's id, as others see it in `users`.
* `class`: `web`, `guest` (a visitor on a receiver that leaves channels
  open without the listener password) or `admin`.
* `spots`, `wide`: the server runs skimmers / can give wide IQ.

`spots` fields: `t` slot start; `band` such as `"40m"` (`""` outside
the amateur bands); `dial` the skimmer's USB dial; `hz` the signal (its
lowest tone); `snr` dB in 2.5 kHz; `dt` s; `msg` the decoded text;
`call`, `grid` when the message has them; WSPR's `drift` (Hz) and
`dbm`; `uncertain`: possibly a false decode.

## 6. Binary frames

Each starts with `kind` (u8) and `flags` (u8). A client ignores kinds it
doesn't know.

### 6.1 Audio (`kind` 1)

| offset | type | |
|---|---|---|
| 0 | u8 | kind = 1 |
| 1 | u8 | flags: 1 overload (ADC), 2 gap (samples lost before), 4 stereo, 8 mu-law, 16 Opus |
| 2 | u16 | count: samples (both channels' when stereo) |
| 4 | u32 | seq |
| 8 | u32 | sample rate |
| 12 | f32 | channel power before AGC (dBFS): an S-meter |
| 16 | | payload |

Payload: PCM16 (`count` × i16), mu-law (`count` bytes, G.711), or one
Opus packet of 20 ms that decodes to `count` samples. Stereo is
interleaved, left first (modes `sas`, `iq`).

### 6.2 Waterfall line (`kind` 2)

| offset | type | |
|---|---|---|
| 0 | u8 | kind = 2 |
| 1 | u8 | flags: 1 overload, 2 first line of a new view, 4 stale (no new samples since the last line), 8 packed |
| 2 | u16 | bins |
| 4 | u32 | seq |
| 8 | f64 | centre of the first bin (Hz) |
| 16 | f64 | bin width (Hz) |
| 24 | f32 | `db0`: the level of value 0 (dBFS) |
| 28 | f32 | `db_step`: dB per value |
| 32 | f64 | UTC ms of the end of the line's interval |
| 40 | | `bins` × u8 levels, or packed |

A level is `db0 + v × db_step`. The levels are **absolute**: the page's
automatic levelling is done in the page, so a program can compare lines
across time (the antenna checks in `STATUS.md` were made this way).

The view (`wf`): `decim` is rounded up to a power of two within
`wf_decim_min..wf_decim_max`, and the span is `adc_hz / decim`;
`center_hz` is moved so the span stays inside the range; `bins` is a
power of two, 256-4096; `fps` 1-30. The applied view is in `state.wf`.

Packed lines (`pack: true` asked, flag 8; `crates/web/src/wfpack.rs`):
bits most significant first; per block of 64 bins, a 3-bit Rice
parameter k, then per bin the zig-zagged difference from the previous
bin (the first from 128; 0, -1, 1, -2 ... → 0, 1, 2, 3 ...) as
`u >> k` ones, a zero, and `u`'s low k bits; padded to a byte. A line
that wouldn't shrink is sent unpacked.

### 6.3 Close codes

| code | why |
|---|---|
| 1008 | kicked by the admin, or its API token revoked |
| 1013 | refused at admission (after `busy`) |
| 4001 | session time limit |
| 4002 | idle limit |
| 4003 | daily minutes used |
| 4004 | protocol version not supported |

Before the upgrade: HTTP 401 `login required` when a listener password
is set and the request has no login or token that may listen; HTTP 403
`origin not allowed` for a page from another site (§8.4).

### 6.4 Wide IQ (`kind` 3)

One channelizer bin: 60 kS/s complex, clean within ±21 kHz of its
centre. At most 4 streams on the receiver at a time (about 1 Mbit/s
each with 8-bit samples), one per client address (IPv6: its /64;
admins, unlimited tokens and `[limits] trusted` addresses aren't
limited), and only for a session with a receiver of its
own (not while it waits for one; it stops if the receiver is taken).

| offset | type | |
|---|---|---|
| 0 | u8 | kind = 3 |
| 1 | u8 | flags: 2 gap, 4 i16 samples (else i8), 32 time (§8.5) |
| 2 | u16 | count: complex samples (2048 a frame) |
| 4 | u32 | seq |
| 8 | u64 | the first sample's frame number (continuous across frames) |
| 16 | f64 | the bin's centre (Hz) |
| 24 | f32 | sample rate |
| 28 | f32 | scale: a sample is v × scale (1.0: a full-scale sine) |
| 32 | | `count` × (I, Q) |

Each frame is scaled by its own peak; use `scale` on every frame. With
flag 32 (asked for with `timestamps: true`) an f64 at 32 is the first
sample's UTC (s), and the samples start at 40.

## 7. JSON endpoints

With a listener password set, the public ones need a login as `/ws`
does (unless the receiver leaves channels open). Errors are an HTTP
status with a short text or `{"error": "..."}`.

The machine-readable form is `GET /api/openapi.json` (§8.4).

### 7.1 Public

| endpoint | returns | stable (proposed) |
|---|---|---|
| `GET /api/version` | `server`, `version`, `proto`, `proto_min`, `features` (no login) | yes |
| `GET /api/openapi.json` | this section as OpenAPI 3.1 (no login) | yes |
| `GET /api/status` | `radio`, `sessions`, `adc_overloads`, `clock_ppm`, `hw_rate_ok`, `rx_frames`, `rx_lost_frames` | yes |
| `GET /api/spots?since=&mode=&band=&limit=` | `{spots: [...]}` as §5.2, oldest first; `since` UTC s (default: 30 min ago); `limit`: only the newest so many (since v0.24.0; use it, 30 min can be 10 000) | yes |
| `GET /api/markers?lo=&hi=&src=&region=` | frequency labels in `lo..hi` Hz; `src` any of `eibi,utility,amateur,own,dx` | yes |
| `GET /api/markers/info` | the label sources, region, EiBi season | yes |
| `GET /api/bandplan?region=` | a region's amateur band plan and other services' bands | yes |
| `GET /api/info` | name, location, station, description, privacy, the visitor rules | yes |
| `GET /api/info/photo`, `/api/info/licences` | the photo; the third-party licences | yes |
| `GET /api/freedv/stations` | FreeDV stations on the air, from the FreeDV Reporter (`[freedv]`), with the chance of hearing each; asking keeps the receiver's connection to the reporter for a minute | experimental |
| `GET /api/propagation` | the VOACAP forecast and its inputs, and the space weather (`space`: NOAA's scales, Kp and its forecast, solar flux and A index, X-rays, solar wind, aurora and absorption at the receiver and on each path, `muf`: the highest usable frequency now on each path, null where it wasn't measured; `pending`: newer is on its way, ask again in a few seconds) | experimental |
| `GET /api/spaceweather` | the status bar's part of it: `scales`, `indices`, `kp_now` | experimental |
| `GET /api/propagation/modes?from=LAT,LON&to=LAT,LON&mhz=F[&t=UNIX]` | one path's sky-wave modes (VOACAP) for each hour of `t`'s month: `{year, month, hour, ssn, ssn_source, hours}`, `hours[h]` the modes at h UTC, least lossy first (`hops`, `layer`, `elev_deg`, `delay_ms`, `vheight_km`, `loss_db`); a CORS answer for `[web] allowed_origins` | experimental |
| `GET /api/map/info`, `/api/map/dx` | the receiver's locator; live DX spots with places | experimental |
| `GET /api/safe` | whether the receiver runs in safe mode | yes |
| `GET /api/update` | `current` OS version, `newer` (the newer release found by the update check, or null), `installed` (it waits for a reboot) | experimental |
| `GET /api/auth` | the caller's role and which passwords are set | yes |
| `POST /api/login {password, admin}`, `POST /api/logout` | a login cookie (`web888d`, 12 h) | yes |

### 7.2 Admin

`/api/admin/...` with an admin login: `sessions` (list, kick, ban),
`leases`, `config` (get, validate, put; `schema`; `[web]` settings the
pages couldn't start with are refused), `password`, `stats`,
`restart`, `atten`, `adc`, `skimmers`, `ovl` (the overload log), `logs`,
`markers` (own labels as CSV), `info/photo`, `backup`, `restore`,
`update` (status, check, install, reboot), `bootloader`, `safe/leave`.
The cookie is SameSite=Strict, so other sites can't drive a logged-in
browser; and any `/api/` request that changes something (not GET, HEAD
or OPTIONS) and comes with the login cookie is refused (403) unless it
comes from the receiver's own pages: `Sec-Fetch-Site` `same-origin` or
`none`, and an `Origin` with the request's host and port (behind a
trusted proxy, its `X-Forwarded-Host`). That covers a page on a sibling
subdomain or another port of the same host, which SameSite doesn't, and
the POSTs without a body. Requests with an API token (`Authorization:
Bearer`) and without either header (programs) aren't affected.

These are the admin page's API. **Proposed:** documented here as they
are, but marked unstable: their shapes follow the admin page and may
change in any release. The few worth automating (sessions, stats, the
overload log, update status) can be promoted to stable on request.

## 8. Proposed for version 3

### 8.1 Versioning and compatibility (**built**, except the stable and experimental marks)

* `proto` is 3. The server accepts 2 and 3 for at least two releases
  after 3 ships, so the page and programs needn't change at once.
* `hello` (server) has `features`: names for what this server can do.
  Now: `ids`, `listen`, `share`, `name`, `wfpack`, `agc-custom`,
  `notch`, `squelch`, the codecs (`pcm16`, `mulaw`, `opus`),
  `audio-rates` (more than one), `spots` (skimmers run), `wide` (wide
  IQ), `timestamps` (§8.5). They replace the separate booleans over time. A client checks a
  feature before using it, not the version number.
* **Additions don't change the version**: new optional fields, new
  message types, new binary kinds and flags, new features. Clients
  must ignore what they don't know (§3). **Changes and removals do**,
  with the old form kept for two releases and listed in the release
  notes.
* Every message and field in §5-6 is **stable** unless marked
  **experimental** here; experimental ones can change in any release.
  Proposed experimental at the start: `wide`, `listen`, the
  `skimmers` list.
* A client `hello` with an unsupported `proto` gets `error` and close
  4004, instead of a session that goes on misunderstanding each other.

### 8.2 Request ids (**built**)

A client may put `id` (a number, or a string of at most 64 characters)
in any message; the server copies it into every message that answers
it (`state`, `error`, `pong`, `spots`, ...), also into the `error` for
a message it couldn't parse. Without it, a program
can't tell which of several requests an `error` was about.

### 8.3 Tokens (**built**)

A browser login is awkward for programs (a password in a script, a
cookie jar, 12 h expiry), so:

* The admin creates **API tokens**: a name, a scope, an optional
  expiry. The token (`w888_` and 64 hex digits, random 256 bit) is in
  the answer only; the config keeps its BLAKE2b hash (`[[auth.tokens]]`).
  * `GET /api/admin/tokens`: the list (no secrets);
  * `POST /api/admin/tokens {name, scope, expires_days?, unlimited?}`:
    a new one, `{name, scope, created, expires, unlimited, token}`;
  * `DELETE /api/admin/tokens/<name>`: revoked; its sessions end.
* Scopes: `read` (the public JSON, §7.1: spots, labels, info,
  propagation; no receiver), `listen` (also `/ws`, as a listener
  login), `admin` (also the admin API, as an admin login).
* Sent as `Authorization: Bearer <token>` on HTTP and on the WebSocket
  upgrade (programs can set the header; browsers can't, so the page
  keeps the cookie).
* A token session is an ordinary listener: it takes a lease from the
  same pool, counts against the limits and shows in the admin's session
  list with the token's name (`token`). A token made `unlimited` (a
  recorder) is spared the per-address, session, idle and daily limits,
  as an admin is.
* The admin page's Passwords tab has an **API tokens** card for all of
  this (`ui/tools/cdp/tokens.mjs` checks it).
* Kiwi and HPSDR stay as they are (Kiwi has its own password; HPSDR is
  for the local network).

### 8.4 Other changes

* **Built:** `Origin` check on `/ws`, as defence in depth:
  SameSite=Strict already keeps the cookie out of a WebSocket that
  another site opens, but an open receiver (no listener password)
  accepts such sessions today, which lets another site's page use the
  receiver's channels from its visitors' browsers. A page's Origin must
  name this receiver's host (the Host or X-Forwarded-Host name, any
  port) or be in `[web] allowed_origins` (`"*"`: any). Programs send no
  Origin and aren't affected. Kiwi's stream endpoints are checked the
  same way (Kiwi programs send no Origin).
* **Built:** every answer has `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer`, `X-Frame-Options: SAMEORIGIN` and a
  Content-Security-Policy that allows the UI's own scripts, workers,
  styles and WebAssembly only (`crates/web/src/lib.rs` `CSP`).
* **Built:** `GET /api/openapi.json`, without a login: the JSON
  endpoints as an OpenAPI 3.1 description (`crates/web/src/openapi.json`,
  with the server's version), each operation marked `x-stability`
  (`stable`, `experimental`, `unstable`). CI checks it both ways: every
  route in the source is described and nothing else is, and the public
  and admin GET answers of a test server match their schemas strictly
  (a field not described fails, as does a required one missing). The
  admin answers' schemas are open (`unstable`).
* **Built:** `GET /api/version`, without a login (for a client to say
  "this receiver is too old"): `{server, version, proto, proto_min,
  features}`.

### 8.5 Sample timestamps and the receiver's clock (**partly built**)

Built: the timebase with the host clock as its reference (`ntp`,
`holdover`, `none`), timestamps on audio frames and the `timebase`
message; the page's time-code, FT8/FT4/FT2/WSPR/LQ8 and JS8 decoders use them
(and RBU decodes); wide IQ frames' times; the time-code monitor on the
unit (`[timecode]`), whose stations feed the system clock through
chrony (`[timesync]`); the board's GPS through the FPGA's PPS stamp
(`source` `gps`, §8.6; on units with a GPS antenna since 2026-12-03).
Not yet: the timebase taking a time-code station as its own reference
(`source` stays `ntp` while chrony follows the stations), the
waterfall's times from the timebase.

Programs and the page's own decoders want to know when a sample was
received at the antenna, not when it reached them: a time-code decoder
can then compare the station's time with the reception time, without
the network's and the buffers' delays. TDoA needs GPS (µs); for the
rest a clock disciplined by NTP or a time-code station is enough, and a
time-code station also serves air-gapped receivers.

**Two oscillators.** The ADC clock (122.88 MHz, the samples' rate and
every frequency the receiver shows) and the CPU's (the system clock,
which NTP or chrony steers). They are measured apart:

* the ADC clock against a reference: GPS PPS (the FPGA latches the
  sample counter at each pulse; `clock_ppm` today), or an LF time-code
  carrier measured in the samples themselves (their carriers come from
  atomic clocks; a minute of DCF77 at night gave the remote unit's
  ADC clock as +0.31 ppm, ±0.05 ppm per 10 s). With `[timecode]
  correct_clock` the second corrects the clock where there's no PPS:
  the median of the atomic LF stations' `adc_ppm` over the last 10
  minutes (5 at least; not WWV, BPM or RWM, whose shortwave carriers
  are ambiguous beyond ±0.05 ppm and shifted by the ionosphere), applied
  when it moves by more than 20 ppb; a
  PPS takes over within seconds and keeps the clock for 30 s after its
  last pulse (`clock_source` says which; the carrier measurement is
  against the nominal rate, so it sees the oscillator's own error
  whatever is applied);
* the system clock against the ADC clock through the timebase below,
  hence against whatever disciplines that.

Both are logged with the board temperature (`temp_c`), so their
temperature dependence can be learned and used in holdover.

**The timebase.** Each hardware block has a continuous sample counter
(`first_frame`) and the system time it was read at. A smoothed fit of
counter against time (rate: the ADC clock as disciplined) gives every
sample a UTC time, without the read jitter, with:

* `source`: `gps`, `timecode` (which station), `ntp` (the system clock,
  disciplined), `holdover` (no reference now: the last rate and
  offset carried on), or `none` (never had one);
* `uncertainty` (s): from the source, and in holdover growing with the
  time since the last reference (the last rate's uncertainty times the
  elapsed time, plus a temperature term once learned).

**References come and go.** Time-code stations aren't heard around the
clock (LF sky wave at night and absorption by day, HF stations with
propagation; scheduled maintenance; local noise such as power-line
meter traffic, which buries DCF77 at the remote unit while it lasts),
and NTP needs a network. The receiver keeps time on its
own oscillators meanwhile:

* in order of preference: GPS, then a time-code station heard well
  enough (its quality measured, bursts of local noise skipped), then
  NTP; any of them can be absent;
* without any, `holdover`: the ADC rate learned last (with its
  temperature model) carries the timebase, and chrony's own holdover
  (its drift file) carries the system clock; the uncertainty grows
  until a reference returns, which then pulls the clock in by slewing,
  not by a step (a step only at start, when the error is large);
* a reference that disagrees with the others beyond its uncertainty is
  dropped (a wrong station, a bad decode).

**In the protocol** (feature `timestamps`):

* **Built:** `audio {timestamps: true}` (in `state` as `timestamps`):
  audio frames carry flag 32 and an f64 at offset 16, the UTC (s) of
  the frame's first sample at the antenna (the audio chain's filter,
  notch and NR delays subtracted, `AudioChain::delay_s`); the payload
  follows at 24. Clients that don't ask see no change. The FPGA's own
  channel filter is taken off too, with GPS or without (without it only
  since 2026-12-22: those times were 1.2 ms late). The transfer's least
  delay isn't (covered by the uncertainty; with GPS it doesn't matter).
* **Built:** a `timebase` message when timestamps are turned on and
  every 10 s while they are: `{source, uncertainty?, adc_ppm?}`
  (`uncertainty` in s, absent with `source` "none"; `adc_ppm` once the
  fit spans a minute).
* **Built:** `wide {timestamps: true}`: wide IQ frames carry flag 32
  and an f64 at offset 32, the UTC (s) of the frame's first sample
  (§6.4); the bins have their own timebase, fitted the same way to
  their frame counter. The bin's own filter delay isn't subtracted yet.
* **Proposed:** `station` in `timebase` for a time-code reference; the
  waterfall's line times from the same timebase.

(2026-12-24: with a tuner of 64 receivers each station has an RX channel
of its own, 12 kS/s with the carrier at 0 Hz, instead of a share of a
60 kS/s bin: most of the monitor's CPU was mixing and filtering that. The
channel is tuned by the ADC clock's nominal rate, so its carrier shows the
clock's error as a bin does. The rest below is the same.)

**Time-code stations on the unit.** **Built (measuring):** with
`[timecode] enabled`, web888d watches the bin nearest `centre_hz` (60 kHz:
MSF, RBU, DCF77) and reports each station's minute: carrier level and
SNR, keying depth, decoded or not and confirmed by the minutes before or
not (the checks alone pass some wrong times: on the unit, about one DCF77 minute
in 40 came out hours off), how late a confirmed minute's start is by the
timebase, the ADC clock's error from the carrier's frequency
(`adc_ppm`, next to the timebase's own `tb_ppm` against NTP), and the
bin's noise floor (median and 90th percentile of the seconds). With them, each minute, the system's clocks against the ADC clock: the
PS crystal as it runs (`raw_ppm`, `CLOCK_MONOTONIC_RAW`) and as NTP steers
it (`sys_ppm`), the kernel's frequency correction and the SoC's
temperature: how far the system clock would drift without NTP. As
metrics (`timecode_*`, `doc/metrics.md`) and a JSON line per station and
minute in `timecode.log` (state directory). The decoders' own offsets,
from a synthetic test: MSF about 0 ms, DCF77 about +4.6 ms. Each
confirmed minute also gives the system clock's error by that station
(`offset_ms`: true minus system time, the lateness less the path from
the transmitter, by `[station] locator`, and the decoder's and
receiver's own delay, calibrated against GPS on 2026-12-24, on RX
channels: RBU 0.0 ms, MSF 2.1 ms, DCF77 2.3 ms, TDF -17.2 ms) and its scatter over the last
15 minutes (`sigma_ms`; on the unit RBU about 0.3 ms, MSF and DCF77 2-3
ms: their keying's 5 ms steps, gone since server 61f1ed9: the second's
phase is interpolated between the envelope's 5 ms frames).

**Which stations** (`[timecode] region`, 2026-11-21): with `stations`
empty, "auto" watches those within reach of the receiver (each
station's typical reach, by `[station] locator`), or a region's:
"europe" (DCF77, MSF, RBU, TDF, DCF39, HGA22, DCF49), "north-america"
(WWVB), "east-asia" (JJY on 40 and 60 kHz, BPC), "all". An explicit
`stations` list overrides it. Each station costs ~0.5-1 % of the A9's
core, so a receiver watches only what it can hear. Tested on GPS-timed
recordings from public KiwiSDRs near the stations (2026-11-21): WWVB
(Nebraska), JJY 40 kHz (Saitama), JJY 60 kHz (Hiroshima, Okayama;
2026-11-22, after the monitor stopped taking 40 kHz for JJY in a bin
at 60 kHz) and TDF (near Paris) decode every minute; their decoder offsets are provisional (the Kiwi's own IQ delay
is in them). Fixed on the way: the impulse blanker locked shut after a
long low (WWVB's 0.8 s at -17 dB, JJY's -20 dB, MSF's 0.5 s off); and (2026-11-22) WWVB's second 0 read as a 0 in minutes whose second 1 is a 1 (the up level over two markers and a 1: now at least the 90th percentile for stations down half the time), which held back its first minutes; WWVB's recording now confirms 18 minutes of 20 (was 11), WWV's 14 (was 10).

**TDF** (ALS162, 162 kHz, Allouis; **built**): DCF77's code as phase
modulation, a cycle of about ±0.9 rad centred on each second's start, a
second one centred on 100 ms for a 1, none in second 59; 150-800 ms of
each second carry other phase modulation. The envelope receiver reads
1 - |phase deviation| (5 ms, against the carrier's phase over a second)
on a fixed scale, and DCF77's decoding does the rest; on the Kiwi
recording its minutes' lateness scattered under 0.1 ms. In the 150 kHz
bin with DCF39.

**BPC** (68.5 kHz, Shangqiu, Beijing time; **built**, 2026-11-22): the
carrier reduced 0.1, 0.2, 0.3 or 0.4 s at each second's start (a base-4
digit), not at all at seconds 0, 20 and 40; each 20 s frame carries
its number, the hour (of 12, with an afternoon flag), minute, weekday,
day, month and year and two parity digits; a minute passes when two of
its frames pass and agree. The layout was read from KiwiSDR recordings
(Hsinchu and Okayama, 2026-11-22) and checked against their time:
Hsinchu's (24 dB·Hz) decodes most minutes, Okayama's (22 dB·Hz) none
with the envelope receiver. On Okayama's GPS time the carrier drops
1.2 ms after the second (its path less); the decoder offset (7.1 ms)
is provisional. A KiwiSDR in Taiwan (BM2KVV) heard nothing on 68.5 kHz
at three times of day.

**WWV/WWVH** (HF; in the monitor 2026-11-22): AM, the 100 Hz BCD
subcarrier read from the carrier's envelope by the page decoder's
code. Watched in the bin nearest `centre_hz` (set it to the carrier,
e.g. 10000000; not chosen by region). A KiwiSDR recording in Kansas
(10 MHz, night) decodes about two minutes in three, as the page
decoder does. The code has no parity: an unconfirmed minute can be
wrong (with both stations heard, minutes of other years pass).
The two transmitters send the same code; the receiver tells them by
their tones (`Minute::transmitter`): second 0's 800 ms minute tone
(WWV 1000 Hz, WWVH 1200 Hz) against the other seconds' power at each,
and the 5 ms ticks of seconds 1-44 (less 29), the strongest 5 ms window
within 25 ms of the second (the two arrive over different paths). The
minute tone decides (above +6 dB at one, under +3 dB at the other), the
ticks only veto (a strong WWV's tick spills to -4 dB at 1200 Hz); at
the hour (1500 Hz from both) and with both heard there is no answer.
In the monitor the low-pass's gain at the two tones is divided out,
and only minutes with a transmitter count toward the clock, a WWVH
minute by its own path (the lateness shown is as if from WWV). Decoder
offset 0.8 ms (provisional): Lincoln, Nebraska, 702 km, 10 MHz, 12
GPS-timed minutes 3.9 ms late (median, 0.3-7.6) on a 3.12 ms sky path.
Heard 2026-11-22 ~16:40 UTC: WWV only in Hawaii (Maui, 5 MHz, the
tick 17 ms late), both in northern California (10 MHz: WWV's tick at
7 ms, WWVH's at 17 ms; no answer), WWVH ahead in New Zealand (10 and
15 MHz).

**BPM and RWM** (HF; ticks only, 2026-11-22): no time code, so their
minutes are named by the receiver's clock (the nearest minute, when
within 20 s) and give the second's phase. BPM (Pucheng; 2.5, 5, 10, 15
MHz, AM): a 10 ms 1 kHz tick each second, sent 20 ms before UTC's
second, 300 ms at the minute; UT1's 100 ms ticks or none in some
minutes (not used). RWM (Taldom; 4996, 9996, 14996 kHz, a keyed
carrier): on 100 ms each second, 500 ms at the minute, a second pulse
at 200-300 ms in DUT1's seconds (reported as read). Both decode every
minute of UTC ticks in KiwiSDR recordings (BPM from Taiwan and
Hiroshima, RWM from southern Finland). RWM's format varies by minute
(2026-11-22, 4996 kHz): second ticks (e.g. 12:40-12:48, 13:16-13:19),
ten pulses a second (40 ms, then 20 ms every 100 ms; 13:20-13:30: read
as 'P', the minute fails), a steady carrier, or none. Their receivers
have no impulse blanker: with the carrier off most of the second its
average stayed low and each pulse's start was blanked, so a pulse read
14 ms late on a clean signal and less on a noisy one (2.2 ms without).
Offsets (provisional, GPS-timed KiwiSDR recordings, 13 UTC): the path
is the sky wave's (hops off a layer at 300 km, at most 3500 km each),
which is ±0.2 ms by the layer's height and more when the hops change.
BPM -18.1 ms (its 20 ms advance and the decoder's 1.9 ms; measured
-17.7 from Taiwan, 1583 km, and -19.0 from Hiroshima, 2083 km). RWM
6.2 ms (Elimäki, 785 km, three minutes 8.9-9.9 ms late: its pulse rises
4.8-6.4 ms after UTC's second there and ends at ~107 ms).

**CHU** (Ottawa): not built; its shortwave broadcasts ended on
2026-06-22 (none heard from five KiwiSDRs at 500-1700 km on 3330,
7850 and 14670 kHz, 2026-11-22).

**EFR's teleswitch stations** (**built**, 2026-11-20): DCF39 (139 kHz),
HGA22 (135.6 kHz) and DCF49 (129.1 kHz) send a time telegram every 10 s
(FSK ±170 Hz at 200 Bd, FT1.2 frames; `crates/timecode/src/efr.rs`
has the format). Listed in `[timecode] stations` they are watched in
the 120 kHz bin (a second bin: about 0.8 % of the A9's core for DCF39).
Each telegram's start bit is timed against its 10 s mark; a minute
reports their median (`late_ms` about 1206 ms for DCF39: the station
sends 1.2 s after the mark). On the recorded hour of 2026-11-19 DCF39
decoded every minute, its minutes' lateness within ±0.07 ms: by far
the steadiest source here, though its carrier isn't an atomic clock's
(no `adc_ppm` from it). HGA22 and DCF49 are too weak by day at the
remote unit; their offsets are provisional (±1-3 ms).

The time-code decoder
(`crates/timecode`) runs on the unit as well as in the page, watching
one channelizer bin: about 3 % of the A9's core for three stations on a
recorded bin (`crates/web/examples/tcbench.rs`; 5.3 % before the
2026-11-20 work: a NEON filter, block mixing, sliding order statistics
in the decoders, tables for RBU's phase demodulation), with the
monitor's own CPU per minute as `cpu_pct`. It ranks above the FT8/FT4
skimmers in the load shedding: their decoders run at idle priority,
and when the monitor loses data (it fell behind) the skimmers shed
bands first, a band every 15 s while the losses go on, down to none (a
shed band stops its channel's DSP too); only then does the monitor
shed its own noisiest station (`shed`), keeping one, back after 30
minutes without a loss. With another usable source in chrony (GPS, NTP)
the stations also give way to the listeners (`Yielding` in
`crates/web/src/tcmon.rs`): one, the noisiest first, whenever a listener
would have to wait for an RX channel that a station holds, or when the DSP
workers have been short of CPU (shed level 2 or more) for 10 s. One always
stays. They come back one a minute after 10 minutes without need, with
8 channels to spare, and all at once if the other source is lost. A bin centred at 60 kHz
covers MSF (60 kHz), RBU (66.67 kHz, phase-modulated: 10 bits a second,
each on the tenth of a second after a 5 ms gap in the carrier) and
DCF77 (77.5 kHz) at once;
which serve best (day, night, local noise) is to be measured with a
day-long recording first. From them: the ADC rate (the carrier's phase),
and the epoch (the second markers, ~1 ms; DCF77's phase code, perhaps
10-100 µs), corrected for the path from the station (from the
receiver's locator).

**The system clock: chrony** (**built**, os ≥ 426aa87). The OS runs
chrony instead of systemd-timesyncd: several NTP servers combined and
cross-checked, a drift file for holdover (on `/config`), a quick start
without a battery-backed clock, and reference clocks. web888d hands
chrony its time sources over chrony's socket reference clock (`refclock
SOCK /run/chrony.web888.sock refid LF`, as gpsd does), so an
air-gapped receiver's system clock follows the stations too
(`[timesync]`, `crate::timesync`):

* any source (the time-code stations now; the EFR teleswitch telegrams
  or GPS later) submits samples: the system clock's offset, when, and
  its own standard error; nothing else is needed to add one;
* a station's offset is measured against the system clock as it is
  lately, not through the timebase's fit: the last 20 s of the stream's
  reads, the stream's rate from the atomic carriers (else the
  timebase's). The fit spans ten minutes; against a clock that chrony
  steers it lags by minutes, and a loop closed over it swings ever
  wider (the LF-only trial of 2026-11-20: ±1.5 s within two hours);
* once a minute, at second 10, the samples since the last time are
  combined, one per source: an offset of 0.5 s or more needs two
  sources agreeing within 20 ms (a wrong decode doesn't set the clock;
  for whole hours, as a misread date or zone gives, two that don't send
  the same code: DCF77 and TDF count as one, and so do the EFR stations),
  with two or more a source beyond 4 of its errors (at least 3 ms) from
  their median is left out, the rest are weighted by their errors;
* a station's error is its scatter over its last 15 minutes together
  with its calibration's uncertainty (`Station::calibration` in the
  timecode crate: 0.3 ms for RBU and DCF39, 0.5 for DCF77 and MSF, 1 for
  the ones calibrated on KiwiSDRs only, 2 for WWV and the weak EFR
  stations), or the minute's distance from its recent median when that
  is larger: at dusk and dawn a station's arrival moves within minutes;
* a minute less sure than `[timesync] max_sigma_ms` (0.5 ms) is pooled
  with the next ones, their weighted mean sent once it is that sure; at
  `pool_minutes` (10) a pool still unsure is sent only if its offset is
  beyond three of its errors, else dropped, and chrony holds the clock
  on its frequency. On the remote unit's two days of minutes
  (2026-11-21/22: RBU, DCF39, DCF77, MSF, TDF) this takes the samples'
  error from 0.35 / 3.7 ms (90th / 99th percentile) to 0.24 / 0.5 ms,
  dawn's and dusk's worst from 10 to 1.6 ms, with chrony holding over at
  most ~50 minutes; in the LF-only trial of 2026-11-20 the dawn hours,
  with only MSF and DCF77 left, moved the clock 2-5 ms and its frequency
  by 11 ppm. The result goes to chrony, stamped with the time it was
  measured (the newest minute's samples' median; older than 100 s: not
  sent);
* `[timesync] trim_ms` adds a calibration per source; `chrony_socket`
  empty: measured only;
* chrony.conf gives the LF clock a 20 ms delay: while NTP is reachable
  it dominates, and the stations carry the clock when it isn't. Metrics
  `timesync_*` (`doc/metrics.md`).
* the admin page's **Clock** tab (`GET /api/admin/clock`, admin only):
  chrony's tracking (reference, offset, frequency, error bound, leap
  status) and sources (state, reach, offset; from `chronyc -c`), the
  kernel's clock discipline, what goes to chrony (the last combined
  sample, each source's offset and minutes used or left out), the
  time-code stations (SNR, minutes, lateness, clock offset and scatter,
  the bins' floors, the ADC clock and the CPU crystal, the monitor's
  CPU) and the receiver's timebase; `ntp_server`: serving the LAN (the
  setting, whether chrony took it, its NTP requests and drops from
  `chronyc serverstats`).
* **NTP for the local network** (`[timesync] serve_lan`, off by
  default; `POST /api/admin/clock/serve {"enabled": bool}`, the Clock
  tab's switch, which spells out the risks first): web888d (`ntpserve`)
  runs `chronyc allow` for 10/8, 172.16/12, 192.168/16, 169.254/16,
  fc00::/7 and fe80::/10, or `chronyc deny all`, when it changes and
  every 10 minutes while on (a restarted chronyd forgets). chronyd then
  opens UDP 123 (checked on the unit, 2026-11-22) and serves the clock
  at stratum 1 on the LF clock, or as unsynchronised with no usable
  source. For a station with poor Internet (a DXpedition): the shack's
  computers take the receiver's time. Global addresses (IPv6's, the
  Internet's) are not served; port 123 shouldn't be forwarded to it.

**The page** (**built**). While its time-code, FT8/FT4/FT2/WSPR or JS8
decoders run it asks for timed audio, and their sample clocks take the
frames' antenna times instead of estimating them from when the audio
arrived. The time-code panel compares each minute's time with the
antenna time of its first sample: what is left is the path from the
station and the receiver clock's error, a check on the clock; it also
shows the receiver's clock (source, uncertainty, ADC ppm). How far the
listener's own computer is off isn't shown: the network delay can't be
told apart from that offset without more (a measured round trip).

### 8.6 The board's GPS (**built**; in use on two units)

The Web-888 has a GNSS receiver on the PS UART 1 (`/dev/ttyPS1`, 8N1;
an ATGM336H, CASIC firmware, a multi-GNSS module talking NMEA 4.1: GN for the solution, GP, GL
and BD for the satellites, its antenna in TXT as `ANTENNA OPEN`, `OK` or
`SHORT`) and its PPS on EMIO GPIO 54, which the kernel stamps
(pps-gpio, `/dev/pps0`) and the FPGA counts in ADC clocks (the PPS
FIFO, §8.5's `clock_ppm`). web888d (`[gps]`, crate `web888-gps`):

* sets the receiver's speed: it starts at 9600 baud, too slow for its
  default output (~1020 bytes/s against 960: reports queue up to ~3 s
  late and an 8-bit reader can stay out of step on a line that never
  idles). At start web888d listens at `[gps] baud` (default 38400);
  hearing nothing there but NMEA at 9600 (read 7-bit, which keeps step),
  it sends `$PCAS01` (CASIC: the speed, until power-off; not saved, so
  the receiver's flash keeps its default) and listens again. A receiver
  that doesn't take it is read at 9600, 7-bit. `baud = 9600` probes
  nothing and sends nothing. No sentence for 15 s: the port is opened
  and probed again. The speed in use is the status's `baud`, and
  `baud_set` whether this start set it;
* reads the NMEA and groups each second's burst of sentences (a pause
  or a new time label starts the next): the fix (mode, quality,
  satellites used, HDOP, position, altitude), the satellites in view
  with their C/N0 and whether the fix uses them, the antenna, the
  receiver's other texts;
* waits on `/dev/pps0` for each edge's system time, and names each edge
  by the report that begins within 0.95 s after it (`label_shift_s` for
  a receiver that names the next pulse instead). Once three seconds in
  a row pair with offsets agreeing within 10 ms, each edge's
  `UTC - system time` (+ `pps_delay_ms`) goes to chrony's SOCK socket
  (`refclock SOCK /run/chrony.gps.sock refid GPS`, in the OS image's
  chrony.conf), stamped at the edge: what gpsd would send, without
  gpsd. Labels before 2025 aren't believed (a receiver's clock before
  its first fix, or past a GPS week rollover);
* steers chrony's choice (`[gps] chrony_refid`, default `GPS`; empty
  leaves chrony alone): chrony keeps a silent refclock selected (seen
  with the antenna unplugged: `#* GPS`, reach 0, through fresh NTP
  samples). 10 s without a sample sent, after some were, web888d runs
  `chronyc selectopts GPS +noselect`, `reselect`, `burst 4/4` (chrony
  on NTP and LF within ~10 s); 30 steady seconds later,
  `selectopts GPS -noselect` and `reselect`. The first steady stretch
  after a start lets it back too (web888d may have stopped while it was
  out). `pps.chrony_noselect` says it is out; both changes are logged;
* with `[gps] locator`, takes the station's locator from the fix (held
  for 5 reports before it changes, so a position on a subsquare's edge
  doesn't flap). This replaces the gpsd client (`[station] gpsd`,
  removed: an old config's key is ignored with a warning).

**Is it believable?** (`web888_gps::watch`, fed once a second by
web888-web's `gpswatch`.) Seven checks, each with a limit, a time over it
before it warns and under it before that ends; what they mean is in
`doc/admin.md`. In `gps.watch` of the Clock tab's answer: `checks` (`check`,
`state` off/waiting/ok/warn, `value`, `limit`, `since`, `warnings`), the
antenna's `place`, `learning` (0-1). Choices:

* `position` and `height`: the last 10 fixes' mean offset against the place;
  the limit is 50 m (100 m), or 6 times the scatter seen while learning. 3D
  fixes with at least 5 satellites and HDOP under 3 only. A fix in doubt isn't
  averaged into the place.
* `time`: the last pulse against chrony's other sources (`chronyc sources`, once
  a minute), outside the error bound of more than half of them, two at least.
  An asymmetric network path can't cause it: the bound includes half the delay.
* `oscillator`: `clock_oscillator_ppb` now and 5 minutes ago. The crystal's own
  wander was at most 8.6 ppb in 15 days of two units. Not judged for 30 minutes
  after a start or a lost fix.
* `signals`: the mean C/N0 of the best 8 satellites (missing ones count as 0)
  against its average over hours. Low for a day, it becomes the usual one.
* `strengths`: the standard deviation of the used satellites' C/N0, 8 at least.

`POST /api/admin/gps/learn` forgets the learned place
(`gps-place.json` in `[web] state_dir`, mode 0600). Nothing here changes what
goes to chrony or the ADC clock.

The Clock tab's answer (`GET /api/admin/clock`) gains `gps` (the above,
the position included: admin only) and `pps` (the FPGA's periods, the
last, those the ADC clock loop rejected, its `adc_ppm`); the metrics
gain `gps_*` (no position) and `pps_*` (`doc/metrics.md`).

Checked with an antenna on two units (since 2026-12-03; steps and results
in web888-ng-hw `docs/hardware-test-plan.md` §6): the receiver names the
pulse before its report (`label_shift_s` 0), chrony selects `GPS` at
stratum 1 with an RMS offset of about 1 µs, no PPS period is rejected by
the ADC clock loop. The edge's own delay (`pps_delay_ms`) isn't measured.
Without an antenna the receiver reports `ANTENNA OPEN` and a couple of
GLONASS satellites, no time
(`crates/gps/tests/data/web888-noantenna.nmea`); a pty test runs the
serial path, the pairing and chrony's socket with synthetic bursts and
injected edges.

**Sample times from the PPS stamp** (built, simulated; needs hw
`68f351a`+ bitstreams and driver): at each edge the FPGA latches the
sample counter and each stream's position (its frame counter and the
ADC clocks since it moved; hw `fpga/doc/register-map.md`, "PPS
stamp"), which the driver hands out whole (`ZSDR_PPS_STAMP`). The hw
loop looks at it every 50 ms; a new one is named by the last steady
pair above (the edge it was seen within 0.8 s of, counted on from
that pair), checked against the RX frames read (the edge within 0.8 s
before them), and anchors the timebase: the frame at the edge, less
the receivers' chain delay, was at that UTC second: for the DDCs the
CIC chain's group delay (`3·255/2 + 5·(R2−1)/2·256` ADC clocks), for
the channelizer's bins tuner the bins' lateness (below) plus its
decimator's (120 taps over the frames: 59.5 frames) and its pass:
150 319.5 clocks, 1223 µs at 122.88 MHz (until 2026-12-04 the CIC
figure, 206 µs, was taken off there too: those stamps were ~1 ms late,
found against DCF77's phase code). The
channelizer's bins get theirs the same way (header numbers; the
polyphase filter's delay, 22527.5 clocks, and the FFT's, estimated as
one frame). While anchors keep coming (10 s), frames take their time
from a line through them: `source` `gps`, `uncertainty` 5 µs for RX
(the edge's and the chain's registers, until measured; 22 µs for the
bins and the bins tuner), `adc_ppm` the ADC clock against UTC. An anchor the synchronised
system clock puts at another second (by 0.2 s) is refused; anchors
stopping (no fix, PPS off) hand the timebase back to the system clock.
`pps` in the Clock tab gains `stamps` and `stamps_skipped`. The Kiwi
protocol's IQ packets carry the same times in their GPS header, for
TDoA with kiwirecorder and hcab14/TDoA (`doc/m5-kiwi.md` §3).

### 8.7 The EXT CLK connector (**built**; the clock out checked by hand on the second unit)

The board's EXT CLK connector (hw `docs/server-fpga-interface.md` §9) is
the Si5351's CLK2 output, and with the driver's `CLK_SET 0` the clock
chip's reference input instead (in place of the board's 24.576 MHz
oscillator). `[ext_clk] mode`, zynqsdr only:

* `off` (default): CLK2 stays off. web888d writes to the chip only if an
  earlier run left CLK2 on.
* `out`: CLK2 at `hz` (2.7 kHz to 150 MHz; a 3.3 V square wave) with
  `drive_ma` (2/4/6/8, default 8), from PLLB with an even integer
  MultiSynth (and the R divider below ~333 kHz). CLK0, the ADC clock, is
  on PLLA and never moves. Applies at once. With `gps_correct` (default
  on) the board oscillator's error, from the FPGA's PPS periods within
  10 ppm of nominal over up to 5 minutes (at least 60 of them), is taken
  out of PLLB's feedback (no PLL reset) whenever it moves by 0.5 ppb:
  the output is then GPS-accurate to a few parts in 10^9. Without PPS
  the last correction is held; without one ever, it is the oscillator's.
* `in`: a 10 MHz reference makes the ADC clock (CLK0 planned from 10
  MHz: PLLA 73.728 for 122.88 MHz, fractional). At start, before the
  receiver opens: CLK2 off and high impedance, the ADC clock planned
  from 10 MHz, `CLK_SET 0`, a PLLA reset, then reg 0 read every 10 ms:
  ten in a row without `SYS_INIT` and `LOL_A` within 0.3 s is a lock.
  Without a lock (nothing connected: the PLL runs free, once ~188 MHz)
  web888d goes back to `CLK_SET 1` and the oscillator's plan, and says
  so in the log and the status. A switch to or from `in` needs a
  restart; a start after an `in` run re-plans the ADC clock from the
  oscillator (`/run/web888/adc-clock` says `ext`).

The Clock tab's answer gains `ext_clk`: `reference` (`board` or `ext`),
`ref_fallback`, `out_hz` and `drive_ma` (null when off),
`correction_ppb` with `corrected_by` (`gps`, `held` or `none`),
`restart` (the setting waits for one) and `error`. Not like the stock
server: its CLK2 shares PLLA with the ADC clock, and its GPS trim moves
both; here CLK2's trim never moves the ADC clock (§8.8 trims that one
on its own PLL).

### 8.8 The ADC clock locked to GPS (**built**; the trim checked by hand on the second unit)

The ADC clock (CLK0 from PLLA, 30 × the board's 24.576 MHz oscillator,
MultiSynth 6) is as far off as that oscillator: 0.26 ppm on the remote
unit, 0.01 on the second. The PPS loop of §8.5 retunes the tuned
channels by the measured rate, but the channelizer's bins are fixed
fractions of the real clock (a bin at 6.15 MHz sits 1.6 Hz off for
-0.26 ppm), and two units differ by their oscillators: in a TDoA
correlation that costs everything over a second.

With `[gps] discipline_adc` (default on; zynqsdr, not with `[ext_clk]
mode = "in"`) the thread that drives the clock chip takes the
oscillator's error out of PLLA's feedback, as §8.7 does for CLK2:

* the error from the FPGA's PPS periods within 10 ppm of nominal over
  up to 5 minutes (at least 60 periods), each counted at the trim in
  force and the trim taken back out of it, so the estimate stays the
  oscillator's while the ADC clock is trimmed;
* PLLA rewritten when the target moves by 0.5 ppb: its eight registers
  in one I2C transfer, no PLL reset (checked on the second unit with
  DCF77 in a wide-IQ stream: no gap, no phase step, the 9 mHz shift of
  a 100 ppb trim at 77.5 kHz);
* a step of more than 5 ppb (the first, after a start) restarts the
  timebases' GPS lines (RX and the bins): one line through ten minutes
  on both sides of a 0.26 ppm step would bend by ~16 µs;
* the PLL's finest step: the best fraction b/c with c below 2^20. Next
  to the integer ratio (an oscillator within ~30 ppb of exact) that is
  1/c: up to 16 ppb left; further off, far below 0.1 ppb;
* without PPS the last trim is held; a restarted web888d reads PLLA
  back and carries on from it; off puts PLLA back on the plan;
* a PLLA that isn't the board's plan (a fractional MultiSynth 0, or
  more than 50 ppm off) is left alone, and the status says why.

`ext_clk` in the Clock tab's answer gains `oscillator_ppb` (the
estimate, + fast; held), `adc_trim_ppb` (null: not trimmed here),
`adc_residual_ppb` (what the ADC clock is still off by, + fast),
`adc_disciplined_by` (`gps`, `held`, `none`) and `adc_note`. Once
locked, the PPS loop's `adc_ppm` reads the ADC clock as trimmed (near
0) and so do the recordings' `web888:timebase.adc_ppm`.

## 9. Reference client and adapters

* **Reference client** (**built**; `tools/web888-client`, one Python
  file, standard library only): connect, tune, record audio (WAV, or
  SigMF with the antenna times of §8.5) and wide IQ (SigMF `cf32_le`,
  timed), dump waterfall lines with absolute levels, follow spots as
  JSON lines. It is the test of this document: if it needs something
  the document doesn't say, the document is wrong. CI runs it against
  the simulator (`--backend sim`) and the iq backend's bins.
* **Hamlib `rigctld` adapter**: a small program (or a web888d option)
  that speaks rigctld's TCP protocol and drives one `/ws` session, so
  WSJT-X, fldigi and loggers can tune web888 and take its audio (with
  a virtual audio device). The most useful single addition for
  amateur software.
* **rtl_tcp / SpyServer**: already planned (`doc/design.md` §7,
  `doc/feature-gap.md`); they would sit on the same lease and wide IQ
  paths as §6.4.

## 10. What the API doesn't do

* **The page's own decoders** (CW, RTTY, PSK, JS8, HFDL, SSTV, NAVTEX,
  DSC, the time codes) run in the browser as WebAssembly
  (`doc/m8-browser-decoders.md`). A program gets the audio or wide IQ
  and decodes it itself; the server doesn't decode for clients. Running
  them on the unit for every client would cost the A9 more than it has
  (the skimmers already use about a core). The decoder crates are
  plain Rust and could be published as a library for clients.
* **Server-side skimmers** (FT8, FT4, FT2, WSPR, JS8, LQ8, VARA, packet, PACTOR) *are* available:
  `/api/spots` and `spots` over `/ws`.
* **Receiver settings** that affect every listener (attenuator, ADC,
  skimmer bands) stay admin-only.

## 11. Open questions

1. Token scopes: `read`, `listen`, `admin` are built; should `admin`
   be split (read-only status vs changes)?
2. Settled for now: an `unlimited` token skips the limits entirely; an
   admin-set maximum per token could come later.
3. The rigctld adapter: a separate program (any machine, many
   receivers) or built into web888d (one port per receiver, nothing to
   install)?
4. Settled: the reference client is Python (most users of such tools),
   standard library only.
5. How long to keep protocol 2: two releases, or until the page's
   cached copies are surely gone (the page revalidates on every load,
   so one release would do for the page itself)?
