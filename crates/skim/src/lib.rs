// SPDX-License-Identifier: GPL-3.0-or-later
//! Skimmers: background decoders on Skimmer-class leases
//! (`doc/m4-skimmers.md` §4).
//!
//! Each configured band holds a lease and runs a [`BandJob`] on the DSP
//! pool, which turns its channel into USB audio and cuts it into UTC
//! slots. Slots go to decoder threads at idle priority, which decode them
//! by their deadlines and publish what they decode on the [`SpotBus`]. The
//! slots of one boundary are gathered first; the earliest deadline goes
//! first, and of those due together the band that cost least last time.
//! A busy WSPR slot takes ten seconds and more on the unit, longer than an
//! FT4 slot may wait, so only one decoder at a time takes WSPR and the
//! others stay free for the short slots.
//! When the slots due by a deadline need more time than the decoders have before
//! the deadline, each gets a share of it in proportion to what its band
//! cost last time, so the busy bands keep more of their decodes. When
//! they keep running out of time anyway (the CPU goes to listeners), the
//! bands with the fewest recent decodes are shed one by one ([`shed`]),
//! as they are when work ranking above them (the time-code monitor) runs
//! short.
//! [`Skimmers`] starts and stops bands as the config and the hours of the
//! day say.

pub mod events;
pub mod fixloc;
pub mod mqtt;
pub mod pskreporter;
pub mod shed;
pub mod sink;
pub mod slots;
pub mod spot;
pub mod syslog;
pub mod usb;
pub mod utc;
pub mod wsprnet;

pub use spot::{Spot, SpotBus};

use slots::{FrameClock, Slotter};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};
use usb::{AUDIO_RATE, OFFSET_HZ, UsbAudio};
use web888_config::{SkimMode, Skimmer};
use web888_core::leases::{Channels, Class, Lease};
use web888_core::pool::{DspPool, Job, thread_cpu};
use web888_radio::RxBlock;

/// A mode's slot length, how much of it to collect before decoding, and
/// when decoding of a slot must be done (after its start: before the
/// next slot is handed out at its collect time, with a margin).
struct Timing {
    period: f64,
    collect: f64,
    done_by: f64,
}

/// FT8 transmissions end 13.1 s in at the nominal start; FT4's 5.5 s.
/// Both are searched up to about a second late.
fn timing(mode: SkimMode) -> Timing {
    match mode {
        // (JS8's Normal speed and LQ8 are FT8's waveform)
        SkimMode::Ft8 | SkimMode::Js8 | SkimMode::Lq8 => Timing {
            period: 15.0,
            collect: 14.0,
            done_by: 15.0 + 13.5,
        },
        SkimMode::Ft4 => Timing {
            period: 7.5,
            collect: 6.6,
            done_by: 7.5 + 6.3,
        },
        // two of its 3.75 s periods, and what starts in them to its end
        SkimMode::Ft2 => Timing {
            period: web888_ftx::ft2::SLOT as f64,
            collect: web888_ftx::ft2::SLOT_AUDIO as f64 / AUDIO_RATE,
            done_by: 7.5 + 9.7,
        },
        // no slots of its own: one piece of audio after the other
        SkimMode::Vara | SkimMode::Packet | SkimMode::Pactor => Timing {
            period: 15.0,
            collect: 15.0,
            done_by: 15.0 + 14.5,
        },
        // WSPR starts 1 s after the even minute and lasts 110.6 s; wsprd
        // reads 114 s.
        SkimMode::Wspr => Timing {
            period: 120.0,
            collect: 114.0,
            done_by: 120.0 + 112.0,
        },
    }
}

/// The system time (Unix s).
pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// What a band reports (admin page, metrics).
#[derive(Default)]
pub struct BandStatus {
    /// Slots decoded, spots, slots the deadline cut short.
    pub slots: AtomicU64,
    pub spots: AtomicU64,
    pub cut_short: AtomicU64,
    /// Slots dropped because the decoders were behind.
    pub dropped: AtomicU64,
    /// Slots lost to a panic in the decoder.
    pub failed: AtomicU64,
    /// Decoder CPU time, microseconds: in all, and of the last slot.
    pub cpu_us: AtomicU64,
    pub last_cpu_us: AtomicU64,
    /// The last slot's decoding was cut short.
    pub last_cut: AtomicBool,
    /// Slot start (UTC seconds) of the last slot decoded.
    pub last_slot: AtomicU64,
    /// Channel granted (0 = waiting).
    pub granted: AtomicBool,
    /// Not decoded for now (load shedding), and the slots it skipped.
    pub shed: AtomicBool,
    pub shed_slots: AtomicU64,
    /// Decodes a minute, recently (f64 bits; an average over the last
    /// few slots).
    recent: AtomicU64,
}

impl BandStatus {
    pub fn recent(&self) -> f64 {
        f64::from_bits(self.recent.load(Ordering::Relaxed))
    }

