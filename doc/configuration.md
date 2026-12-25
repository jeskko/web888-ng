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
```

Web users, HPSDR receivers and skimmers share the RX channels. A web user who
finds them all taken gets the waterfall only, until one frees.

Admins are exempt from the time limits. A notice comes a minute before, and
the page then offers a Reconnect button rather than reconnecting by itself.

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
```

The board's own GPS is used by default; without a fix the configured locator
holds. The rest of `[gps]` (ports, the PPS to chrony) seldom needs changing:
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
mode = "ft8"            # ft8 | ft4 | wspr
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

## Reports, syslog, MQTT

```toml
[report]
pskreporter = true      # FT8/FT4, 5-minute batches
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
