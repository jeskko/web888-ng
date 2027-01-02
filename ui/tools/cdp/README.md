# UI checks in headless Chromium

Scripts that drive the web UI of a running web888d over the DevTools
protocol and print what they see (plus screenshots). They are manual
checks for UI work, not CI tests.

* Chromium: Playwright's cached build works:
  `CHROME=~/.cache/ms-playwright/chromium-*/chrome-linux64/chrome`.
* Always muted (`lib.mjs` passes `--mute-audio`), so nothing plays on
  the machine's speakers.
* `CDP_PORT` (default 9333) if the default DevTools port is taken.
* `CHROME_ARGS`: more Chromium arguments, separated by `|`. To see the
  page as over plain HTTP from another machine (no secure context: the
  audio fallback), map a made-up name to the local server:
  `CHROME_ARGS='--host-resolver-rules=MAP web888.test 127.0.0.1'` and open
  `http://web888.test:28175/`.

Run a throwaway server on its own port with the simulated radio. Stop it
by the PID you started, never by name: other web888d or browser
processes on the machine may not be yours.

```sh
./target/release/web888d serve --config /tmp/t/c.toml --backend sim --noise \
  --no-hpsdr --no-tls --http 127.0.0.1:28175 --state-dir /tmp/t --ui-dir ui/dist &
P=$!
CHROME=... node ui/tools/cdp/receiver.mjs http://127.0.0.1:28175/
kill $P
```