    pub fn set_recent(&self, v: f64) {
        self.recent.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Weight of a slot in a band's recent decode rate.
const RECENT_ALPHA: f64 = 0.25;

/// The calls heard on a band, for the hashes later messages give in their
/// place. The band's, not the decoder thread's: whichever thread takes a
/// slot must know the calls of the ones before (a WSPR station with a long
/// call or locator sends it in one slot and its hash in the next), and a
/// short hash means the call last heard with it on this band.
#[derive(Default)]
pub struct Calls {
    ftx: Mutex<web888_ftx::msg::CallHashes>,
    wspr: Mutex<web888_wspr::msg::HashTable>,
    /// JS8's messages going on.
    js8: Mutex<web888_js8::Joiner>,
    vara: Mutex<Option<GoingOn<web888_vara::Decoder>>>,
    packet: Mutex<Option<GoingOn<web888_ax25::Decoder>>>,
    pactor: Mutex<Option<GoingOn<web888_pactor::Decoder>>>,
    /// When a packet station was last seen within a link.
    linked: Mutex<HashMap<String, f64>>,
}

/// The decoder of a band whose frames start at any time: it goes on from
/// slot to slot.
struct GoingOn<D> {
    decoder: D,
    /// Audio it has had (s), and the start of the slot that comes next.
    had: f64,
    next: f64,
}

impl<D> GoingOn<D> {
    /// The band's decoder for the slot from `start`, and how much it has had
    /// before. A slot missed: a new one.
    fn slot<'a>(
        band: &'a mut Option<Self>,
        start: f64,
        audio: &[f32],
        new: fn() -> D,
    ) -> (&'a mut D, f64) {
        if band.as_ref().is_none_or(|v| (v.next - start).abs() > 0.5) {
            *band = None;
        }
        let v = band.get_or_insert_with(|| GoingOn {
            decoder: new(),
            had: 0.0,
            next: start,
        });
        let before = v.had;
        let long = audio.len() as f64 / AUDIO_RATE;
        v.had += long;
        v.next = start + long;
        (&mut v.decoder, before)
    }
}

/// The lock, whatever a decoder that panicked with it left behind.
fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A band: its config and status.
pub struct Band {
    pub cfg: Skimmer,
    pub label: String,
    pub status: BandStatus,
    pub calls: Calls,
    /// A converter's offset added to the spots' frequencies (Hz).
    pub offset_hz: f64,
}

/// A slot of audio to decode.
struct Work {
    band: Arc<Band>,
    start: f64,
    audio: Vec<f32>,
    live: bool,
    queued: Instant,
    /// When it is to be done, by the monotonic clock: the system clock may
    /// step meanwhile (by months at the start of a unit without an RTC),
    /// and the slot would seem late, or early.
    due: Instant,
}

impl Work {
    /// Seconds from `now` to the deadline (negative: past it).
    fn left(&self, now: Instant) -> f64 {
        match self.due.checked_duration_since(now) {
            Some(d) => d.as_secs_f64(),
            None => -(now - self.due).as_secs_f64(),
        }
    }
}

/// How long a slot from `start` may take when it is handed out at `now`,
/// both by the band's own clock.
fn time_left(mode: SkimMode, start: f64, now: f64) -> Duration {
    let t = timing(mode).done_by;
    Duration::from_secs_f64((start + t - now).clamp(0.0, t))
}

/// Slots waiting for a decoder thread, and the load shedding.
#[derive(Default)]
struct Queue {
    work: Mutex<VecDeque<Work>>,
    ready: Condvar,
    /// A decoder has a WSPR slot (changed with `work` locked).
    wspr_busy: AtomicBool,
    shedder: Mutex<shed::Shedder>,
}

/// A WSPR slot being decoded: the next may go when this is dropped, also
/// by a panic.
struct WsprTurn<'a>(&'a Queue);

impl<'a> WsprTurn<'a> {
    /// With `work` locked and the turn free.
    fn take(q: &'a Queue) -> Self {
        q.wspr_busy.store(true, Ordering::Relaxed);
        WsprTurn(q)
    }
}

impl Drop for WsprTurn<'_> {
    fn drop(&mut self) {
        let _work = held(&self.0.work);
        self.0.wspr_busy.store(false, Ordering::Relaxed);
        // (a decoder may be waiting with only WSPR slots in the queue)
        self.0.ready.notify_one();
    }
}

impl Queue {
    /// A slot decoded (`cut`: short of time) or dropped.
    fn observe(&self, cut: bool) {
        let change = self.shedder.lock().unwrap().observe(cut, Instant::now());
        Self::report(change);
    }

    /// A shed band's slot went by.
    fn tick(&self) {
        let change = self.shedder.lock().unwrap().tick(Instant::now());
        Self::report(change);
    }

    fn report(change: Option<shed::Change>) {
        let msg = match change {
            Some(shed::Change::Shed(b)) => format!("shed {b}: the decoders are short of time"),
            Some(shed::Change::Resumed(b)) => format!("resume {b}"),
            None => return,
        };
        events::emit(events::Level::Notice, "skim", msg);
    }
}

/// How long the first slot of a boundary waits for the other bands'.
const GATHER: Duration = Duration::from_millis(250);

/// What a band's next slot is expected to cost, seconds: the last one's
/// CPU, twice that if it was cut short (it would have taken more).
fn expected(st: &BandStatus) -> f64 {
    let s = st.last_cpu_us.load(Ordering::Relaxed).max(200_000) as f64 / 1e6;
    if st.last_cut.load(Ordering::Relaxed) {
        2.0 * s
    } else {
        s
    }
}

/// Seconds a slot may take: all `left` when the work due by its deadline
/// (`own` and `others`, expected seconds) fits on `threads` decoders by
/// then, else its part in proportion to `own`.
fn share(left: f64, threads: usize, own: f64, others: f64) -> f64 {
    let room = left * threads as f64;
    if own + others <= room {
        left
    } else {
        (room * own / (own + others)).min(left)
    }
}

/// Whether a slot may be decoded now: a WSPR one only while no other is.
fn may_go(mode: SkimMode, wspr_busy: bool) -> bool {
    mode != SkimMode::Wspr || !wspr_busy
}

/// Decoders for the slots of `mode`: one for WSPR, and one fewer for the
/// others while it is at work.
fn decoders_for(mode: SkimMode, threads: usize, wspr_busy: bool) -> usize {
    match mode {
        SkimMode::Wspr => 1,
        _ => threads.saturating_sub(wspr_busy as usize).max(1),
    }
}

/// The slot to decode next, of (deadline, last CPU) keys (none: not now):
/// the earliest deadline, then the cheapest band.
fn pick(keys: impl Iterator<Item = Option<(f64, u64)>>) -> Option<usize> {
    keys.enumerate()
        .filter_map(|(k, key)| Some((k, key?)))
        .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
        .map(|(k, _)| k)
}

/// The pool job of one band.
pub struct BandJob {
    band: Arc<Band>,
    lease: Lease,
    ch: Option<usize>,
    usb: UsbAudio,
    clock: FrameClock,
    slotter: Slotter,
    rx_rate: f64,
    next_frame: Option<u64>,
    audio: Vec<f32>,
    /// Frame of audio sample 0, and samples so far.
    audio_base: Option<f64>,
    audio_count: u64,
    queue: Arc<Queue>,
    live: bool,
    stop: Arc<AtomicBool>,
    /// While shed: the slot (UTC / period) the last block was in.
    shed_slot: Option<i64>,
}

/// Slots allowed to wait in all: a band whose earlier slot still waits
/// loses its new one anyway, so this only bounds a pile-up of bands.
const MAX_QUEUED: usize = 64;

impl Job for BandJob {
    fn kind(&self) -> web888_core::pool::JobKind {
        web888_core::pool::JobKind::Skimmer
    }

