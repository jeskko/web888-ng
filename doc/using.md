# Using the receiver

The web UI, for listeners. Setting a receiver up is in
[configuration.md](configuration.md) and [admin.md](admin.md).

Open the receiver's address in a browser, over HTTPS if you can: over plain
HTTP browsers don't allow the AudioWorklet, so the page plays audio through
a fallback with about a quarter second more delay (its status bar then links
to the HTTPS address).

If every receiver is taken you get the waterfall only, until one frees.

## Tuning

| on the waterfall | |
|---|---|
| wheel | zoom around the cursor |
| drag | pan |
| click | tune (hovering shows the frequency and the passband a click would give) |
| shift + wheel | step the dial |

| key | |
|---|---|
| arrows | step the dial |
| `u`, `l`, `c` | USB, LSB, CW |
| `a` (or the AM button), again and again | AM, SAM, SAL, SAR, SAS |

* **Synchronous AM:** SAM takes both sidebands, SAL the lower and SAR the
  upper alone (the channel filter removes the other), SAS plays them in
  stereo with the lower one left.
* **The tuning step** (automatic per mode, or 1 Hz to 10 kHz; 9 kHz for MW)
  applies to the arrows, the wheel and click-tuning, all to its grid.
* **Stereo** (USB, LSB, CW; headphones) places signals left or right of the
  passband's middle, as on the waterfall ([stereo-cw.md](stereo-cw.md)).
* **The address** follows the view (`#f=7074&m=usb&z=256&c=7100`), so it can
  be bookmarked or shared.

The status bar shows the connection, and warnings when there are any (a busy
CPU, for example). **figures** beside the version adds the rest: round trip,
codec and data rates, the audio buffer, drops, CPU load and temperature. The
browser remembers it.

## On a phone

A window up to 640 px wide, or a touch device held sideways, gets a layout
for the thumb. `?ui=mobile` and `?ui=desktop` force one.

* The waterfall fills the screen: tap tunes, two fingers pinch to zoom.
* The dock at the bottom has the modes, steps, passband, a band picker, a
  VFO wheel (its centre picks 0.1 to 100 kHz per click) and a keypad for
  the frequency.
* **Decoders** opens a decoder between the waterfall and the dock. Drag its
  grip for more or less height, or tap it; with several on, tabs choose.
* The rest is under **More**: what you adjust there opens low, so you see
  and hear the change, and the waterfall still tunes.
* While audio plays, the screen stays on until 30 minutes after the last
  touch, as a locked phone may stop the audio and the decoders. **More**,
  Configuration, "Keep the screen on" changes it (tablets have it in
  **Config**). It works only over HTTPS, and the phone may refuse when its
  battery is low.

Design: [m7-mobile-ui.md](m7-mobile-ui.md).

## Other listeners

The scale shows other users' frequencies (click to listen along) and each
skimmer's range. A callsign or nickname (8 characters, kept in the browser)
shows by your dial marker and to others. The **Users** button lists everyone
(with the frequencies of those who share them) and the skimmers.

## Decoders

The footer's buttons open decoders that run in your browser, on your own
receiver's audio. What they decode is not reported anywhere. For **JTTY**,
pick a dial from the list of common frequencies; messages come with their UTC
time and RF frequency.

**VARA** and **Packet** list the stations heard, not what they send. Where the
receiver's owner allows it, **Show data** adds that, from then on, as text or in
hex; unticking it, or closing the page, removes it.

How they work: [m8-browser-decoders.md](m8-browser-decoders.md), and for
FT8, FT4, FT2, WSPR and LQ8 (experimental) [m4-skimmers.md](m4-skimmers.md) §10.

## Frequency labels and the band ribbon

The **Labels** button (on the phone under **More**) chooses what the spectrum
shows along its top when the view is 3 MHz wide or narrower. Click a label to
tune there, in its mode.

| labels | |
|---|---|
| **Broadcast** | EiBi's shortwave schedule, only what is on the air now |
| **Utility** | time signals, maritime safety (DSC, NAVTEX, distress voice), aeronautical (VOLMET, North Atlantic, SAR), weather fax, DWD RTTY, the NCDXF beacons |
| **Amateur** | digital-mode dials (FT8, FT4, FT2, WSPR, JS8...), calling, QRP, SSTV and emergency frequencies of the IARU region |
| **Station** | the receiver's own list (yellow) |
| **DX spots** | live DX cluster spots in the receiver's range, the latest of each station on each band (orange; the spotter, comment and time on hover), from [Spothole](https://spothole.app) |

The **Spots** list shows DX spots too, instead of or beside the skimmers'
decodes (its first selector: Skimmers, DX spots or Both).

DX spots carry a **traffic light**, in the list, on the labels and on the map:
the chance of hearing the station here now. A full green disc: good; half an
amber one: fair; an empty red one: poor. It is good when a spotter within
1000 km reported the station; otherwise the light is the propagation forecast
for its path, band, kind of signal and hour. It tells where to try first, not
what you will hear: in a check with two receivers at 65° N about one green
station in five was heard, one amber or red one in thirty. The forecast takes
an ordinary station and an undisturbed ionosphere: a big station gets through
on red, and after a geomagnetic storm fewer do on green. A dash: no forecast
(160 m and 6 m, or nobody knows where the station is).

**Prop** opens the propagation forecast: for each band and region, on how many
days in a hundred a signal gets through at this hour, or through the day.
Below it is the **space weather** from NOAA: radio blackouts, radiation and
geomagnetic storms now and in the days to come, the K index as a chart, and
what the Sun is doing. A region is marked in orange when aurora or a solar
flare's absorption is on its way to the receiver now, and the absorbed bands
are striped. Under the forecast's highest usable frequency (MUF) stands the one
of **now**, estimated from NOAA's map of the ionosphere where that has
measurements. It is usually about a fifth below the forecast; orange means that
the ionosphere is much thinner than usual, so try a lower band. With ≤ only
part of the way was measured. It is no hard limit: some weak signals get
through above it, most in summer. Hold the mouse over a figure to see what it means. The bottom bar
(on a phone, *More*) shows the solar flux, A and Kp, and R, S or G in a
blackout or storm.

The **band ribbon** between the spectrum and the scale shows the IARU
region's amateur band plan (CW, narrow-band digital, all-mode segments) and
the other services' bands (broadcast, maritime, aero, time signals...). Hover
for details. You can pick another region than the receiver's.

Where the data comes from, and its terms:
[`crates/markers/data/README.md`](../crates/markers/data/README.md).

## Map

The **Map** button (on the phone under **More**) shows the stations heard on a
world map beside the waterfall:

* **Skimmers:** senders of the skimmers' FT8, FT4, FT2, WSPR and JS8 spots, placed by
  the locator in the message or one the same call sent earlier;
* **Browser:** what this browser decoded itself (the FT8/FT4/FT2/WSPR button);
* **DX spots:** the live DX spots whose station has a known place, with the
  line from the spotter.

Hover a station for its locator, distance and bearing; click to tune. Filter
by band and age. The wheel or a pinch zooms, ⌖ centres on the receiver, and
the greyline shades night. Lines are great circles from where each station
was heard.

| projection | |
|---|---|
| **Great circle** | azimuthal equidistant, centred on the receiver: straight lines from it are great circles; drag to turn the globe under the centre |
| **Globe** | the hemisphere around the centre; drag to turn it |
| **Mercator** | the usual flat map |

The world (Natural Earth's countries at 1:110m and 1:50m, public domain, from
the `world-atlas` package) is served by the receiver; nothing is fetched
elsewhere.
