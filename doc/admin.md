# Administration

The admin pages are at `#/admin` on the receiver's address (link in its
status bar): status, clock, sessions, configuration, labels, the info page,
passwords, OS updates and logs. The settings themselves are in
[configuration.md](configuration.md).

**Status** and **Clock** start with one sentence on how things are, then
list problems if there are any; long lists show their first rows, with a
button for the rest. **Configuration** shows one section at a time;
**Find a setting** searches all of them. A tab and a section have their own
address (`#/admin/config/gps`).

## Passwords

There is no default password. Set one on the unit:

```sh
web888d passwd                      # the admin password (asked twice)
web888d passwd --listener           # a shared listener password: a private receiver
web888d passwd --listener --remove
```

They go into the configuration file, and a running server picks the change
up.

**First password, or a forgotten one:** put it on the SD card as
`/boot/web888d-admin` (one line, at least 8 characters). It is applied at the
next start and the file is deleted.

A login lasts 12 hours. Five failed tries per address per minute are allowed.

## GPS checks

**Clock** shows whether what the board's GPS says is believable. A check that
fails is listed at the top of the page, logged, and sent to syslog and MQTT
(with the `band` events); its metric is `gps_check_warning`. The checks only
warn: the clock still follows the GPS.

| Check | Warns when | Likely cause |
|---|---|---|
| Position, height | the fix is 50 m (height: 100 m) or more from the antenna's place, for 30 s | false signals (spoofing), or the antenna was moved |
| Movement | faster than 1 m/s for 10 s | false signals |
| Time | GPS time is outside the error bounds of most NTP servers and time-code stations (typically 5-20 ms) | false signals, a receiver fault |
| Pulse rate | the pulses' rate moves over 20 ppb in 5 minutes against the board's oscillator | time being dragged away slowly |
| Signal level | the eight best signals are 8 dB weaker than usual for a minute | jamming, or the antenna, its cable, snow |
| Signal spread | the satellites are all equally strong (within 2 dB) for 5 minutes | one transmitter instead of the sky |

The first three need `[gps] static_location`. The antenna's place is then
learned from a day of fixes (used after the first hour), or given as
`static_position`. Press **Learn again** after moving the antenna. It is kept in
the state directory and shown to admins only.

Not everything can be noticed: signals that keep the position, the time and the
levels right pass, and a place learned from false signals is a false place.

## OS updates

On the web888-ng-os card image (with RAUC), the **Update** tab shows the
running version and the two root slots, looks for a newer
[release](https://github.com/jeskko/web888-ng-os/releases) (also by itself
once a day), and installs it:

1. **Install** streams the signed bundle into the slot not running, with its
   progress on the page. The receiver keeps running.
2. **Reboot now** starts the new system. One that doesn't come up falls back
   to the old slot after three tries.

Nothing installs without the admin. Elsewhere (a development machine) the tab
says updates aren't available.

**The boot loader** (`BOOT.BIN`, `u-boot.img`) has no second slot, so it is
never updated by itself. **Update**, **Boot loader** shows whether the card
has the running system's copy, and writes it when asked (web888-ng-os v0.10.0
and later; its [docs/updates.md](https://github.com/jeskko/web888-ng-os/blob/main/docs/updates.md)).

## Logs

**Logs** shows the last lines of the system journal (web888d, the whole boot,
the kernel) and the image's `web888-setup.log`, refreshed, with a filter and a
download. It works in safe mode too.

## Backup and restore

**Configuration**, **Backup** downloads one JSON file with the configuration
(passwords as their hashes) and the own labels, and restores one. Both parts
are checked first, then written as the page's own saves.

## Safe mode

`web888d serve --safe` runs the web and admin pages (settings, logs, OS
updates) without the radio. No hardware is touched (a silent simulated radio
stands in), and skimmers, uploads, live DX spots and HPSDR stay off whatever
the configuration says. The pages show a notice.

The web888-ng-os image starts web888d this way when its system has failed to
start several times in a row, or when `web888.txt` says `safe = yes`
([its docs/safe-mode.md](https://github.com/jeskko/web888-ng-os/blob/main/docs/safe-mode.md)).
Leaving it from the page reboots the unit into the normal system.

## The admin API

Log in with `POST /api/login {"password": ..., "admin": true}`; the answer
sets an HttpOnly cookie. Then:

| | |
|---|---|
| `GET /api/admin/sessions`, `POST .../{id}/kick` | who is on; end a session |
| `GET /api/admin/leases` | who has which RX channel |
| `GET`, `PUT /api/admin/config` | read, save the configuration |
| `/api/admin/config/validate` | what a change would need |
| `/api/admin/password` | set passwords |
| `GET /api/admin/stats` | CPU per thread, DSP pool, waterfall views |
| `POST /api/admin/restart` | exits with 75; the service restarts it |
| `GET /api/admin/update` | the running version and slots |
| `POST /api/admin/update/check`, `/install {"version": "0.9.0"}`, `/reboot` | look for, install (the release found last), start a new OS |
| `GET /api/admin/bootloader`, `POST .../install` | the card's boot loader |
| `GET /api/admin/logs?source=web888d\|boot\|kernel\|setup&lines=300` | logs |
| `GET /api/admin/backup`, `POST /api/admin/restore` | the backup file (`application/json`) |
| `POST /api/admin/safe/leave` | leave safe mode (runs the image's `web888-safe leave`) |

`GET /api/safe` (no login) says whether safe mode is on, and why. All
endpoints: [api.md](api.md) §7; the design: [m3-multi-user.md](m3-multi-user.md) §7.