    fn rx(&mut self, b: &RxBlock) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        let ch = self.lease.channel();
        self.band
            .status
            .granted
            .store(ch.is_some(), Ordering::Relaxed);
        let Some(ch) = ch else {
            self.next_frame = None;
            return true;
        };
        let now = if b.arrived > 0.0 {
            b.arrived
        } else {
            unix_now()
        };
        self.clock.observe(b.end_frame(), now);
        if self.band.status.shed.load(Ordering::Relaxed) {
            // shed: no DSP either (the CPU is wanted elsewhere); its slots
            // are counted by the clock, and the audio starts over on resume
            self.next_frame = None;
            let period = timing(self.band.cfg.mode).period;
            if let Some(k) = self
                .clock
                .utc(b.end_frame() as f64)
                .map(|u| (u / period).floor() as i64)
            {
                if self.shed_slot.is_some_and(|p| p != k) {
                    self.band.status.shed_slots.fetch_add(1, Ordering::Relaxed);
                    self.queue.tick();
                }
                self.shed_slot = Some(k);
            }
            return true;
        }
        self.shed_slot = None;
        if Some(ch) != self.ch || self.next_frame != Some(b.first_frame) {
            // another channel, or a gap: start the audio over (not while
            // shed: every block would come here)
            self.ch = Some(ch);
            self.usb.reset();
            self.slotter.reset();
            self.audio_base = None;
            self.audio_count = 0;
        }
        self.next_frame = Some(b.end_frame());
        self.audio.clear();
        self.usb.block(b, ch, &mut self.audio);
        // Audio sample i (counted since the audio restarted) is frame
        // base + i * decimation; the filter's delay is 1-4 ms, well inside
        // FT8's timing tolerance.
        let r = self.rx_rate / AUDIO_RATE;
        let base = *self.audio_base.get_or_insert(b.first_frame as f64);
        if self.audio.is_empty() {
            return true; // its batch isn't full yet
        }
        let first = self.audio_count;
        self.audio_count += self.audio.len() as u64;
        let clock = &self.clock;
        let slots = self.slotter.push(
            first,
            &self.audio,
            |i| clock.utc(base + i * r),
            |t| clock.frame(t).map(|f| (f - base) / r),
        );
        for s in slots {
            if self.band.status.shed.load(Ordering::Relaxed) {
                self.band.status.shed_slots.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut q = self.queue.work.lock().unwrap();
            if q.len() >= MAX_QUEUED || q.iter().any(|w| Arc::ptr_eq(&w.band, &self.band)) {
                self.band.status.dropped.fetch_add(1, Ordering::Relaxed);
                drop(q);
                self.queue.observe(true);
                continue;
            }
            let queued = Instant::now();
            let at = clock.utc(b.end_frame() as f64).unwrap_or(s.start);
            q.push_back(Work {
                due: queued + time_left(self.band.cfg.mode, s.start, at),
                band: self.band.clone(),
                start: s.start,
                audio: s.audio,
                live: self.live,
                queued,
            });
            self.queue.ready.notify_one();
        }
        true
    }

    fn tick(&mut self, _now: Instant, _ctx: web888_core::pool::Ctx) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }
}

/// Run this thread only when nothing else wants the CPU.
fn idle_priority() {
    #[cfg(target_os = "linux")]
    {
        // zeroed: 32-bit musl's sched_param has more fields (SCHED_SPORADIC)
        // SAFETY: an all-zero sched_param is valid.
        let p: libc::sched_param = unsafe { std::mem::zeroed() };
        // The system call itself: musl's sched_setscheduler() is a stub
        // that always fails with ENOSYS (seen on the board's kernel in the
        // emulator). Pid 0 is the calling thread.
        // SAFETY: plain syscall on the calling thread, `p` outlives it.
        let r = unsafe {
            libc::syscall(
                libc::SYS_sched_setscheduler,
                0,
                libc::SCHED_IDLE,
                &p as *const libc::sched_param,
            )
        };
        if r != 0 {
            events::emit(
                events::Level::Warning,
                "skim",
                format!("SCHED_IDLE: {}", std::io::Error::last_os_error()),
            );
        }
    }
}

/// A WSPR slot with the band's calls (the decoder keeps them inside).
fn decode_wspr(
    d: &mut web888_wspr::Decoder,
    calls: &Calls,
    audio: &[f32],
    deadline: Instant,
) -> Vec<web888_wspr::Decode> {
    // (a band's slots don't overlap in the decoders: each is done before
    // the next one's end)
    let mut c = held(&calls.wspr);
    std::mem::swap(&mut d.hashes, &mut c);
    let out = d.decode_until(audio, Some(deadline));
    std::mem::swap(&mut d.hashes, &mut c);
    out
}

/// A JS8 message in one line; "…" where its beginning or end is missing.
fn js8_text(m: &web888_js8::Message) -> String {
    let text = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (a, b) = (
        if m.begun { "" } else { "… " },
        if m.ended { "" } else { " …" },
    );
    format!("{a}{text}{b}")
}

/// Whether a JS8 sender is a station's callsign: a part of it is one
/// (`DL/N0ABC`), and it isn't a group.
fn js8_station(call: &str) -> bool {
    !call.starts_with(['@', '<']) && call.split('/').any(web888_ftx::msg::plausible_call)
}

/// Who a VARA frame is from and what it is, in a line; none for traffic.
fn vara_text(f: &web888_vara::Frame) -> Option<String> {
    use web888_vara::Frame;
    Some(match f {
        Frame::Beacon { from, grid } => format!("BEACON {from} {grid}"),
        Frame::Cq { from, grid } => match grid {
            Some(g) => format!("CQ {from} {g}"),
            None => format!("CQ {from}"),
        },
        Frame::To { from, to, .. } => format!("{to} DE {from}"),
        Frame::Open { from } => format!("LINK DE {from}"),
        Frame::Data => return None,
    })
}

/// The frames of a VARA band's slot, with their starts from the slot's (s;
/// before it for one that began in the last).
fn decode_vara(
    band: &mut Option<GoingOn<web888_vara::Decoder>>,
    start: f64,
    audio: &[f32],
) -> Vec<(f64, web888_vara::Heard)> {
    let (d, before) = GoingOn::slot(band, start, audio, web888_vara::Decoder::calling);
    let heard = d.push(audio);
    heard.into_iter().map(|h| (h.start - before, h)).collect()
}

