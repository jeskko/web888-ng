# web888-ng: new server (`web888d`) for the Web-888 SDR

`web888d` is an open server for the Web-888 HF receiver, written in Rust:
many listeners at once in the browser, decoders, and the usual SDR
protocols. It replaces the stock server and is not a port of it.

It is one of four repositories:

| repository | what it is |
|---|---|
| **web888-ng** (this one) | the server and its web UI |
| [web888-ng-os](https://github.com/jeskko/web888-ng-os) | the SD card image: the easiest way to run all of this |
| [web888-ng-hw](https://github.com/jeskko/web888-ng-hw) | the open FPGA bitstreams and driver, and a virtual Web-888 |
| [web888-desktop](https://github.com/jeskko/web888-desktop) | a desktop app for all your receivers |

**Status:** in daily use on Web-888s, but every release so far is a
pre-release. What each one brought: [Releases](https://github.com/jeskko/web888-ng/releases).

## What it does

* **Listening:** waterfall and audio in the browser, on computers and
  phones, for up to 32 or 64 receivers (depending on the bitstream).
  Audio and IQ recording. English, Finnish, Swedish and German.
* **Decoders in the browser:** FT8, FT4, FT2, WSPR, JS8, LQ8
  (experimental), JTTY, CW, RTTY, NAVTEX, DSC, PSK, HF fax, SSTV, HFDL, FreeDV digital voice (RADE V2), DRM
  broadcasts, ALE calls, VARA, PACTOR and packet radio stations (who is on, not their messages), DGPS beacons and time stations, and a signal
  identifier.
* **Skimmers on the receiver:** FT8, FT4, FT2, WSPR, JS8, VARA, packet and PACTOR (stations only) and LQ8
  (experimental) around the clock, with reports to PSKReporter, WSPRnet, syslog and MQTT.
* **On the waterfall and the map:** broadcast schedules, utility and
  amateur frequencies, band plans, live DX spots, the stations heard,
  propagation forecasts and space weather.
* **Other programs:** HPSDR (SparkSDR, SDR++, Thetis), KiwiSDR clients
  (kiwirecorder, SuperSDR), and an [open API](doc/api.md).
* **Time:** GPS-timed samples, the clock from GPS or time-code stations,
  NTP for the local network, and locating transmitters (TDoA).
* **For the owner:** admin pages for settings, sessions, logs, backup and
  OS updates; Prometheus metrics; a safe mode.

VHF reception (98-147 MHz, by undersampling) is experimental. An overview
against the stock server and KiwiSDR: [doc/feature-gap.md](doc/feature-gap.md).

## Getting started

### On a Web-888, from an SD card

Write the [web888-ng-os](https://github.com/jeskko/web888-ng-os) image to a
card; its [owner's guide](https://github.com/jeskko/web888-ng-os/blob/main/docs/owner-guide.md)
has the steps. The receiver is then at `https://<its address>:8073`.

### On a Web-888, on the stock firmware

Copy the `armv7-musl` binary of a
[release](https://github.com/jeskko/web888-ng/releases) to the unit as
`web888d`, and unpack the web UI's archive into `/usr/share/web888d/ui`
(or another folder, given with `--ui-dir`):

```sh
rc-service sdrd stop      # the driver allows one program at a time
./web888d serve           # web UI on port 8073, HPSDR on UDP 1024
```

`rc-service sdrd start` brings the stock server back.

### Without a Web-888

From a HackRF, a recording or a simulated radio:
[doc/development.md](doc/development.md).

## Documentation

| guide | for |
|---|---|
| [Using the receiver](doc/using.md) | listeners: tuning, labels, the map, phones |
| [Configuration](doc/configuration.md) | owners: the config file, skimmers, reports, clients, proxies |
| [Administration](doc/admin.md) | owners: passwords, updates, logs, backup, safe mode |
| [Metrics](doc/metrics.md) | Prometheus and Grafana |
| [API](doc/api.md) | programs that use the receiver |
| [Development](doc/development.md) | building, testing, the crates |
| [Design](doc/design.md) | how it works and why, milestones |

Each larger feature also has a design document in [`doc/`](doc/):
[skimmers](doc/m4-skimmers.md), [KiwiSDR protocol](doc/m5-kiwi.md),
[channelizer and VHF](doc/m6-channelizer.md),
[browser decoders](doc/m8-browser-decoders.md), [TDoA](doc/m9-tdoa.md).

Security problems: please report them privately, see [SECURITY.md](SECURITY.md).

## Licence

GPL-3.0-or-later ([COPYING](COPYING)). Code ported from RaspSDR/server
(KiwiSDR-derived) keeps its original notices; the provenance rules are in
[doc/design.md](doc/design.md) §12. The propagation forecasts use hfcast
(Apache-2.0) and VOACAP's coefficient data, which keep their own status:
[NOTICE-hfcast.md](NOTICE-hfcast.md). The FreeDV decoder contains RADE
(BSD 2-Clause) and libopus's FARGAN (BSD 3-Clause):
[NOTICE-rade.md](NOTICE-rade.md). RSID's codes and mode numbers are fldigi's (GPL-3.0-or-later).
VARA stations follow vara-by-ear (MIT): [NOTICE-vara-by-ear.md](NOTICE-vara-by-ear.md). DRM's sound is decoded by libxaac
(Apache-2.0), in a file of its own that can be left out; AAC is patented in
some countries: [NOTICE-libxaac.md](NOTICE-libxaac.md).

Not affiliated with the Web-888 / RX-888 vendor.