| script | checks | server needs |
|---|---|---|
| `receiver.mjs` | audio start, zoom, click-tune, mode key; `W`/`H`/`DPR` | — |
| `a11y.mjs` | accessibility: controls without a name, text contrast (WCAG AA), live regions, Tab order and focus rings; key g and a typed frequency, toggle states, dialogs (focus in and kept in, shortcuts quiet behind them, Escape, focus back), the key help, a drop-down's arrow keys, keyboard-reachable spot rows; `OUT` for the screenshot | — |
| `codec.mjs` | the audio's codec: Opus, μ-law while the FT8 decoder is open, μ-law and PCM chosen; then the data saver on and off; the status bar's codec, audio and waterfall kbit/s and underruns at each step | — |
| `doppler.mjs` | the Doppler panel on a carrier (kHz): what it reads every 15 s, the three spans, 5 s a line; screenshots | a recording or a receiver with a carrier |
| `nn.mjs` | the neural noise reduction (NN): disabled in AM, on in USB, LSB and CW (the CW model), the strength slider (50 % and 250 %), the model selector, nr.wasm fetched once; the underruns at each step | — |
| `reconnect.mjs` | a server restart under an open page (it starts and stops the server itself): the page reconnects without a password form, with its dial, mode and buttons as before | none running; `SERVE` (the command), `DOWN` seconds |
| `recover.mjs` | what breaks under an open page: the graphics context lost and given back, web888d gone silent (SIGSTOP) and back, a decoder whose code throws (it starts the server itself, and breaks `psk-worker.js` in the `--ui-dir` given: a copy) | none running; `SERVE` (the command, with a copy of `ui/dist`) |
| `soak.mjs` | status bar every minute while audio plays | — |
| `config.mjs` | the listener's Config box: the moved controls gone from the header and footer, the name, sharing, data saver, colours, time marks and a label source each take effect and are stored, Escape closes it; the phone's More sheet shows the same; screenshots | — |
| `keys.mjs` | the key help (`?`) at 1400×900, 1024×640 and phone sizes: anything sticking out of its box, the box inside the window; screenshots | — |
| `shot.mjs` | one screenshot at a size, canvas sizes, horizontal scroll | — |
| `login.mjs` | listener-password form, wrong then right | `web888d passwd --listener`; `LISTENER_PW` |
| `admin.mjs` | admin pages, config form, phone layout | an admin password; `ADMIN_PW` |
| `clock.mjs` | the admin Clock tab: its cards as text, screenshots (desktop, phone); `FAKE=clock.json` feeds the page a recorded answer (a server without chrony or bins) | `ADMIN_PW` |
| `tokens.mjs` | API tokens in the admin page: make one (shown once), a request with it, the list, revoking it; the phone layout | an admin password; `ADMIN_PW`, `OUT` |
| `phone.mjs` | the phone layout with touch: the dock, every sheet of the menu (what it covers, anything cut), a tap on the waterfall beside one, every decoder's panel, tabs, the grip, held sideways, the map (tap, tap again to tune); `LANG_=fi`, a size as 3rd and 4th argument | a running server; `OUT` dir as the 2nd argument |
| `ops.mjs` | Logs (each source, the filter), Configuration's Backup (download, then restore it through the file input), Update's Boot loader card, the phone layout | an admin password; `ADMIN_PW`, `OUT` |
| `update.mjs` | the Update tab: check for an OS release; `ACT=install` installs it into the other slot, `ACT=reboot` reboots | the OS image with RAUC (the emulator); `ADMIN_PW` |
| `idle.mjs` | idle limit ends the session, no auto-reconnect | `[limits] idle_minutes = 1` |
| `access.mjs` | IQ mode and its WAV, the AF spectrum, the info page, the admin's ADC switch, info photo and Ban; `GUEST=1`: two visitors on one open receiver (queue, log in) | `ADMIN_PW` (an admin password); `GUEST=1`: `LISTENER_PW` and `[limits] open_channels = 1` |
| `prop.mjs` | the propagation panel: all regions now, a mode, one region's day, no sideways scroll; `W`/`H`/`DPR` for a phone | `[station] locator` |
| `listener.mjs` | palettes, peak hold, time marks, the PNG snapshot, key help, memories (store, recall, export, import), VFO A/B, audio recording, the custom AGC speed; downloads and screenshots in `OUT` | — |
| `features.mjs` | name, users list, hover preview, tuning step, AM/SAM/SAL/SAR/SAS cycle, CPU/temperature | — (the iq backend on a recording shows AM stations) |
| `spots.mjs` | spot list, band filter, row click tunes, labels on the scale | `[[skimmer]]` bands with spots (live, or the iq backend on a recording) |
| `map.mjs` | the map: stations shown, the three projections, drag, zoom, hover tooltip (screenshots) | `[dxspots]` (internet) or skimmer spots; `[station] locator` |
| `dxspots.mjs` | DX spot labels near 40 m, a typed frequency in view (the view stays) and off it (the view follows) | `[dxspots]` on (the default) and internet |
| `digi.mjs` | FT8/FT4/FT2/WSPR decoding in the page: mode, dial, Deep, the status line and the rows | real signals: live, or a recording replayed from the same second of the slot as it was recorded (`2026-10-22_..._60s.cs8` started 8.7 s into a 15 s slot) |
| `cw.mjs` | CW decoding in the page: the signals' rows (frequency, WPM, dB, text) every 15 s; tune with the URL's hash (`#f=7018.0&m=usb`), a passband button label as the 2nd argument; `NEURAL=0/1`, `WIDE=1` (skim the bin: bins mode) | real CW (live or a recording, e.g. 40 m in `2026-10-22_..._60s.cs8`) |
| `rtty.mjs` | FSK/RTTY decoding in the page: picks a station from the panel's list (centre Hz as the 2nd argument), prints each signal's parameters and text every 15 s, opens the first one's eye diagram; `WIDE=1` skims the bin | real FSK (DWD 10100.8 kHz is in `2026-10-22_..._60s.cs8`) |
| `psk.mjs` | PSK31/63/125 decoding in the page: picks a band from the panel's list (USB dial Hz as the 2nd argument), prints each signal's rate, quality and text every 15 s, opens the first one's constellation | real PSK (on air, e.g. 14070 kHz), or `synthiq` (crates/psk/examples) through `--backend iq` |
| `dgps.mjs` | DGPS beacons in the page: picks a part of the beacon band (USB dial Hz as the 2nd argument), `WIDE=1` the Wide button; prints each beacon's station, health, position, corrections and messages every 15 s | live beacons (283.5-325 kHz, best at night) |
| `awake.mjs` | the phone's screen kept on: locks taken and freed through start, pause, the setting, another app; as over plain HTTP with `CHROME_ARGS` above | the simulated radio |
| `freedv.mjs` | FreeDV decoding in the page: the panel's state, what went to the player (rate, seconds, level) and the underruns every 5 s, the overs; `TUNE=1` presses the panel's Tune button, `PLAYED=1` saves what was played | a RADE V2 signal (dial Hz as the 2nd argument), live or an I/Q file |
| `hfdl.mjs` | HFDL decoding in the page: picks a channel from the panel's list (listed frequency Hz as the 2nd argument), prints the decoded bursts every 15 s, opens the latest one's constellation | HFDL: a channel on air (e.g. 8942 kHz, Shannon), or a recording (`--backend iq`) |
| `ale.mjs` | 2G ALE decoding in the page: picks a channel from the panel's list (kHz as the 2nd argument), prints the transmissions every 15 s | ALE on air (e.g. 7102 kHz), or a recording (`--backend iq`) |
| `vara.mjs` | who is on VARA in the page: picks a channel from the panel's list (kHz as the 2nd argument), prints the stations every 15 s | VARA on air (e.g. 14105 kHz), or a recording (`--backend iq`) |
| `pactor.mjs` | who calls whom on PACTOR in the page: tunes to a dial (kHz as the 2nd argument, USB), prints the calls every 15 s | a recording of a call (`--backend iq`); on air calls are rare |
| `packet.mjs` | who is on packet radio in the page: picks a channel from the panel's list (the tones' middle in kHz as the 2nd argument), prints the stations every 15 s | packet on air (e.g. 14103.3 kHz), or a recording (`--backend iq`) |
| `showdata.mjs` | the "Show data" box of the VARA and packet panels (`vara` or `packet` as the 2nd argument): there only where allowed, off at first and after a reload, nothing left once unticked | `[limits] show_data = true`, and traffic on air or in a recording |
| `drm.mjs` | a DRM station in the page: its name, texts, state and figures every 15 s, the constellation; screenshot | DRM on air, or a recording (`--backend iq`) |
| `js8.mjs` | JS8 decoding in the page: picks a band from the panel's list (USB dial Hz as the 2nd argument), prints the messages every 30 s | JS8 on air (e.g. 7078 kHz) |
| `img.mjs` | Fax/SSTV decoding in the page: picks a station (`f<carrier Hz>` fax, `s<dial Hz>` SSTV), `start` as the 4th argument starts a fax by hand, prints the status every 15 s, saves img.png | real fax or SSTV (DWD 7880 kHz is in `2026-10-22_..._60s.cs8`, no start tone) |
| `sigid.mjs` | signal identification in the page: the ID panel's rows (frequency, level, what it looks like) every 15 s; tune with the URL's hash, a passband button label as the 2nd argument | real signals (live, or a recording: FT8, RTTY, fax, SSB and AM are in `2026-10-22_..._60s.cs8`) |
| `whatis.mjs` | "what is this?": ID on, each listed signal's ? and its answer (headline, sentences, figures); `DRAG=F0,F1` (after `ZOOM` wheel steps) a shift-drag across that part of the waterfall | real signals (the 60 s recording: DWD RTTY 10100.8 kHz, 40 m SSB and AM) |
| `iqrec.mjs` | IQ recording from the page: Rec, IQ, a length (2nd argument, s) and `FORMAT=cs16\|wav`; the file lands in `OUT` | a server with bins (`--bins 16` with the iq backend; give `--iq-rate` of the file) |
| `fit.mjs` | the header on one row in every language on a fullscreen 14" MacBook Pro (1512 × 982, 2x; other sizes as arguments): rows and the width needed; exits 1 if one wraps. Run after UI changes to the bars | any server |
| `pbt.mjs` | twin passband tuning: moves PBT 1, PBT 2 and Shift, a fast sweep, a preset under PBT, Clear and a mode change, printing the passband the server answers with after each | any server |
| `timecode.mjs` | the Time panel: tunes a station from its list (`DCF77\|77500`; `-` keeps the URL's tuning), prints the panel every 30 s | a time station in the passband (live, or a recording of the unit's LF bin upsampled to 1.92 MS/s, `--bins 16`) |

Set passwords in the throwaway config with
`echo PASSWORD | web888d passwd --config /tmp/t/c.toml` (and
`--listener`).