/// The middles of packet stations looked for, Hz above the dial: their tones
/// are at 1600 and 1800 Hz by custom.
const PACKET_HZ: (f64, f64) = (1100.0, 2300.0);
/// Seconds between two spots of a station that sends within a link.
const LINKED_S: f64 = 600.0;

/// As [`decode_vara`], of a packet band.
fn decode_packet(
    band: &mut Option<GoingOn<web888_ax25::Decoder>>,
    start: f64,
    audio: &[f32],
) -> Vec<(f64, web888_ax25::Heard)> {
    use web888_ax25::{Decoder, Modem};
    let new = || Decoder::new(Modem::Hf, PACKET_HZ.0, PACKET_HZ.1);
    let (d, before) = GoingOn::slot(band, start, audio, new);
    let heard = d.push(audio);
    heard.into_iter().map(|h| (h.start - before, h)).collect()
}

/// Who a packet frame is from and whom it is for, in a line.
fn packet_text(f: &web888_ax25::Frame) -> String {
    let kind = match f.kind {
        web888_ax25::Kind::Beacon => "BEACON",
        web888_ax25::Kind::Connect => "CALL",
        web888_ax25::Kind::Traffic => "LINK",
    };
    let via = f.via.iter().rev().find(|v| v.1);
    let via = via.map_or(String::new(), |v| format!(" VIA {}", v.0));
    format!("{kind} {} DE {}{via}", f.to, f.from)
}

/// As [`decode_vara`], of a PACTOR band.
fn decode_pactor(
    band: &mut Option<GoingOn<web888_pactor::Decoder>>,
    start: f64,
    audio: &[f32],
) -> Vec<(f64, web888_pactor::Heard)> {
    let (d, before) = GoingOn::slot(band, start, audio, web888_pactor::Decoder::hf);
    let heard = d.push(audio);
    heard.into_iter().map(|h| (h.start - before, h)).collect()
}

/// Whom a PACTOR call is for and, once it is known, from, in a line.
fn pactor_text(h: &web888_pactor::Heard) -> String {
    let kind = match h.kind {
        web888_pactor::Kind::Call => "CALL",
        web888_pactor::Kind::Robust => "ROBUST CALL",
        web888_pactor::Kind::Free => "FREE",
    };
    let to = h.to.as_ref().map_or(String::new(), |c| format!(" {c}"));
    let from = h
        .from
        .as_ref()
        .map_or(String::new(), |c| format!(" DE {c}"));
    format!("{kind}{to}{from}")
}

/// Whether a frame within a link is worth a spot: not when its station had
/// one a while ago.
fn link_is_news(linked: &mut HashMap<String, f64>, who: &str, now: f64) -> bool {
    linked.retain(|_, t| (now - *t).abs() < LINKED_S);
    if linked.contains_key(who) {
        return false;
    }
    linked.insert(who.into(), now);
    true
}

/// `f`'s result, or none when it panicked: one bad slot mustn't end the
/// decoder thread (with it all spots, on a board with one, while the
/// receiver seems well).
fn survive<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

