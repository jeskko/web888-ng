# M9: TDoA in the browser

Locating a transmitter from several receivers' GPS-timed samples, done
in the listener's browser: open the TDoA page on any web888 unit, pick
receivers, tune them together with their waterfalls in view, press
**Locate**, and get each pair's correlation and a map.

Status: the engine is built and tested on recordings (§2); the page
for web888 receivers and the engine in WebAssembly are built and tried
live on both units (§2.3, 2026-12-20), and the page also runs as a site
of its own, connecting to the receivers directly (§2.4). The relay in
web888d was built and then removed the same day (§1): the browser
connects to every receiver itself, and plain-HTTP receivers (KiwiSDRs)
are for the desktop app (web888-desktop), which connects natively.
KiwiSDRs (desktop app) and the calibration on RWM are built; the
signal-aware modes are to do (§3).

## 1. Decisions

* **The analysis runs in the browser.** A 30 s capture is about 1.4 MB
  per receiver at 12 kS/s; three receivers' 90 s took about 3 s to
  correlate and 0.1 s to map natively (WebAssembly a few times that). No server
  farm, no upload. The engine is a Rust crate (`crates/tdoa`), built for
  WebAssembly like the decoders (`m8-browser-decoders.md`).
* **The page lives on the units** (a TDoA view of the web UI), not on a
  hosted site (2026-12-09): a page on hosting is HTTPS and can only
  reach receivers with a valid certificate that allow its origin; most
  can't (KiwiSDRs are plain HTTP, units have their own certificate),
  so a hosted site would need a relay server, which this project would
  then run. On a unit, web888d itself relays the other receivers (a
  program, not bound by the browser's rules), it works on a LAN, and
  the page ships with the protocol it speaks. The page is written not
  to care where it is served from, so the same build can also be
  published as a static page for receivers that do have certificates.
* **Revised 2026-12-20: no relay in the receivers.** A receiver that
  opens connections to other hosts for its visitors is a risk to carry
  (an outward proxy on every unit), so the relay was removed. The
  browser connects to each receiver itself (a site of its own, §2.4,
  for receivers with HTTPS names), and receivers a browser can't reach
  from an HTTPS page (plain `ws://`: KiwiSDRs, units on a LAN) are for
  the desktop app (web888-desktop, Tauri), whose WebSockets are native:
  no mixed-content rule, no Origin.
* **Receivers to find:** entered by hand at first; a directory belongs
  with the public listing (`feature-gap.md`), whichever form that takes.

## 2. The engine (`web888-tdoa`, built)

1. **One time grid.** Each receiver's IQ comes in segments (a new one
   after every gap), each with the antenna time of its first sample and
   its true rate: the nominal rate corrected by the ADC clock's error
   (`adc_ppm` from the timebase, §8.5 of `api.md`) or fitted to a
   KiwiSDR's GPS stamps. A receiver of another kind can have a constant
   delay (a KiwiSDR's stamps run late by about 2 ms against ours,
   2026-12-05). Everything is resampled onto one grid (windowed sinc).
