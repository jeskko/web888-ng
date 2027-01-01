# Configuration

`web888d serve` reads `/etc/web888d/web888d.toml` (`--config` for another
file; a missing file means all defaults). Most of it can also be set on the
admin page's **Configuration** tab.

* **Every option has a key** in the file, and options on the command line
  override it. `serve --print-config` prints the result, which also serves as
  a template with every key and its default.
* **Changes are picked up** within 2 s (or on SIGHUP). Limits, auth and web
  defaults apply at once; radio, HPSDR and listen/TLS settings are logged as
  needing a restart.

**Mistakes in the file.** What web888d can't use is left out, with a warning
in the startup log (`config: ...`) and on the admin page's form:

| in the file | what happens |
|---|---|
| a setting it doesn't know (a typo, another version's) | ignored |
| a value of the wrong type | the default holds |
| a `[[skimmer]]` or other list entry it can't read | the entry is skipped |
| not TOML at all, or an unreadable value in `[auth]` | web888d doesn't start; a running one reports it and keeps its settings |

Saving from the admin page writes the file without the parts left out.

Contents: [web server](#web-server-and-proxies) ·
[limits](#listeners-and-limits) · [station and GPS](#station-and-gps) ·
[time-code stations](#time-code-stations) · [skimmers](#skimmers) ·
[reports](#reports-syslog-mqtt) · [labels](#frequency-labels) ·
[DX spots](#dx-spots) · [HPSDR](#hpsdr-clients) · [KiwiSDR](#kiwisdr-clients) ·
[VHF](#vhf) · [OS updates](#os-updates)

## Web server and proxies

```toml
[web]
listen = "0.0.0.0:8073"
tls = "self-signed"     # self-signed | files | off
trusted_proxies = []    # addresses or networks of reverse proxies
metrics = false         # Prometheus metrics at /metrics...
metrics_allow = []      # ...for these addresses (no login; none by default)
```

HTTPS and plain HTTP share the port, so a TLS-terminating proxy can use HTTP.
The self-signed certificate is generated on the first start into
`--state-dir` (default `/var/lib/web888d`). For your own use `--tls-cert` and
`--tls-key`; `--no-tls` serves plain HTTP only.

**Behind a reverse proxy**, list it in `trusted_proxies`. web888d then takes
the client's address from `X-Forwarded-For` (and `https` from
`X-Forwarded-Proto`), so per-address limits and logins count real clients,
not the proxy.

The metrics: [metrics.md](metrics.md).

## Listeners and limits

```toml
[limits]
per_ip = 4              # sessions per address
hpsdr_channels = 7      # receivers HPSDR may take
session_minutes = 0     # end a web session after this long; 0: never
idle_minutes = 0        # ...or after this long without input
skimmers_yield = true   # skimmers give their channel to web users
show_data = false       # listeners may show what VARA and packet stations send
```

Web users, HPSDR receivers and skimmers share the RX channels. A web user who
finds them all taken gets the waterfall only, until one frees.

Admins are exempt from the time limits. A notice comes a minute before, and
the page then offers a Reconnect button rather than reconnecting by itself.

The VARA and packet decoders in the browser show who is on the air, not what they
send. `show_data = true` adds a **Show data** box to them, for tests. It is off
each time the page is opened, and what it shows stays in that page. It may be
private: many countries forbid passing it on or making use of it. The skimmers
on the receiver never read it, whatever this says.

Users with the same waterfall view share one capture; without the
channelizer, more distinct views than the two waterfall slots are
time-shared ([m3-multi-user.md](m3-multi-user.md)).

## Station and GPS

```toml
[station]
callsign = "N0CALL"
locator = "FN42aa"

[gps]
locator = false         # take the locator from the GPS fix instead
discipline_adc = true   # lock the ADC clock to the GPS
static_location = false # the antenna doesn't move: warn about false positions
static_position = ""    # its place, "lat, lon, height"; empty: learned in a day
```

The board's own GPS is used by default; without a fix the configured locator
holds.

`static_location` is for a receiver that stays where it is: a position, height
or movement that doesn't fit is then warned about ([admin.md](admin.md),
GPS checks). The rest of `[gps]` (ports, the PPS to chrony) seldom needs changing:
[api.md](api.md) §8.6.

## Time-code stations

```toml
[timecode]
enabled = true          # off by default
region = "auto"         # those within reach of the locator
correct_clock = false   # correct the ADC clock by them when there is no GPS

[timesync]
serve_lan = false       # NTP for the local network
```

The receiver can take the time from DCF77, MSF, RBU, WWVB, JJY and others,
and hand it to chrony. Each station watched costs about 0.5-1 % of a core.
Details: [api.md](api.md) §8.5.

## Skimmers

Background decoders on RX channels of their own, in UTC slots, at low
priority. Their spots show in the UI (a list, labels on the scale, each
skimmer's range as a bar under the scale) and at `/api/spots`. One entry for
each band and mode:

```toml
[[skimmer]]
mode = "ft8"            # ft8 | ft4 | ft2 | wspr | js8 | lq8 | vara | packet | pactor
dial = 7074000.0        # USB dial, Hz
hours = "18-06"         # UTC; empty: always
metric = 10             # optional: shed sooner than the default 0 when the
                        # CPU runs short (ties: the fewest recent decodes)
```

When channels run out, skimmers give theirs to web users
(`[limits] skimmers_yield`) and take one again later.

How many bands fit depends on how busy they are: when the CPU runs short,
slots are dropped, and `/metrics` counts them. Measured loads, and scores
against jt9 and wsprd: [m4-skimmers.md](m4-skimmers.md).

### A suggested set

[`skimmers.toml`](skimmers.toml) has these 18 entries ready to append to
`web888d.toml` (in place of the `[[skimmer]]` entries there; restart web888d
after it). They can also be entered on the admin page's **Configuration**.

| mode | USB dials, kHz | metric |
|---|---|---|
| FT8 | 1840, 3573, 5357, 7074, 10136, 14074, 18100, 21074, 24915, 28074, 50313 | 0 |
| FT4 | 3575, 7047.5, 14080 | 0 |
| WSPR | 3568.6, 7038.6, 10138.7, 14095.6 | 10 |

* **Around the clock, no `hours`.** An empty slot is cheap, and the good
  hours move with the season.
* **WSPR gives way first** (metric 10) when listeners need the CPU. Among
  the rest the band with the fewest decodes goes first by itself, so they
  need no metrics.
* **It fits.** On a Web-888 these, with FT4 on six more bands, took 23 % of
  the CPU (both cores) on average and 31 % in the busiest half hour. In 21
  hours with few listeners one slot was shed, while someone read a day of
  logs on the unit.
* **More FT4** (10140, 18104, 21140, 24919, 28180, 50318) costs 0.8 % of the
  CPU a band and gave almost nothing that December. Add them for a contest.
* **FT2** (new in 2026; dials 1843, 3578, 5360, 7052, 10144, 14084, 18108,
  21144, 24923, 28184) isn't in the set: few stations use it so far, most of
  them on 14084. A band costs about 3 % of a core.
* **JS8** (JS8Call at its Normal speed; dials 1842, 3578, 7078, 10130, 14078,
  18104, 21078, 24922, 28078) isn't in the set either: a band is cheap
  (0.2 s of the A9 per 15 s period, 0.4 s on a busy 40 m), but few stations use it. A spot is a whole message, so it comes
  when the message ends. The other speeds are decoded in the browser only.
* **LQ8** (experimental; dials 7084, 10146, 14084, 18106, 21084, 24925, 28084):
  a new mode with FT8's waveform and its own messages. Few use it so far. About
  1 % of a core a band.
* **VARA** (`vara`; dials 3595, 7105, 10133, 14105): who beacons and calls on a
  chat channel (VarAC), with locators; never what stations send each other.
  About 4 % of a core a channel. Not sent to PSK Reporter yet.
* **Packet radio** (`packet`; dials 10147.6 for APRS, 14101.6): the stations on
  300 Bd packet from 1.1 to 2.3 kHz above the dial, and where APRS says they are;
  never what they send. About 4 % of a core a channel. Not sent anywhere yet.
* **PACTOR** (`pactor`; the mailboxes' own frequencies, from 0.4 to 2.6 kHz above
  the dial): who calls whom, and never what they send. A call names the
  station called; the caller is known, and the spot is its, once somebody has
  answered. About 1 % of a core a channel. Not sent anywhere yet.
* **[`skimmers-extra.toml`](skimmers-extra.toml)** has a set of these newer modes
  to append. They have `metric = 20`, so that they go before WSPR and the quiet
  FT8 bands when the CPU runs short. Eight such channels besides the set and the
  six FT4 bands, with listeners, kept a Web-888 at 1.2-1.7 of its two cores.
* **Receivers:** one each, 18 of the channelizer's 64. With a bitstream of
  fewer, keep the bands you care about, or share receivers by the hour:

| band | hours with most FT8 decodes, UTC | as `hours` |
|---|---|---|
| 160 m | the night, 15-07 | `"14-08"` |
| 80 m | the night, 13-08 | `"12-09"` |
| 60 m | the evening to midnight, and the morning | `"14-09"` |
| 40 m | all day | |
| 30 m | the day, 06-17 | `"05-18"` |
| 20 m | the day, 06-16 | `"05-17"` |
| 17, 15 m | the day, 07-14 | `"06-15"` |

These are from twelve December days in northern Finland (65° N, 28° E: noon
is at about 10 UTC). Elsewhere shift them by the sun, an hour for each 15° of
longitude; in summer the high bands stay open into the night and the low ones
close earlier. The receiver's own numbers are better than any table: the
spots and CPU time of each band are in `/metrics` ([metrics.md](metrics.md)).

The dials are the usual ones; the 60 m band differs between countries.
Uploading is set apart, below: FT8, FT4, FT2, JS8 and LQ8 go to PSK Reporter, WSPR to
WSPRnet.

## Reports, syslog, MQTT

```toml
[report]
pskreporter = true      # FT8/FT4/FT2/JS8/LQ8, 5-minute batches
wsprnet = true          # WSPR

[syslog]
server = "192.0.2.10:514"
events = ["spot", "band", "upload"]
modes = []              # spots of these modes only; empty: all
system = false          # the system log too (the OS image's netlogd)

[mqtt]
server = "192.0.2.10:1883"
topic = "web888"
```

Two more events can be listed: `adc` (overloads), and `session` (web and Kiwi
sessions **with client addresses**; off by default).

Only spots from live signals are uploaded: never from a recording or the
simulated radio.

## Frequency labels

```toml
[markers]
region = 1              # IARU region of the ribbon and the amateur frequencies
file = "markers.csv"    # the station's own list, next to this file
```

The own list is a CSV file (`khz,name,mode,note,...`, comma or semicolon) that
the admin pages upload and download (**Labels** tab). The other labels are
compiled into web888d; nothing is fetched at runtime. Each label also carries
its signal's kind (`emission`: am, cw, rtty, fax, ft8...) and published
parameters. Sources and terms of every file:
[`crates/markers/data/README.md`](../crates/markers/data/README.md) (EiBi's
schedule is free to use and distribute; the rest is compiled from the IARU,
ITU and operators' own publications).

## DX spots

```toml
[dxspots]
enabled = true
server = "https://spothole.app/api/v3"
sources = ["Cluster"]   # also e.g. "POTA", "SOTA", "WWFF", "GMA", "HEMA"
de_continents = []      # only spotters on these (EU, NA, ...); empty: all
max_age_minutes = 30    # how long a spot is shown (at most 60)
ca_file = ""            # CA bundle (PEM); empty: the system's, else Let's Encrypt's roots built in
```

On by default, DX clusters only. The spots come from
[Spothole](https://spothole.app), an aggregator of DX clusters and outdoor
activity programmes, free to use. web888d keeps one connection to it whatever
the number of listeners: at start the spots of the last `max_age_minutes`,
then each new one as it comes. Only these requests go out (the User-Agent
names web888d); nothing is sent to Spothole.

## FreeDV stations

```toml
[freedv]
enabled = true                       # list the stations in the FreeDV panel
server = "https://qso.freedv.org"
ca_file = ""                         # CA bundle (PEM); empty: as for DX spots
```

The FreeDV panel lists the stations on the
[FreeDV Reporter](https://qso.freedv.org) that transmit or did in the last
hour, with the chance of hearing each here: the propagation forecast for its
path (`[propagation]`), and whether a receiver within 1000 km reports it.
web888d follows the reporter over one connection, only while somebody has the
panel open (about 9 MB an hour), and sends nothing about the receiver or its
listeners.

## HPSDR clients

Point an HPSDR client (SparkSDR, SDR++'s hermes source, Thetis...) at the unit
at 48 kS/s: OpenHPSDR Protocol 1 on UDP 1024, up to 7 receivers.

```toml
[hpsdr]
enabled = true
allow = ["192.168.0.0/16"]  # default: loopback, private and link-local ranges
atten = false               # may a client set the attenuator?
```

**HPSDR has no login:** only the `allow` networks are answered. The attenuator
is everyone's front end, so clients may set it only with `atten = true`.

## KiwiSDR clients

Kiwi clients connect to the same port as the web UI, for example
`kiwirecorder.py -s <host> -p 8073 -f 7074 -m usb`, or SuperSDR.

```toml
[kiwi]
enabled = true
name = ""               # empty: "web888d <callsign>"
location = ""
smeter_offset_db = 0.0  # dBm = dBFS + this (web888d measures dBFS)
```

* They get audio (USB, LSB, CW, AM, SAM, IQ; PCM or ADPCM) and the waterfall,
  and `/status` answers as on a Kiwi.
* Each audio stream takes an RX channel. When none is free the client is told
  the receiver is busy (Kiwi clients don't queue).
* With a listener password set, clients send it as theirs (kiwirecorder
  `--pw`).

What is and isn't covered: [m5-kiwi.md](m5-kiwi.md).

## VHF

Experimental: 98.304-147.456 MHz by undersampling (airband AM, 2 m NBFM), on
web888-ng-hw's VHF channelizer (`websdr_pfb_vhf.bit`) or the tuned VHF
bitstream. It has run on a unit, but without a VHF antenna.

```toml
[radio]
band = "vhf"
```

Details: [m6-channelizer.md](m6-channelizer.md) §7.

## OS updates

Used on the web888-ng-os image only ([admin.md](admin.md#os-updates)):

```toml
[update]
enabled = true
releases = "https://api.github.com/repos/jeskko/web888-ng-os/releases"
check_hours = 24        # 0: only from the admin page
prereleases = true      # os releases are marked pre-releases
```