fn decoder_thread(queue: Arc<Queue>, bus: Arc<SpotBus>, threads: usize) {
    idle_priority();
    let mut ft8 = web888_ftx::ft8::Decoder::new(Default::default());
    let mut ft4 = web888_ftx::ft4::Decoder::new(Default::default());
    let mut ft2 = web888_ftx::ft2::Decoder::new(Default::default());
    let mut wspr = web888_wspr::Decoder::new(Default::default());
    let mut js8 = web888_js8::Frames::new();
    // (made when a band wants it)
    let mut lq8: Option<web888_ftx::ft8::Decoder> = None;
    loop {
        let (w, waiting, others, decoders, turn) = {
            let mut q = queue.work.lock().unwrap();
            loop {
                let busy = queue.wspr_busy.load(Ordering::Relaxed);
                let free = |w: &&Work| may_go(w.band.cfg.mode, busy);
                let Some(first) = q.iter().filter(free).map(|w| w.queued).min() else {
                    q = queue.ready.wait(q).unwrap();
                    continue;
                };
                let wait = GATHER.saturating_sub(first.elapsed());
                if !wait.is_zero() {
                    q = queue.ready.wait_timeout(q, wait).unwrap().0;
                    continue;
                }
                let now = Instant::now();
                let keys = q.iter().map(|w| {
                    let cost = w.band.status.last_cpu_us.load(Ordering::Relaxed);
                    free(&w).then(|| (w.left(now), cost))
                });
                let k = pick(keys).expect("not empty");
                let w = q.remove(k).expect("in range");
                // The work that shares this slot's time: what is due by
                // then. Slots due later (FT8's, next to an FT4 slot) are
                // decoded after it, and don't shorten its share.
                let due = w.due + Duration::from_millis(500);
                let others: f64 = q
                    .iter()
                    .filter(|o| o.due <= due)
                    .map(|o| expected(&o.band.status))
                    .sum();
                let mode = w.band.cfg.mode;
                let turn = (mode == SkimMode::Wspr).then(|| WsprTurn::take(&queue));
                break (w, q.len(), others, decoders_for(mode, threads, busy), turn);
            }
        };
        let st = &w.band.status;
        let now = Instant::now();
        let share = share(w.left(now).max(0.0), decoders, expected(st), others);
        let deadline = now + Duration::from_secs_f64(share);
        let cpu0 = thread_cpu();
        let cut0 = ft8.stats.cut_short
            + ft4.stats.cut_short
            + ft2.cut_short
            + wspr.cut_short
            + js8.cut_short
            + lq8.as_ref().map_or(0, |d| d.stats.cut_short);
        // on air: the converter's offset added
        let dial = w.band.cfg.dial + w.band.offset_hz;
        let spot = |mode, freq: f64, snr, dt, message: String, sender, grid, uncertain| Spot {
            time: w.start,
            mode,
            dial_hz: dial,
            freq_hz: dial + freq,
            snr_db: snr,
            dt_s: dt,
            message,
            sender,
            grid,
            drift: None,
            dbm: None,
            live: w.live,
            uncertain,
        };
        let ftx = |mode, ds: Vec<web888_ftx::ft8::Decode>| -> Vec<Spot> {
            ds.into_iter()
                .map(|d| {
                    let u = web888_ftx::ft8::uncertain(&d);
                    let m = d.message;
                    spot(
                        mode,
                        d.freq as f64,
                        d.snr,
                        d.dt,
                        m.text,
                        m.sender,
                        m.grid,
                        u,
                    )
                })
                .collect()
        };
        let ds = survive(|| match w.band.cfg.mode {
            SkimMode::Ft8 => ftx(
                "FT8",
                ft8.decode_until(&w.audio, &mut held(&w.band.calls.ftx), Some(deadline)),
            ),
            SkimMode::Ft4 => ftx(
                "FT4",
                ft4.decode_until(&w.audio, &mut held(&w.band.calls.ftx), Some(deadline)),
            ),
            SkimMode::Ft2 => {
                let calls = &mut held(&w.band.calls.ftx);
                let (at, ds): (Vec<f32>, Vec<_>) = ft2
                    .decode_slot(&w.audio, calls, Some(deadline))
                    .into_iter()
                    .unzip();
                // (each in its own period)
                let mut spots = ftx("FT2", ds);
                for (s, at) in spots.iter_mut().zip(at) {
                    s.time += at as f64;
                }
                spots
            }
            SkimMode::Lq8 => {
                let d = lq8.get_or_insert_with(|| {
                    web888_ftx::ft8::Decoder::new(web888_ftx::ft8::Config::lq8())
                });
                let calls = &mut held(&w.band.calls.ftx);
                ftx("LQ8", d.decode_until(&w.audio, calls, Some(deadline)))
            }
            SkimMode::Js8 => {
                let sm = web888_js8::Submode::Normal;
                let frames = js8.decode_until(sm, &w.audio, Some(deadline));
                held(&w.band.calls.js8)
                    .push(sm, w.start, &frames)
                    .into_iter()
                    .map(|m| {
                        let text = js8_text(&m);
                        let grid = m.locator();
                        let sender = m.from.filter(|c| js8_station(c));
                        Spot {
                            // (the last frame's: a message takes minutes)
                            time: m.last,
                            ..spot("JS8", m.freq as f64, m.snr, m.dt, text, sender, grid, false)
                        }
                    })
                    .collect()
            }
            SkimMode::Vara => {
                let mut v = held(&w.band.calls.vara);
                decode_vara(&mut v, w.start, &w.audio)
                    .into_iter()
                    .filter_map(|(at, h)| {
                        let text = vara_text(&h.frame)?;
                        let call = h.frame.from()?;
                        // (other modes know it without an SSID)
                        let call = call.split_once('-').map_or(call, |c| c.0);
                        let grid = match &h.frame {
                            web888_vara::Frame::To {
                                position: Some((lat, lon)),
                                ..
                            } => Some(spot::grid_at(*lat, *lon)),
                            f => f.grid().map(str::to_string),
                        };
                        // (its middle, where the passband is)
                        let freq = 1500.0 + h.offset;
                        let s = spot(
                            "VARA",
                            freq,
                            h.snr,
                            0.0,
                            text,
                            Some(call.into()),
                            grid,
                            false,
                        );
                        Some(Spot {
                            time: w.start + at,
                            ..s
                        })
                    })
                    .collect()
            }
            SkimMode::Packet => {
                let calls = &w.band.calls;
                let mut p = held(&calls.packet);
                decode_packet(&mut p, w.start, &w.audio)
                    .into_iter()
                    .filter_map(|(at, h)| {
                        let f = &h.frame;
                        let time = w.start + at;
                        if f.kind == web888_ax25::Kind::Traffic
                            && !link_is_news(&mut held(&calls.linked), &f.from, time)
                        {
                            return None;
                        }
                        // the station on the air: a digipeater, if one repeated it
                        let call = f.heard();
                        // (the position is the sender's)
                        let at = f.position.filter(|_| call == Some(&f.from));
                        let grid = at.map(|(lat, lon)| spot::grid_at(lat, lon));
                        let call = call.map(|c| c.split('-').next().unwrap_or(c).into());
                        let s = spot(
                            "PACKET",
                            h.freq,
                            h.snr,
                            0.0,
                            packet_text(f),
                            call,
                            grid,
                            false,
                        );
                        Some(Spot { time, ..s })
                    })
                    .collect()
            }
            SkimMode::Pactor => {
                let mut p = held(&w.band.calls.pactor);
                decode_pactor(&mut p, w.start, &w.audio)
                    .into_iter()
                    .map(|(at, h)| {
                        // the station on the air: not the one called
                        let call = h.from.as_deref();
                        let call = call.map(|c| c.split('-').next().unwrap_or(c).into());
                        let text = pactor_text(&h);
                        Spot {
                            time: w.start + at,
                            ..spot("PACTOR", h.freq, h.snr, 0.0, text, call, None, false)
                        }
                    })
                    .collect()
            }
            SkimMode::Wspr => decode_wspr(&mut wspr, &w.band.calls, &w.audio, deadline)
                .into_iter()
                .map(|d| {
                    let m = d.message;
                    Spot {
                        drift: Some(d.drift),
                        dbm: Some(m.dbm),
                        ..spot("WSPR", d.freq, d.snr, d.dt, m.text, m.call, m.grid, false)
                    }
                })
                .collect::<Vec<Spot>>(),
        });
        drop(turn);
        let Some(ds) = ds else {
            // (the panic's own message is in the log)
            eprintln!(
                "skim: {} slot {}: the decoder failed, the slot is lost",
                w.band.label,
                w.start as u64 % 86_400
            );
            st.failed.fetch_add(1, Ordering::Relaxed);
            // what they were left holding isn't to be trusted
            ft8 = web888_ftx::ft8::Decoder::new(Default::default());
            ft4 = web888_ftx::ft4::Decoder::new(Default::default());
            ft2 = web888_ftx::ft2::Decoder::new(Default::default());
            wspr = web888_wspr::Decoder::new(Default::default());
            js8 = web888_js8::Frames::new();
            lq8 = None;
            *held(&w.band.calls.vara) = None;
            *held(&w.band.calls.packet) = None;
            *held(&w.band.calls.pactor) = None;
            continue;
        };
        let cpu = (thread_cpu() - cpu0).as_micros() as u64;
        st.cpu_us.fetch_add(cpu, Ordering::Relaxed);
        st.last_cpu_us.store(cpu, Ordering::Relaxed);
        st.slots.fetch_add(1, Ordering::Relaxed);
        let cut = ft8.stats.cut_short
            + ft4.stats.cut_short
            + ft2.cut_short
            + wspr.cut_short
            + js8.cut_short
            + lq8.as_ref().map_or(0, |d| d.stats.cut_short)
            - cut0;
        st.cut_short.fetch_add(cut, Ordering::Relaxed);
        st.last_cut.store(cut > 0, Ordering::Relaxed);
        st.last_slot.store(w.start as u64, Ordering::Relaxed);
        st.spots.fetch_add(ds.len() as u64, Ordering::Relaxed);
        let rate = ds.len() as f64 * 60.0 / timing(w.band.cfg.mode).period;
        let r = if st.slots.load(Ordering::Relaxed) == 1 {
            rate
        } else {
            st.recent() + RECENT_ALPHA * (rate - st.recent())
        };
        st.set_recent(r);
        queue.observe(cut > 0);
        if std::env::var_os("WEB888_SKIM_DEBUG").is_some() {
            eprintln!(
                "skim: {} slot {}: {} decodes, {:.0} ms CPU, {} queued",
                w.band.label,
                w.start as u64 % 86_400,
                ds.len(),
                (thread_cpu() - cpu0).as_secs_f64() * 1e3,
                waiting
            );
        }
        for d in ds {
            bus.publish(d);
        }
    }
}