2. **Pairs.** Each pair is cross-correlated in blocks (1 s by default)
   over the lags its distance allows plus a margin; each block's
   correlation is interpolated to fine lags and its normalised power
   averaged. Powers, not complex values: the receivers' carrier phases
   don't matter and a frequency offset `df` costs only `sinc²(df ×
   block)`. Options: a band, carrier notches, GCC-PHAT.
3. **Peaks.** Several transmitters can share a frequency (a chain's
   stations), so every pair can show several peaks, and its strongest
   one isn't the same station in every pair. Peaks count above a
   threshold set by the floor and the number of blocks averaged
   (`floor × max(2, 1 + 5/√blocks)`), and must stand three times above
   a stronger peak's sidelobes there.
4. **Map and fixes.** Every point scores the mean, over the pairs, of a
   bump at each detected peak (its width, its significance as height)
   at the point's geometric lag: 1/pairs on one hyperbola, near 1
   where all meet. A fix is a region's best point with its extent: a
   transmitter far beyond a short baseline gives a long ridge, and the
   extent says so instead of a confident dot.

Distances: Lambert's formula on the WGS84 ellipsoid (within about 10 m
of Vincenty's). Propagation speed: a fraction of c (ground wave over land
about 0.9997).

### 2.1 Results on recordings (2026-12-05, both units and the Raisio GPS Kiwi)

`examples/locate.rs` reads SigMF; the Kiwi's capture was converted
with its GPS-stamp fit. Chayka GRI 8000 at 01:30 UTC, 90 s (the Kiwi
10 s): the per-pair peaks match the known stations' geometry within
10-25 µs (night sky wave at 1000-2300 km), and the fixes are
Petrozavodsk about 40 km off, Slonim and Bryansk on ridges of 900-1600
km. That is the geometry of a 136 km baseline with a third receiver
400 km away, as the per-station analysis found then (bearings good,
ranges 300-470 km off). DCF77 between the two units: about 25 µs off
(the 2026-12-05 phase-code method: 8 µs); a strong carrier and a small
phase code suit blind correlation badly.

### 2.2 Tests by signal type (planned 2026-12-09)

Simultaneous wide-IQ captures (60 kS/s) from both units of transmitters
whose sites are known; each lag is compared with the geometry.
`examples/locate.rs --shift HZ --fs 12000` moves a signal off the bin's
centre to 0 Hz before the common grid. web888d serves 4 wide streams
per unit, so 4 bins per run.

| Signal | Example | What it tests |
|---|---|---|
| RTTY (50 Bd, 450 Hz shift) | DWD Pinneberg 4583/7646/10100.8 kHz | a narrow two-tone signal: resolution about 2 ms, more than the baseline |
| Fax (850 Hz shift, picture) | Northwood 4610 kHz, Hamburg 3855/7880 kHz | a wider FSK with varied content |
| CW | NCDXF beacons 14.100-28.200 MHz (known sites, 10 s each in a 3-minute cycle) | short on-off keying; the station is told by the time slot |
| AM / SSB voice | broadcasters with known sites | 5-10 kHz of modulation, its carrier notched or ignored |
| FT8 | many signals at once, locators in the messages | the known-waveform mode (the decoded message re-synthesised as the reference) |

Results of the first run (2026-12-09 20:52 UTC, 600 s, bins 4590,
6030, 6090 and 6150 kHz, 0 gaps; the units' baseline is 136 km, so at
most ±454 µs):

* **Each unit tunes with its own ADC clock.** A signal shows up
  centre × adc_ppm too high: the units differ by 0.24 ppm, 1.45 Hz at
  6.1 MHz (measured on five carriers), which costs a 1 s block nearly
  everything (sinc² of 1.45). `locate` mixes it back from
  `core:frequency` and `web888:timebase.adc_ppm`; the page must too.
  At 100 kHz (2026-12-05) it was negligible. Since then web888d locks
  the ADC clock itself to GPS (`[gps] discipline_adc`, api.md §8.8),
  and web888-client writes a wide bin's true centre (keeping
  `web888:nominal_frequency`).
* **Sky-wave peaks are wide.** East Asian AM (6155, 6130, 6080, 6100
  kHz) correlates in a hump 1.5 ms wide, even whitened, centred at
  −270 to −630 µs (the geometry: −420 to −454): the right side, but
  not a lag to microseconds. A hump wider than the lag window leaves
  no floor in it: the engine found nothing with the default margin,
  and a peak 9× the floor with `--margin-us 4000 --phat`. The floor
  must come from lags well outside the window.
* **RTTY and fax at night do not correlate as IQ.** DWD Pinneberg
  (4583 kHz) and Northwood (4610 kHz), 1300-1500 km away: the keying
  envelopes of the two units correlate (0.58), the IQ hardly at all,
  more in shorter blocks (0.06 at 1 s, 0.14 at 0.05 s: the carrier's
  phase differs between the two paths within a block), and then in a
  hump 2 ms wide near 0 to +100 µs, not at the +407/+444 µs of the
  geometry. A mark/space phase-difference estimate wanders by ±600
  µs. A narrow signal over a short baseline at night is not usable.

**By day: NCDXF CW beacons give no lags** (2026-12-10 10:30 UTC, 600 s,
bins 14100, 18120, 21150 and 24930 kHz; the second unit lost 10 s at
10:34:50 to a restart; the 10:00 run never started). Few beacons were
heard (winter midday, most slots at 0-3 dB in 300 Hz; 21.150 best, RR9O,
4U1UN, VE8AT, 5Z4B, 4S7B at 2-11 dB on both units). Per 10 s slot, the
IQ correlation is flat over ±40 ms (the carrier correlates at every lag,
ρ 0.2-0.6) and the keying envelope peaks only a little above its value
at ±20 ms (RR9O on 18.110: ρ 0.76 at its top, 0.61 and 0.63 at ±20 ms).
A keyed carrier holds timing only in its edges, a few ms wide, which on
a 136 km baseline (±454 µs) is no lag at all. CW needs a much longer
baseline or a known-waveform model of the keying; RTTY and fax already
failed at night. Script: `ncdxf.py` (per slot: the scheduled beacon,
ground and one-hop sky lag, IQ and envelope correlation), on the workstation.

**The 2026-12-09/10 scripts had the two units' positions swapped**
(found 2026-12-10 from the units' `[station] locator`), which flips the sign of
every geometric lag: the night-run geometry above (East Asia −420 to
−454 µs, Pinneberg/Northwood +407/+444 µs) and the NCDXF one are to be
recomputed. The NCDXF conclusion stands (no lag at all); whether the
night AM humps sit on the right side is open again.

**FT8 by known waveform** (2026-12-10 18:57-19:27 UTC, both units, one
bin at a time: the second unit's v0.23.0 test build allows one wide
stream per address; 7080, 3570 and 1830 kHz, 600 s each, 0 gaps). Each
15 s slot of both units is decoded (`examples/ft8tones.rs` in web888-ftx:
JSON with the 79 tones), each decode rebuilt as GFSK and matched-filtered
against each unit's IQ (at 2 kS/s around the signal, a 0.05 Hz frequency
search, the fine lag from the cross-spectrum); lag = t_a − t_b, the
geometry from the sender's 4-character locator (one-hop sky path). The
arrival code finds a 500 µs delayed copy of a real slot at +500.0 µs.

| band | decodes a / b | on both, with locator | single messages, q > 0.5: corr, MAD | per locator (≥ 5 messages): corr, residual median, MAD |
|---|---|---|---|---|
| 40 m | 894 / 1419 | 1332 | +0.21, 654 µs | 15 locators: +0.42, +115 µs, 121 µs (q > 0.6: 8, +0.73, +199 µs, 115 µs) |
| 80 m | 1673 / 397 | (71 at q > 0.5) | +0.38, 762 µs | 6 locators: +0.56, −367 µs, 455 µs |
| 160 m | 813 / 119 | (27 at q > 0.5) | +0.43, 900 µs | too few (the second unit's local comb) |

A single 50 Hz-wide message gives its lag only to about ±0.6 ms at
night, but on 40 m a station's median over 5-20 messages comes within
about 120 µs of its geometry, on the right side for both the west
(France, England, Slovakia, Austria: +400 to +640 µs against +300 to
+440 µs) and the south-east (Caucasus: −175 to 0 µs against −91 to −35
µs). A few senders are off by more than 1 ms (one in France, one in
Japan: likely a wrong locator or a long path). The common bias of +100 to +200 µs on
40 m is not explained yet: the chains are uncalibrated (bins ±22 µs),
the units run different builds, or the sky path. Scripts: `ft8tdoa.py`,
`summ.py` on the workstation.

**Wideband by day** (2026-12-11 10:00-10:40 UTC, one bin at a time,
470 s each, 0 gaps: 6180, 6090, 6150, 8940, 11760 kHz). Unit against
unit, ±4.5 kHz around each AM carrier with the carrier notched (±60 Hz),
1 s blocks, powers averaged, lags ±5 ms (the floor from |lag| > 1.5 ms):

| signal (site from EiBi) | lag | geometry (one hop) | peak / floor, width |
|---|---|---|---|
| AM 11740, 11750, 11770 (China) | −413, −429, −430 µs | −394 to −452 µs | 4.6-7.4, 1.3-2.1 ms |
| AM 6105, 6160 (East Asia) | −469, −382 µs | about −450 µs | 2.7-2.9, 1.7-2.4 ms |
| USB 8957 Shannon VOLMET (voice) | +469 µs | +450 µs | 3.1, 2.0 ms |
| HFDL 8942 Shannon (bursts only, 30 s) | +131 µs | +450 µs | 5.2, 1.0 ms |
| AM 6095 Radio Ambience (Lappeenranta, also in the 6090/6100 windows) | −24 µs | +55 to +83 µs | 5.7, 170 µs |
| AM 6150, 6165, 6170 (Europa24, CNR, Voice of Korea by the schedule) | −48, −67, −58 µs | +400 / −450 µs | 2.3-4.0, 200-400 µs |

Distant sky-wave signals land within about 20-40 µs of their geometry,
on the right side, though their peaks are 1.3-2.4 ms wide. The near
station (one hop of about 500 km) gives a sharp peak but about 90 µs
early, the opposite sign of the 40 m FT8 bias. The 6150-6170 peaks near
−50 µs fit none of the scheduled stations: lightning impulses are in the
6 MHz bins (in the gaps between stations, 24-32 impulses in 470 s reach
both units within 1 ms, about 0 by chance; impulses alone correlate at
−17 to −33 µs, 60-110 × the floor), but blanking them (1.3 % of the time)
leaves those peaks unchanged; what they are is open. DRM 6195 was only
2-4 dB above the noise; Canarias HFDL had no bursts at both units.
Whitening (PHAT) still to do. Scripts: `wbcorr.py`, `split.py`,
`sferic.py`, `blank.py`, `hfdl.py` on the workstation.

Next: the sferics and the unexplained 6 MHz peaks with a third and fourth
GPS receiver (public KiwiSDRs) recording at the same time; a calibration
of the units against each other on a common signal (the chains' delays,
test plan §6 step 12); FT8 by day on 20 m.

### 2.3 The page (stage 1, built 2026-12-20)

`tdoa.html` on every unit (linked from the map panel with the dial):
receivers by address (this one, or another as `HOST[:PORT]`, an
`http(s)://` or a `ws(s)://` URL, opened directly by the browser), each
with its position ("lat, lon" or a locator; this receiver's own locator
by default) and a constant delay; one dial and mode for all; per
receiver a waterfall drawn from its own wide IQ (16-bit, antenna times:
nothing else is asked of it), its clock as its `timebase` says (GPS and
the uncertainty, shown in green; anything else in amber) and lost
samples; audio from the one chosen (μ-law); and every 4 s, or on
**Locate now**, the last 5-30 s of every receiver's IQ to the engine in
a Worker (`tdoa-worker.js`, `tdoa.wasm` from `crates/tdoa-wasm`). The
answer: each pair's correlation (the lags the geometry allows shaded,
the floor, the peaks), the map as a heatmap on an azimuthal map centred
on the receivers (each pixel looked up in the engine's grid), the fixes
and how far each reaches.

* **Runs and rates.** The IQ is kept by antenna time (40 s); a window
  is cut into runs at lost frames or a jump in time, each with its rate
  from its frames' times (the ADC clock as the timebase measured it).
  A receiver on another bin is shifted to the first receiver's centre.
* **Steady carriers are left out.** Two carriers in the band make the
  correlation a ripple at their difference frequency, which buries the
  modulation (the first live try, 6095 kHz AM: a 10 kHz ripple from the
  carriers at 6090 and 6100 kHz). The page finds lines standing 15 dB
  above the band's median (8192-point spectra, at most 12) and notches
  each ±60 Hz (`td_notch`); in AM the dial's carrier always.
* **The floor from beyond the geometry** (`Params::floor_beyond`,
  `corr::correlate_beyond`): a sky-wave peak (here 760 µs wide) fills
  the ±452 µs window the units' distance allows, so its median sat on the
  peak and nothing counted. The page searches 1 ms beyond the distance
  by default and takes the floor from there.
* **The relay** (`/ws/relay`, removed the same day, §1): the unit
  opened the other receiver's `/ws` as a program and passed the
  messages on. The first live run below used it.
* **Cost.** 10 s of two receivers at 60 kS/s: 2.3 s in Chromium on the
  workstation, 20 s: 5 s; the units only pass the streams on.

First live run (2026-12-20 20:00 UTC; a throwaway web888d with the
simulated radio on the second unit, port 28175, relaying both units;
the workstation's own address already had a wide stream on each unit):
both clocks GPS ±22 µs, no lost samples; 6095 kHz AM with 20 s
windows: a peak at +447 µs (4.8× the floor, 760 µs wide) and the
hyperbola's eastern branch on the map. Which station that was is not
checked yet.

A test instance on a unit must have every outside effect off: the
first start, with the defaults, opened the GPS's serial port and set
the unit's GPS refclock `noselect` in chrony (restored by hand). Its
configuration: `[gps] device = pps = chrony_socket = chrony_refid = ""`,
`discipline_adc = false`; `[timesync] chrony_socket = ""`; `[timecode]`,
`[dxspots]`, `[update]`, `[propagation]` off; `[ext_clk] mode = "off"`;
`--no-hpsdr`.

### 2.4 The page as a site of its own (built 2026-12-20)

The same page can be served by any web server, as a site of its own
(`https://tdoa.example.org`), with the browser connecting to every
receiver itself: no receiver serves the page, none connects to
another, and the receivers need nothing newer than v0.23.0 (wide IQ
with antenna times, μ-law audio, `timebase`). Since 2026-12-09 the
design had preferred the page on the units, for a relay (since
removed, §1); for web888 receivers with HTTPS names (behind a TLS proxy)
a site of its own is simpler:

* **Each receiver opts in once:** `[web] allowed_origins =
  ["https://tdoa.example.org"]`. Without it the receiver refuses the
  page's sessions (the Origin check, §8.4 of `api.md`), and the page
  says so: a WebSocket that never opens is shown as "not reachable: is
  ORIGIN in its [web] allowed_origins?" (the browser doesn't tell a
  refusal from an unreachable host).
* **The page finds out where it runs** (`GET api/version` next to it:
  a web888d or not). On a site of its own there is no "this receiver",
  and a receiver typed as `HOST`, `HOST:PORT` or `https://HOST/PATH` is
  opened directly as `wss://HOST/PATH/ws` (`ws://` from a plain-HTTP
  page; the same on a receiver's own page: `tdoa/core.ts`
  `resolveTarget`). An HTTPS page can't open `ws://` (mixed content):
  `http://` receivers need a plain-HTTP page or the desktop app.
* **The site's receivers:** an optional `receivers.json` beside the
  page, `{"receivers": [{"name", "url", "pos", "delay_us", "antenna"}]}`
  (`pos`: "lat, lon" or a locator; `antenna` optional, "v", "h5",
  "h10" or "h20"), is the list a first visit starts with; a
  button adds those missing later. A visitor's own changes stay in their
  browser. A position on a public site is published: a locator
  (4-6 characters) may be enough for HF.
* **Login cookies:** a receiver with a listener password gets its login
  cookie (SameSite=Strict) on the page's WebSocket only from the same
  site (`tdoa.example.org` and `rx.example.org` are one site,
  `example.org`); from elsewhere it needs open channels.
* **The wide IQ limit** counts the viewer's own address on each
  receiver; `[limits] trusted` addresses aren't limited (the owner's).