struct Running {
    band: Arc<Band>,
    stop: Arc<AtomicBool>,
}

/// The skimmer service: bands from the config, decoder threads, spots.
pub struct Skimmers {
    channels: Arc<Channels>,
    pool: Arc<DspPool>,
    rx_rate: f64,
    live: bool,
    /// What the radio can tune (RF): bands outside are not run.
    rf: std::ops::RangeInclusive<f64>,
    /// The bands out of range already logged.
    out_of_range: Mutex<Vec<Skimmer>>,
    queue: Arc<Queue>,
    pub bus: Arc<SpotBus>,
    running: Mutex<Vec<Running>>,
    /// A converter's offset (Hz, as f64 bits), added to spots.
    offset_bits: std::sync::atomic::AtomicU64,
}

impl Skimmers {
    /// `live`: the radio receives live signals (see `Identity::live`);
    /// `rf`: the frequencies it can tune (`Caps::rf_range`).
    pub fn new(
        channels: Arc<Channels>,
        pool: Arc<DspPool>,
        rx_rate: f64,
        live: bool,
        rf: std::ops::RangeInclusive<f64>,
        threads: usize,
    ) -> std::io::Result<Arc<Self>> {
        let queue = Arc::new(Queue::default());
        let bus = SpotBus::new(10_000);
        for k in 0..threads.max(1) {
            let (q, b) = (queue.clone(), bus.clone());
            std::thread::Builder::new()
                .name(format!("skim{k}"))
                .spawn(move || decoder_thread(q, b, threads.max(1)))?;
        }
        Ok(Arc::new(Skimmers {
            channels,
            pool,
            rx_rate,
            live,
            rf,
            out_of_range: Mutex::new(vec![]),
            queue,
            bus,
            running: Mutex::new(vec![]),
            offset_bits: std::sync::atomic::AtomicU64::new(0f64.to_bits()),
        }))
    }

    /// A converter in front (`[radio] freq_offset_hz`): spots report the
    /// receiver's frequencies plus `hz` (bands started from now on).
    pub fn set_offset(&self, hz: f64) {
        let hz = if hz.is_finite() { hz } else { 0.0 };
        self.offset_bits.store(hz.to_bits(), Ordering::Relaxed);
    }

    /// Run the bands of `cfg` that are enabled at UTC hour `hour`; stop
    /// the others.
    pub fn apply(&self, cfg: &[Skimmer], hour: u32) {
        let want: Vec<&Skimmer> = cfg
            .iter()
            .filter(|s| s.enabled && s.dial > 0.0 && s.runs_at(hour))
            .filter(|s| self.in_range(s))
            .collect();
        let mut running = self.running.lock().unwrap();
        running.retain(|r| {
            let keep = want.iter().any(|w| **w == r.band.cfg);
            if !keep {
                events::emit(
                    events::Level::Notice,
                    "skim",
                    format!("stop {}", r.band.label),
                );
                r.stop.store(true, Ordering::Relaxed);
            }
            keep
        });
        for w in want {
            if running.iter().any(|r| r.band.cfg == *w) {
                continue;
            }
            let label = format!("{:?} {:.1} kHz", w.mode, w.dial / 1e3).to_lowercase();
            events::emit(events::Level::Notice, "skim", format!("start {label}"));
            let band = Arc::new(Band {
                cfg: w.clone(),
                label: label.clone(),
                status: BandStatus::default(),
                calls: Calls::default(),
                offset_hz: f64::from_bits(self.offset_bits.load(Ordering::Relaxed)),
            });
            let stop = Arc::new(AtomicBool::new(false));
            let lease = self
                .channels
                .acquire(Class::Skimmer, &label, w.dial + OFFSET_HZ);
            self.pool.add(Box::new(BandJob {
                band: band.clone(),
                lease,
                ch: None,
                usb: UsbAudio::new(self.rx_rate),
                clock: FrameClock::new(self.rx_rate),
                slotter: {
                    let t = timing(w.mode);
                    Slotter::new(t.period, t.collect, AUDIO_RATE)
                },
                rx_rate: self.rx_rate,
                next_frame: None,
                audio: vec![],
                audio_base: None,
                audio_count: 0,
                queue: self.queue.clone(),
                live: self.live,
                stop: stop.clone(),
                shed_slot: None,
            }));
            running.push(Running { band, stop });
        }
        let bands = running.iter().map(|r| r.band.clone()).collect();
        self.queue.shedder.lock().unwrap().set_bands(bands);
    }

    /// Whether the radio can tune `s`'s passband (the dial and 3 kHz
    /// above); a band that can't is logged once (a VHF radio would hear
    /// another band there, and spots would be wrong).
    fn in_range(&self, s: &Skimmer) -> bool {
        if self.rf.contains(&s.dial) && self.rf.contains(&(s.dial + 3_000.0)) {
            return true;
        }
        let mut logged = self.out_of_range.lock().unwrap();
        if !logged.contains(s) {
            events::emit(
                events::Level::Warning,
                "skim",
                format!(
                    "{:?} {:.1} kHz: outside the radio's {:.3}..{:.3} MHz, not run",
                    s.mode,
                    s.dial / 1e3,
                    self.rf.start() / 1e6,
                    self.rf.end() / 1e6
                )
                .to_lowercase(),
            );
            logged.push(s.clone());
        }
        false
    }

    /// The bands running now.
    pub fn bands(&self) -> Vec<Arc<Band>> {
        self.running
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.band.clone())
            .collect()
    }
}

impl Drop for Skimmers {
    fn drop(&mut self) {
        for r in self.running.lock().unwrap().iter() {
            r.stop.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js8_messages_as_spots() {
        for c in ["N0ABC", "K1ABC/P", "DL/K1ABC", "K1ABC/QRP"] {
            assert!(js8_station(c), "{c}");
        }
        for c in ["@ALLCALL", "@DX/NA", "<....>", "HELLO", ""] {
            assert!(!js8_station(c), "{c}");
        }
        let mut m = web888_js8::Message {
            submode: web888_js8::Submode::Normal,
            first: 0.0,
            last: 15.0,
            freq: 1000.0,
            dt: 0.0,
            snr: -10.0,
            text: "N0ABC: @ALLCALL  HI\nALL ".into(),
            begun: true,
            ended: true,
            from: None,
            to: None,
            grid: None,
        };
        assert_eq!(js8_text(&m), "N0ABC: @ALLCALL HI ALL");
        (m.begun, m.ended) = (false, false);
        assert_eq!(js8_text(&m), "… N0ABC: @ALLCALL HI ALL …");
    }

    /// A frame that begins in one slot and ends in the next; after a slot
    /// missed the decoder starts over.
    #[test]
    fn vara_goes_on_from_slot_to_slot() {
        use web888_vara::{level, synth};
        let l = level::levels(500).into_iter().find(|l| l.number == 2);
        let l = l.unwrap();
        let body = synth::chat(2, "N0CALL", "FN42aa", 23);
        let tones = synth::audio(&l, &synth::tones(&l, &body), 0.0, 0.1);
        let mut x = vec![0.0f32; 45 * 12_000];
        for (x, t) in x[13 * 12_000..].iter_mut().zip(&tones) {
            *x = *t;
        }
        synth::add_noise(&mut x, synth::sigma(0.1, 0.0), 1);
        let slot = |k: usize| &x[k * 180_000..(k + 1) * 180_000];
        let mut band = None;
        assert!(decode_vara(&mut band, 1000.0, slot(0)).is_empty());
        let got = decode_vara(&mut band, 1015.0, slot(1));
        assert_eq!(got.len(), 1);
        assert!((got[0].0 + 2.0).abs() < 0.02, "{}", got[0].0);
        assert_eq!(vara_text(&got[0].1.frame).unwrap(), "BEACON N0CALL FN42aa");
        let mut band = None;
        decode_vara(&mut band, 1000.0, slot(0));
        assert!(decode_vara(&mut band, 1030.0, slot(1)).is_empty());
        assert!(vara_text(&web888_vara::Frame::Data).is_none());
    }

    #[test]
    fn pactor_calls_as_spots() {
        use web888_pactor::synth;
        let mut x = vec![0.0f32; 30 * 12_000];
        for i in 0..4 {
            let b = match i {
                3 => synth::packet("1k1abc\r", 1, false),
                _ => synth::call("N0CALL", false),
            };
            let at = 11.0 + 1.25 * i as f64;
            synth::add(&mut x, at, &b, 1300.0, i % 2 == 1, 0.1);
        }
        synth::add_noise(&mut x, 0.1, 10.0, 1);
        // called in one slot, answered in the next
        let mut band = None;
        let got = decode_pactor(&mut band, 1000.0, &x[..180_000]);
        assert_eq!(got.len(), 1);
        assert!((got[0].0 - 11.0).abs() < 0.02, "{}", got[0].0);
        assert_eq!(pactor_text(&got[0].1), "CALL N0CALL");
        let got = decode_pactor(&mut band, 1015.0, &x[180_000..]);
        assert_eq!(got.len(), 1);
        assert!((got[0].0 + 4.0).abs() < 0.02, "{}", got[0].0);
        assert_eq!(pactor_text(&got[0].1), "CALL N0CALL DE K1ABC");
    }

    #[test]
    fn packet_stations_as_spots() {
        use web888_ax25::{Modem, synth};
        let mut x = vec![0.0f32; 30 * 12_000];
        let f = synth::frame("K1ABC-7", "W9XYZ", &[("N0CALL-1", true)], 0x3f, b"");
        let tones = synth::audio(Modem::Hf, &f, 1650.0, 0.1);
        for (x, t) in x[14 * 12_000 + 6_000..].iter_mut().zip(&tones) {
            *x = *t;
        }
        synth::add_noise(&mut x, 0.1, 10.0, 1);
        let mut band = None;
        assert!(decode_packet(&mut band, 1000.0, &x[..180_000]).is_empty());
        let got = decode_packet(&mut band, 1015.0, &x[180_000..]);
        assert_eq!(got.len(), 1);
        let (at, h) = &got[0];
        assert!(*at > -0.6 && *at < 0.6, "{at}");
        assert_eq!(packet_text(&h.frame), "CALL W9XYZ DE K1ABC-7 VIA N0CALL-1");
        let mut linked = HashMap::new();
        assert!(link_is_news(&mut linked, "K1ABC", 0.0));
        assert!(!link_is_news(&mut linked, "K1ABC", 300.0));
        assert!(link_is_news(&mut linked, "K1ABC", 700.0));
    }

    #[test]
    fn a_panicking_slot_is_survived() {
        assert_eq!(survive(|| 3), Some(3));
        let none: Option<u8> = survive(|| panic!("a bad slot (this test's)"));
        assert_eq!(none, None);
    }

    #[test]
    fn a_slots_time_is_by_the_bands_clock() {
        // handed out 13.5 s into the slot: 15 s to go, whatever the date
        for start in [0.0, 1_773_416_160.0, 1_798_082_400.0] {
            let d = time_left(SkimMode::Ft8, start, start + 13.5);
            assert!((d.as_secs_f64() - 15.0).abs() < 1e-6);
        }
        // the clock stepped between the two: never more than a slot's, nor
        // negative
        let t = timing(SkimMode::Ft8).done_by;
        let d = time_left(SkimMode::Ft8, 1_798_082_400.0, 1_773_416_160.0);
        assert_eq!(d.as_secs_f64(), t);
        let d = time_left(SkimMode::Ft8, 1_773_416_160.0, 1_798_082_400.0);
        assert_eq!(d, Duration::ZERO);
    }

    #[test]
    fn earliest_deadline_then_cheapest_band() {
        // FT8 slots due at 28.5 s, an FT4 one due at 13.8 s
        let keys = [(28.5, 5_000_000), (28.5, 500_000), (13.8, 900_000)].map(Some);
        assert_eq!(pick(keys.into_iter()), Some(2));
        assert_eq!(pick(keys[..2].iter().copied()), Some(1));
        assert_eq!(pick([None, keys[0]].into_iter()), Some(1));
        assert_eq!(pick([None].into_iter()), None);
        assert_eq!(pick(std::iter::empty()), None);
    }

    #[test]
    fn one_wspr_slot_at_a_time() {
        let q = Queue::default();
        let busy = || q.wspr_busy.load(Ordering::Relaxed);
        assert!(may_go(SkimMode::Wspr, busy()));
        let turn = WsprTurn::take(&q);
        assert!(!may_go(SkimMode::Wspr, busy()));
        assert!(may_go(SkimMode::Ft8, busy()) && may_go(SkimMode::Ft4, busy()));
        // the other modes share what is left of the decoders, WSPR has one
        assert_eq!(decoders_for(SkimMode::Ft8, 2, busy()), 1);
        assert_eq!(decoders_for(SkimMode::Ft8, 1, busy()), 1);
        assert_eq!(decoders_for(SkimMode::Wspr, 2, false), 1);
        drop(turn);
        assert_eq!(decoders_for(SkimMode::Ft8, 2, busy()), 2);
        // a decoder that panics gives it back
        let none: Option<()> = survive(|| {
            let _turn = WsprTurn::take(&q);
            panic!("a bad slot (this test's)")
        });
        assert!(none.is_none() && may_go(SkimMode::Wspr, busy()));
    }

    /// The decoders themselves: WSPR slots queued together go one after
    /// another, an FT8 slot queued behind them doesn't wait for them, and
    /// all get done.
    #[test]
    fn short_slots_pass_the_wspr_ones() {
        let q = Arc::new(Queue::default());
        let band = |mode, dial: f64| {
            let cfg = Skimmer {
                mode,
                dial,
                ..Default::default()
            };
            Arc::new(Band {
                cfg,
                label: format!("{mode:?} {dial}"),
                status: BandStatus::default(),
                calls: Calls::default(),
                offset_hz: 0.0,
            })
        };
        let add = |band: &Arc<Band>, audio: &[f32], left: u64| {
            q.work.lock().unwrap().push_back(Work {
                band: band.clone(),
                start: 0.0,
                audio: audio.to_vec(),
                live: false,
                queued: Instant::now(),
                due: Instant::now() + Duration::from_secs(left),
            });
            q.ready.notify_one();
        };
        let x = wspr_audio("K1ABC FN42 37");
        let wspr: Vec<_> = (0..3).map(|k| band(SkimMode::Wspr, k as f64)).collect();
        let ft8 = band(SkimMode::Ft8, 9.0);
        // (they end with the test's process)
        for _ in 0..2 {
            let (q, b) = (q.clone(), SpotBus::new(100));
            std::thread::spawn(move || decoder_thread(q, b, 2));
        }
        // the turn held here: WSPR waits, FT8 doesn't
        let turn = WsprTurn::take(&q);
        wspr.iter().for_each(|b| add(b, &x, 600));
        add(&ft8, &vec![0.0; 14 * 12_000], 600);
        let done = |b: &Arc<Band>| b.status.slots.load(Ordering::Relaxed);
        let wait = |f: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !f() && t.elapsed() < Duration::from_secs(300) {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(f());
        };
        wait(&|| done(&ft8) == 1);
        assert_eq!(wspr.iter().map(done).sum::<u64>(), 0);
        assert_eq!(q.work.lock().unwrap().len(), 3);
        drop(turn);
        wait(&|| wspr.iter().all(|b| done(b) == 1));
        assert!(
            wspr.iter()
                .all(|b| b.status.spots.load(Ordering::Relaxed) == 1)
        );
    }

    #[test]
    fn shares_follow_the_expected_cost_when_time_is_short() {
        // 14 s left on 2 decoders: 10 s of work fits, each gets it all
        assert_eq!(share(14.0, 2, 5.0, 5.0), 14.0);
        // 60 s of work in 28 s of room: a 6 s band gets 2.8 s, a 0.6 s one 0.28 s
        assert!((share(14.0, 2, 6.0, 54.0) - 2.8).abs() < 1e-9);
        assert!((share(14.0, 2, 0.6, 59.4) - 0.28).abs() < 1e-9);
    }

    /// 114 s of a WSPR signal on 1500 Hz.
    fn wspr_audio(text: &str) -> Vec<f32> {
        use web888_wspr::msg;
        let sym = msg::channel_symbols(&msg::pack(text).unwrap());
        let mut x = vec![0.0; 114 * 12_000];
        let mut ph = 0.0f64;
        for (k, s) in x[12_000..12_000 + 162 * 8192].iter_mut().enumerate() {
            let f = 1500.0 + (f64::from(sym[k / 8192]) - 1.5) * 12_000.0 / 8192.0;
            ph += std::f64::consts::TAU * f / 12_000.0;
            *s = 0.1 * ph.sin() as f32;
        }
        x
    }

    /// A band's slots go to whichever decoder is free: the call from one
    /// slot fills in the hash in the next, on that band and no other.
    #[test]
    fn a_bands_calls_are_known_to_every_decoder() {
        let (here, elsewhere) = (Calls::default(), Calls::default());
        let new = || web888_wspr::Decoder::new(Default::default());
        let (mut a, mut b) = (new(), new());
        let by = Instant::now() + Duration::from_secs(60);
        let text = |d: &mut web888_wspr::Decoder, c: &Calls, x: &[f32]| {
            let ds = decode_wspr(d, c, x, by);
            assert_eq!(ds.len(), 1);
            ds[0].message.text.clone()
        };
        let first = wspr_audio("K1ABC FN42 37");
        let then = wspr_audio("<K1ABC> FN42AX 37");
        assert_eq!(text(&mut a, &here, &first), "K1ABC FN42 37");
        assert_eq!(text(&mut b, &here, &then), "<K1ABC> FN42AX 37");
        assert_eq!(text(&mut a, &elsewhere, &then), "<...> FN42AX 37");
    }
}