The files: `pnpm build && node scripts/tdoa-site.mjs OUTDIR` (in `ui/`)
puts the page (as `index.html`), `tdoa.js`, `tdoa-worker.js`,
`tdoa.wasm`, `worklet.js`, `style.css`, the map and the translations
(about 3 MB) and a `receivers.example.json` in OUTDIR. Any static web
server serves them; behind HAProxy, for example:

```
# haproxy.cfg (the frontend that terminates TLS)
acl tdoa hdr(host) -i tdoa.example.org
use_backend tdoa if tdoa
backend tdoa
    server www 10.0.0.5:8080
```

```
# nginx on 10.0.0.5
server {
    listen 8080;
    root /srv/tdoa;
    add_header Content-Security-Policy "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; connect-src 'self' wss:; worker-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'none'" always;
    add_header X-Content-Type-Options nosniff always;
    add_header Referrer-Policy no-referrer always;
    add_header Cache-Control no-cache always;
}
```

Tried locally (2026-12-20): the site on one port, a web888d replaying a
recording (`--backend iq`) on another with the site's origin allowed
and `127.0.0.1` trusted, `receivers.json` naming it twice: both
sessions opened directly, two wide streams from one address, the pair's
peak at 0 µs (562× the floor); from an origin not allowed both rows
showed the hint.

## 3. Still to build

1. ~~The engine in WebAssembly~~ (built, §2.3).
2. ~~The page, web888 units only~~ (built, §2.3). Still: a receiver's
   position from the receiver itself (its `/api/info` locator is read
   for this one only: another's needs it in its CORS answer);
   a sky-wave path model for the map (hops, layer height) instead of
   the ground distance.
3. ~~The relay in web888d~~ (built, then removed, §1). KiwiSDRs in the
   desktop app instead: only those whose owners allow TDoA, identified
   as TDoA, one connection each (the public proxy blocks an address
   after a few quick ones).
4. **Other receiver kinds:** KiwiSDR, in the desktop app (2026-12-20,
   web888-desktop `src-tauri/src/kiwi.rs`): `kiwi://HOST[:PORT]` on the
   page (only where `PageCtx.native`), an adapter speaking this page's
   protocol: 12 kS/s IQ ±5 kHz, GPS stamps to UTC less 1.40 ms (the
   RWM calibrations), stale GPS (> 10 s) untimed, audio demodulated
   from the IQ. The page takes the highest rate for the engine's grid
   and cuts the band to what every receiver covers (`core.ts` `common`):
   the engine's resampler interpolates, it doesn't filter before
   decimating. Tried live with two GPS Kiwis 100 km apart (both clocks
   GPS, 10 s in 0.35 s). Still: a table of Kiwis that allow TDoA.
5. **Calibration on RWM** (2026-12-21, `core.ts` `pulseEdge`, `rwmOffset`;
   the page's "Calibrate on RWM"): every receiver tuned to RWM (4996,
   9996 or 14996 kHz, AM) waits for its second pulses (minutes 10-19
   and 40-49 UTC) and folds 30 s of them on the UTC second, from 3 s
   after the window starts or the retune. The edge is where the
   amplitude (a centred 1 ms average of an odd sample count, then an
   11-point average on the 50 µs fold grid) crosses half way from the
   level 4-1 ms before the steepest rise to the peak 4 ms after it: a
   clean step reads true at any rate. The first scripts squared the
   average, which read 0.22 ms late at 60 kS/s and 0.29 ms at 12 kS/s,
   enough to skew a Kiwi against a unit; at the same rate they agree
   with this one to 0.02 ms on the 2026-12-20 recordings. A receiver's
   offset is its edge less the one-hop F-layer delay (`skyDelay`, 250
   km mirror, hops ≤ 3500 km) less `RWM.edge` = −0.24 ms, where GPS-timed
   units find it (nine windows, −0.18 to −0.35 ms: the pulse's own rise
   and the model's error). "Apply" sets the offsets as the receivers'
   delays. Flagged: no pulses, no position, step under 3 dB, an offset
   over 1 ms (another path). Kiwis come out near zero, the adapter
   having taken 1.40 ms off already; units within about 0.1 ms.

   **More stations** (2026-12-21, `core.ts` `CAL_STATIONS`): each with
   its position, frequencies, marked minutes, marker and edge constant
   (and what the constant rests on); the page offers them by distance.

   | station | marker | constant | where it works |
   |---|---|---|---|
   | RWM | carrier on, 1 ms | −0.24 ms (units) | Europe, by day; at night the layer is higher (+0.1-0.3 ms, common) and paths jump |
   | WWV, WWVH | 5 ms tick, 1000 / 1200 Hz | 0 (on the second) | North America, the Pacific; not Europe (8000 km, three hops: tried live, nothing) |
   | BPM | 10 ms tick, 1000 Hz | −20 ms (sent early) | East Asia, minutes 0-9, 15-24, 30-39, 45-54 |
   | DCF77, MSF | carrier drop, ~5 ms fall | +0.21 / +0.30 ms (GPS Kiwis at 111 / 130 km by day) | ground wave by day, within some 500 km; at night the sky wave moves the edge |

   Ticks go through a matched filter of the tick's length on both
   sidebands (nulls every 1/len Hz: the carrier, and WWVH's 1200 Hz in
   WWV's filter), as power with the floor taken as noise (amplitude's
   noise bias read 0.16 ms late on a 5 ms rise), the peak from the fold
   (the smoothing lowers a point by ~5 %). Drops are carrier amplitude
   turned over. The search is centred on the expected arrival (the model
   plus the constant: BPM's lands near −13 ms, WWVH's in New Zealand at
   +25 ms). Recorded GPS Kiwis (2026-11-22): WWV ±2-9 µs a minute; BPM in
   Hiroshima and Taiwan within 0.07 ms. Live through the app: Taiwan on
   BPM −321/−338 µs, Alberta on WWV −300 µs; DCF77/MSF on German and
   English Kiwis at night ±5-25 µs a fold but 0.17 ms from fold to fold.
   WWV/WWVH ticks within ~10 ms of each other disturb each other.
   DCF77/MSF by day (2026-12-21 10:30-10:50): the nearest GPS Kiwis
   steady to ±20 µs over three folds (ZTL +0.19-0.24 ms, WRHNET
   +0.30 ms), those farther off moving 0.1-0.2 ms; the units, 1900-2000
   km away, too weak by day (steps of 1-6 dB). The constants rest on the
   Kiwis' 1.40 ms, so they are as good as that (about 0.1 ms).
   To do: the tick stations' constants against a unit.

   **Modes and antennas** (2026-12-21): the table shows each path's
   strongest sky-wave mode at the receiver's antenna (hops, layer,
   elevation; VOACAP from the CCIR maps of the month, `GET
   /api/propagation/modes` on a web888d, natively in the desktop app but
   on Windows) and the antenna's gain toward it, a second mode within 6
   dB beside it. The antenna is set per receiver (unknown, vertical, a
   horizontal wire at 5, 10 or 20 m; `"antenna": "v"`, `"h10"`, … in
   `receivers.json`), its pattern from the reflection in average ground
   (εr 13, σ 5 mS/m). For information only: as the offsets' model
   VOACAP did no better than the mirror (the units' nine RWM windows:
   sd 59 µs on the mirror, 84 µs on VOACAP, whose evening layer rise
   the edges don't show; WWV and BPM Kiwis within 0.1 ms of the mirror),
   and where one mode carries the power the antenna doesn't move the
   edge. It matters where modes compete (an E-layer hop beside an F2
   one: 0.25 ms apart), and for what a receiver hears: on 3.6-7 MHz a
   vertical is 10-15 dB over a wire at 8-12 m at 5-10°, the wire 4-6
   dB over the vertical overhead.
6. **Signal-aware modes:** a known code (DCF77's phase code), pulse
   folding (Loran/Chayka: gating each station), carrier removal for AM.

## 4. Limits (shown on the page)

* HF sky wave: each path is longer than the ground distance by an
  amount that depends on the ionosphere; fixes are tens to hundreds of
  km off. Ground wave (LF, VLF, short HF paths) matches the geometry to
  microseconds.
* A pure carrier has no timing; modulation does. Narrow signals give
  wide peaks (resolution about one over the bandwidth).
* Two receivers give a curve, three a fix (or a ridge when two of them
  are close together), four or more a check.
