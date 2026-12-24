// SPDX-License-Identifier: GPL-3.0-or-later
//! The DSP pool (`doc/m3-multi-user.md` §4): a few worker threads (one per
//! core, pinned) run every session's per-block DSP, instead of a thread
//! per session.
//!
//! Each worker subscribes once to the hw thread's RX and WF blocks and
//! runs the [`Job`]s placed on it in its own thread, so a job's state
//! never moves between threads while it runs: every RX block and WF block
//! goes to every job, and after each round (an RX block, ~5 ms, or
//! [`TICK`] without one) every job gets a tick for timed output. A new
//! job goes to the worker with the fewest jobs. A job ends when it says so
//! (its session is gone); jobs aren't migrated when others leave, so new
//! ones fill the lighter worker first.
//!
//! Load shedding goes by what audio needs: how far a worker is behind,
//! in RX blocks waiting (about 5 ms each; a block lost counts as far
//! behind). More than [`BEHIND`] waiting raises its shed level (jobs see
//! it in [`Ctx`]; waterfalls halve their FFT budget per level, then their
//! rate), at most every [`RAISE_GAP`]; a second with never more than
//! [`CAUGHT_UP`] waiting, [`CALM`] after the last raise ([`LOSS_CALM`]
//! after a lost block), lowers it. Audio
//! is never shed. (Busy wall time slowed the views with the CPU a third
//! idle at 32 clients on the unit: preemption counted as load; the
//! workers' CPU time let them saturate the box at 16, and audio broke up.)
//!
//! Audio goes before drawing: with more than [`YIELD`] blocks waiting, the
//! jobs still to tick wait for a later round ([`Turn`]), at most
//! [`STARVED`] rounds without a tick. Jobs that didn't all get theirs for
//! [`LATE_TURN`] count as being behind, so the waterfalls slow down then
//! too.
//!
//! A worker admits one new job a round: many sessions arriving at once
//! (their first ticks set up filters and FFTs) don't stall it.
//!
//! Each worker also keeps its jobs' time per [`JobKind`], for the
//! metrics: every [`SAMPLE`]th round times each call (on the Zynq a clock
//! read is a system call, too dear for every call of every round), so the
//! per-kind time is an estimate; the worker's busy time is exact.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};
use web888_hw::{HwCmd, Subscriber};
use web888_radio::{RxBlock, WfBlock};

/// What a worker tells its jobs each tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ctx {
    /// Load shedding level: 0 = none.
    pub shed: u32,
}

/// What a job is, for the metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// A listener's audio chain (web or Kiwi).
    Audio,
    /// A waterfall view from the WF FFT.
    Waterfall,
    /// A waterfall view from the channelizer's bins (the zoom engine).
    Bins,
    /// A skimmer band's audio.
    Skimmer,
    Other,
}

impl JobKind {
    pub const ALL: [JobKind; 5] = [
        JobKind::Audio,
        JobKind::Waterfall,
        JobKind::Bins,
        JobKind::Skimmer,
        JobKind::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            JobKind::Audio => "audio",
            JobKind::Waterfall => "waterfall",
            JobKind::Bins => "bins",
            JobKind::Skimmer => "skimmer",
            JobKind::Other => "other",
        }
    }
}

const KINDS: usize = JobKind::ALL.len();

/// Rounds per timed round (the per-kind estimate).
pub const SAMPLE: u64 = 8;

/// Work for one client (a session's audio chain, a waterfall view). Each
/// method returns false when the job is finished.
pub trait Job: Send + 'static {
    /// What it is (the metrics).
    fn kind(&self) -> JobKind {
        JobKind::Other
    }
    fn rx(&mut self, _b: &RxBlock) -> bool {
        true
    }
    fn wf(&mut self, _b: &Arc<WfBlock>) -> bool {
        true
    }
    /// After each round: timed output, checking the client is still there.
    fn tick(&mut self, _now: Instant, _ctx: Ctx) -> bool {
        true
    }
}

/// RX blocks queued per worker: 64 blocks of ~5 ms.
const DEPTH: usize = 64;
/// WF blocks queued per worker.
const WF_DEPTH: usize = 256;
/// Longest time between ticks.
pub const TICK: Duration = Duration::from_millis(10);
/// RX blocks waiting above which a worker sheds load (half its queue,
/// about 160 ms), and at or below which it may stop. A round that draws
/// many views' lines leaves 10 or so waiting: normal, harmless.
pub const BEHIND: u64 = 32;
pub const CAUGHT_UP: u64 = 16;
/// RX blocks waiting above which they go before the jobs' ticks (~40 ms).
pub const YIELD: u64 = 8;
/// Rounds without a tick at most.
const STARVED: u32 = 8;
/// Every job's tick took longer than this: the worker is behind.
pub const LATE_TURN: Duration = Duration::from_millis(250);
/// Least time between two raises (the last one's effect), and calm time
/// after a raise before a lowering.
pub const RAISE_GAP: Duration = Duration::from_millis(250);
pub const CALM: Duration = Duration::from_secs(2);
/// Calm time after a lost block before a lowering (audio broke: the
/// level that stopped it holds longer).
pub const LOSS_CALM: Duration = Duration::from_secs(10);
/// After a lost block, how long the level the overload started from is
/// not gone back to (a load too big for it would only overflow again: a
/// zoomed view's full FFT budget lost blocks every 14 s, 2026-12-11);
/// doubled for a loss soon after the last hold ended, up to
/// [`MAX_FLOOR_HOLD`], back to this after a long calm.
pub const FLOOR_HOLD: Duration = Duration::from_secs(60);
pub const MAX_FLOOR_HOLD: Duration = Duration::from_secs(600);
const MAX_SHED: u32 = 8;

#[derive(Default)]
struct Load {
    jobs: AtomicUsize,
    /// Time spent in jobs, ns.
    busy_ns: AtomicU64,
    shed: std::sync::atomic::AtomicU32,
    /// Most RX blocks waiting in the last second.
    backlog: AtomicU64,
    /// Jobs and estimated time (ns) per kind.
    kind_jobs: [AtomicUsize; KINDS],
    kind_ns: [AtomicU64; KINDS],
}

impl Load {
    fn ended(&self, k: JobKind) {
        self.jobs.fetch_sub(1, Ordering::Relaxed);
        self.kind_jobs[k as usize].fetch_sub(1, Ordering::Relaxed);
    }
}

struct Worker {
    jobs: Sender<Box<dyn Job>>,
    load: Arc<Load>,
    rx_dropped: Arc<AtomicU64>,
    wf_dropped: Arc<AtomicU64>,
}

/// Where a job runs.
pub struct Placement {
    pub worker: usize,
    /// RX blocks the worker lost (its queue was full); shared by its jobs.
    pub rx_dropped: Arc<AtomicU64>,
    /// WF blocks the worker lost.
    pub wf_dropped: Arc<AtomicU64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkerStats {
    pub jobs: usize,
    pub busy: Duration,
    pub rx_dropped: u64,
    pub wf_dropped: u64,
    pub shed: u32,
    /// Most RX blocks waiting in the last second.
    pub backlog: u64,
    /// Jobs and their time (estimated, see the module docs) per kind, in
    /// [`JobKind::ALL`]'s order.
    pub kinds: [(usize, Duration); KINDS],
}

pub struct DspPool {
    workers: Vec<Worker>,
}

impl DspPool {
    /// `n` workers (at least one), subscribed to the hw thread's RX and
    /// WF blocks; worker k pinned to CPU k if `pin`.
    pub fn new(n: usize, hw: &Sender<HwCmd>, pin: bool) -> std::io::Result<Self> {
        let mut workers = Vec::new();
        for k in 0..n.max(1) {
            let (sub, blocks, rx_dropped) = Subscriber::new(DEPTH);
            let (wf_sub, wf_blocks, wf_dropped) = Subscriber::new(WF_DEPTH);
            let (jobs, jobs_rx) = channel();
            let load = Arc::new(Load::default());
            let l = load.clone();
            let rx = RxIn {
                blocks,
                sent: sub.sent(),
                lost: rx_dropped.clone(),
            };
            std::thread::Builder::new()
                .name(format!("dsp{k}"))
                .spawn(move || {
                    if pin {
                        pin_to_cpu(k);
                    }
                    prefer(DSP_NICE);
                    run(rx, wf_blocks, jobs_rx, l)
                })?;
            let _ = hw.send(HwCmd::SubscribeRx(sub));
            let _ = hw.send(HwCmd::SubscribeWf(wf_sub));
            workers.push(Worker {
                jobs,
                load,
                rx_dropped,
                wf_dropped,
            });
        }
        Ok(DspPool { workers })
    }

    /// A worker per CPU, pinned unless `WEB888_POOL_PIN=0`.
    pub fn per_cpu(hw: &Sender<HwCmd>) -> std::io::Result<Self> {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get());
        let pin = std::env::var("WEB888_POOL_PIN").map_or(true, |v| v != "0");
        Self::new(n, hw, pin)
    }

    pub fn workers(&self) -> usize {
        self.workers.len()
    }

    /// Run `job` on the least loaded worker.
    pub fn add(&self, job: Box<dyn Job>) -> Placement {
        let (k, w) = self
            .workers
            .iter()
            .enumerate()
            .min_by_key(|(_, w)| w.load.jobs.load(Ordering::Relaxed))
            .expect("at least one worker");
        let kind = job.kind();
        w.load.jobs.fetch_add(1, Ordering::Relaxed);
        w.load.kind_jobs[kind as usize].fetch_add(1, Ordering::Relaxed);
        if w.jobs.send(job).is_err() {
            w.load.ended(kind);
        }
        Placement {
            worker: k,
            rx_dropped: w.rx_dropped.clone(),
            wf_dropped: w.wf_dropped.clone(),
        }
    }

    pub fn stats(&self) -> Vec<WorkerStats> {
        self.workers
            .iter()
            .map(|w| WorkerStats {
                jobs: w.load.jobs.load(Ordering::Relaxed),
                busy: Duration::from_nanos(w.load.busy_ns.load(Ordering::Relaxed)),
                rx_dropped: w.rx_dropped.load(Ordering::Relaxed),
                wf_dropped: w.wf_dropped.load(Ordering::Relaxed),
                shed: w.load.shed.load(Ordering::Relaxed),
                backlog: w.load.backlog.load(Ordering::Relaxed),
                kinds: std::array::from_fn(|k| {
                    (
                        w.load.kind_jobs[k].load(Ordering::Relaxed),
                        Duration::from_nanos(w.load.kind_ns[k].load(Ordering::Relaxed)),
                    )
                }),
            })
            .collect()
    }
}

/// The calling thread's CPU time.
pub fn thread_cpu() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: plain syscall writing into `t`.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// A worker's RX blocks and how far behind it is.
struct RxIn {
    blocks: Receiver<Arc<RxBlock>>,
    /// Blocks queued for it, and lost (its queue was full).
    sent: Arc<AtomicU64>,
    lost: Arc<AtomicU64>,
}

/// Whose tick is next, when a round had no time for everyone's.
struct Turn {
    next: usize,
    /// Rounds without a tick.
    starved: u32,
    /// Jobs left in this turn, and when it began.
    left: usize,
    began: Instant,
    /// The last whole turn's length.
    took: Duration,
}

impl Turn {
    fn new(now: Instant) -> Self {
        Turn {
            next: 0,
            starved: 0,
            left: 0,
            began: now,
            took: Duration::ZERO,
        }
    }

    /// Tick `jobs` (`f`: false when one ended, and it goes) until all had
    /// theirs or `waiting` says that audio is.
    fn run<J>(
        &mut self,
        jobs: &mut Vec<J>,
        now: Instant,
        waiting: impl Fn() -> u64,
        mut f: impl FnMut(&mut J) -> bool,
    ) {
        if self.left == 0 {
            self.left = jobs.len();
            self.began = now;
        }
        let mut any = false;
        while self.left > 0 && !jobs.is_empty() {
            if waiting() > YIELD && (any || self.starved < STARVED) {
                break;
            }
            any = true;
            self.next %= jobs.len();
            if f(&mut jobs[self.next]) {
                self.next += 1;
            } else {
                jobs.remove(self.next);
            }
            self.left -= 1;
        }
        self.starved = if any { 0 } else { self.starved + 1 };
        if self.left == 0 {
            self.took = now.duration_since(self.began);
        }
    }

    /// The jobs' ticks come too late.
    fn late(&self, now: Instant) -> bool {
        self.took > LATE_TURN || (self.left > 0 && now.duration_since(self.began) > LATE_TURN)
    }
}

/// A worker's shed level from how far behind it is (see the module docs).
struct Shedding {
    level: u32,
    last_raise: Option<Instant>,
    last_loss: Option<Instant>,
    window: Instant,
    /// Most blocks waiting in this window, and in the last.
    max: u64,
    last_max: u64,
    lost_seen: u64,
    /// The level the current overload started from (before its first
    /// raise).
    settled: u32,
    /// After a loss: the lowest level until `floor_until`, and the hold
    /// the next loss starts from.
    floor: u32,
    floor_until: Option<Instant>,
    hold: Duration,
}

impl Shedding {
    fn new(now: Instant) -> Self {
        Shedding {
            level: 0,
            last_raise: None,
            last_loss: None,
            window: now,
            max: 0,
            last_max: 0,
            lost_seen: 0,
            settled: 0,
            floor: 0,
            floor_until: None,
            hold: FLOOR_HOLD,
        }
    }

    /// `waiting` RX blocks, `lost` in all so far, at `now`: the level.
    fn observe(&mut self, waiting: u64, lost: u64, now: Instant) -> u32 {
        let lost_new = lost > self.lost_seen;
        self.lost_seen = lost;
        let since = self.last_raise.map(|t| now.duration_since(t));
        if (waiting > BEHIND || lost_new) && since.is_none_or(|d| d >= CALM) {
            // an overload from a settled level
            self.settled = self.level;
        }
        if lost_new {
            self.lost(now);
        }
        self.max = self.max.max(waiting);
        if (waiting > BEHIND || lost_new)
            && self.level < MAX_SHED
            && since.is_none_or(|d| d >= RAISE_GAP)
        {
            self.level += 1;
            self.last_raise = Some(now);
        }
        if now.duration_since(self.window) >= Duration::from_secs(1) {
            let calm = since.is_none_or(|d| d >= CALM)
                && self
                    .last_loss
                    .is_none_or(|t| now.duration_since(t) >= LOSS_CALM);
            let floor = match self.floor_until {
                Some(t) if now < t => self.floor,
                _ => 0,
            };
            if self.max <= CAUGHT_UP && self.level > floor && calm {
                self.level -= 1;
            }
            self.last_max = self.max;
            self.max = 0;
            self.window = now;
        }
        self.level
    }

    /// A block lost at `now`: the level the overload started from is too
    /// low for a while.
    fn lost(&mut self, now: Instant) {
        let prev = self.last_loss.replace(now);
        match self.floor_until {
            // lost again soon after a hold ended: hold longer
            Some(t) if now >= t && now.duration_since(t) < self.hold => {
                self.hold = (self.hold * 2).min(MAX_FLOOR_HOLD);
            }
            // nothing lost for long: start over
            _ if prev.is_none_or(|p| now.duration_since(p) >= 4 * self.hold) => {
                self.hold = FLOOR_HOLD;
            }
            _ => {}
        }
        let active = self.floor_until.is_some_and(|t| now < t);
        let floor = (self.settled + 1).min(MAX_SHED);
        self.floor = if active { self.floor.max(floor) } else { floor };
        self.floor_until = Some(now + self.hold);
    }
}

fn run(
    rx_in: RxIn,
    wf_blocks: Receiver<Arc<WfBlock>>,
    new: Receiver<Box<dyn Job>>,
    load: Arc<Load>,
) {
    let mut jobs: Vec<(JobKind, Box<dyn Job>)> = Vec::new();
    let mut ctx = Ctx::default();
    let mut shedding = Shedding::new(Instant::now());
    let mut turn = Turn::new(Instant::now());
    let mut taken = 0u64;
    let mut round = 0u64;
    loop {
        // one new job a round: a crowd of sessions doesn't stall the rest
        match new.try_recv() {
            Ok(j) => jobs.push((j.kind(), j)),
            Err(TryRecvError::Empty) => {}
            // the pool is gone: finish
            Err(TryRecvError::Disconnected) => return,
        }
        let sample = round.is_multiple_of(SAMPLE);
        round += 1;
        let mut spent = [0u64; KINDS];
        // run one call of a job; false (and counted) when it ended
        let mut call = |k: JobKind, f: &mut dyn FnMut() -> bool| {
            let alive = if sample {
                let t = Instant::now();
                let a = f();
                spent[k as usize] += t.elapsed().as_nanos() as u64;
                a
            } else {
                f()
            };
            if !alive {
                load.ended(k);
            }
            alive
        };
        let rx = rx_in.blocks.recv_timeout(TICK);
        let t = Instant::now();
        match rx {
            Ok(b) => {
                taken += 1;
                jobs.retain_mut(|(k, j)| call(*k, &mut || j.rx(&b)));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(b) = wf_blocks.try_recv() {
            jobs.retain_mut(|(k, j)| call(*k, &mut || j.wf(&b)));
        }
        let now = Instant::now();
        let behind = || rx_in.sent.load(Ordering::Relaxed).saturating_sub(taken);
        turn.run(&mut jobs, now, behind, |(k, j)| {
            call(*k, &mut || j.tick(now, ctx))
        });
        let busy = t.elapsed();
        load.busy_ns
            .fetch_add(busy.as_nanos() as u64, Ordering::Relaxed);
        if sample {
            for (k, ns) in spent.iter().enumerate() {
                if *ns > 0 {
                    load.kind_ns[k].fetch_add(ns * SAMPLE, Ordering::Relaxed);
                }
            }
        }
        let waiting = behind();
        let short = if turn.late(now) { BEHIND + 1 } else { 0 };
        ctx.shed = shedding.observe(waiting.max(short), rx_in.lost.load(Ordering::Relaxed), now);
        load.shed.store(ctx.shed, Ordering::Relaxed);
        load.backlog.store(shedding.last_max, Ordering::Relaxed);
    }
}

/// The threads audio needs go before the rest (web, time codes, logs) for
/// the CPU: the hardware loop, whose rings hold least, then the workers.
pub const HW_NICE: i32 = -10;
const DSP_NICE: i32 = -5;

/// Give the calling thread the nice value `nice`. Without the right to
/// (not root: a desktop) it stays as it is.
pub fn prefer(nice: i32) {
    // SAFETY: a plain system call; on Linux 0 is the calling thread
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, nice);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = nice;
}

#[cfg(target_os = "linux")]
fn pin_to_cpu(k: usize) {
    // SAFETY: a zeroed cpu_set_t is a valid empty set; the call only
    // reads it
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(k, &mut set);
        if libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set) != 0 {
            eprintln!("dsp{k}: not pinned: {}", std::io::Error::last_os_error());
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn pin_to_cpu(_: usize) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records the blocks it saw; ends after `limit` blocks.
    struct Count {
        seen: Arc<Mutex<Vec<u64>>>,
        limit: usize,
    }

    impl Job for Count {
        fn rx(&mut self, b: &RxBlock) -> bool {
            let mut s = self.seen.lock().unwrap();
            s.push(b.first_frame);
            s.len() < self.limit
        }
    }

    fn block(first_frame: u64) -> RxBlock {
        RxBlock {
            first_frame,
            nch: 1,
            iq: vec![Default::default(); 10],
            overload: false,
            arrived: 0.0,
        }
    }

    /// A fake hw thread: the pool's subscriptions, fed by hand.
    fn pool(n: usize) -> (DspPool, web888_hw::Fanout<RxBlock>, usize) {
        let (tx, rx) = channel();
        let p = DspPool::new(n, &tx, false).unwrap();
        let mut f = web888_hw::Fanout::default();
        let mut subs = 0;
        for c in rx.try_iter() {
            match c {
                HwCmd::SubscribeRx(s) => {
                    f.add(s);
                    subs += 1;
                }
                HwCmd::SubscribeWf(_) => {}
                _ => panic!("subscription expected"),
            }
        }
        (p, f, subs)
    }

    fn wait_for(cond: impl Fn() -> bool) {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < Duration::from_secs(2), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn jobs_spread_over_workers_and_end_themselves() {
        let (p, mut hw, subs) = pool(2);
        assert_eq!(subs, 2);
        let seen: Vec<_> = (0..3).map(|_| Arc::new(Mutex::new(Vec::new()))).collect();
        let places: Vec<usize> = seen
            .iter()
            .enumerate()
            .map(|(k, s)| {
                p.add(Box::new(Count {
                    seen: s.clone(),
                    limit: 2 + k,
                }))
                .worker
            })
            .collect();
        assert_eq!(places, [0, 1, 0], "least loaded first");
        wait_for(|| p.stats().iter().map(|s| s.jobs).sum::<usize>() == 3);
        let other = JobKind::ALL
            .iter()
            .position(|&k| k == JobKind::Other)
            .unwrap();
        assert_eq!(p.stats()[0].kinds[other].0, 2);
        assert_eq!(p.stats()[0].kinds[0].0, 0);
        // give the workers time to pick the jobs up before the blocks
        std::thread::sleep(Duration::from_millis(150));
        for f in 0..5 {
            hw.send(block(f * 10));
        }
        wait_for(|| p.stats().iter().all(|s| s.jobs == 0));
        assert!(p.stats().iter().all(|s| s.kinds.iter().all(|k| k.0 == 0)));
        let got: Vec<Vec<u64>> = seen.iter().map(|s| s.lock().unwrap().clone()).collect();
        assert_eq!(got, [vec![0, 10], vec![0, 10, 20], vec![0, 10, 20, 30]]);
        // the next job goes to a now empty worker
        let s = Arc::new(Mutex::new(Vec::new()));
        assert_eq!(p.add(Box::new(Count { seen: s, limit: 1 })).worker, 0);
    }

    /// Takes 50 ms a tick, 10 once load is shed; records the shed level it's told.
    struct Hog(Arc<std::sync::atomic::AtomicU32>);

    impl Job for Hog {
        fn kind(&self) -> JobKind {
            JobKind::Skimmer
        }
        fn tick(&mut self, _: Instant, ctx: Ctx) -> bool {
            self.0.store(ctx.shed, Ordering::Relaxed);
            let ms = if ctx.shed > 0 { 10 } else { 50 };
            std::thread::sleep(Duration::from_millis(ms));
            true
        }
    }

    #[test]
    fn a_worker_behind_sheds_load() {
        let (p, mut hw, _) = pool(1);
        let level = Arc::new(std::sync::atomic::AtomicU32::new(0));
        p.add(Box::new(Hog(level.clone())));
        // blocks every 2 ms (more on a busy machine), a tick 50 at least
        // every STARVED + 1 of them: it falls behind
        let t = Instant::now();
        let mut k = 0;
        while level.load(Ordering::Relaxed) == 0 {
            assert!(t.elapsed() < Duration::from_secs(4), "no shedding");
            hw.send(block(k));
            k += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(p.stats()[0].shed >= 1);
        // the hog's time, estimated from every SAMPLEth round: over
        // enough of them, the long ticks past
        std::thread::sleep(Duration::from_millis(200));
        let s0 = &p.stats()[0];
        let sk = JobKind::Skimmer as usize;
        let t = Instant::now();
        while p.stats()[0].busy - s0.busy < Duration::from_millis(1200) {
            assert!(t.elapsed() < Duration::from_secs(4), "not busy");
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = &p.stats()[0];
        let (jobs, est) = s.kinds[sk];
        assert_eq!(jobs, 1);
        let (est, busy) = (est - s0.kinds[sk].1, s.busy - s0.busy);
        let r = est.as_secs_f64() / busy.as_secs_f64();
        assert!((0.5..1.5).contains(&r), "{est:?} of {busy:?}");
    }

    #[test]
    fn audio_goes_before_the_ticks() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut turn = Turn::new(t);
        let mut jobs: Vec<usize> = (0..5).collect();
        let mut seen = Vec::new();
        // nothing waiting: everyone's
        turn.run(
            &mut jobs,
            at(0),
            || 0,
            |j| {
                seen.push(*j);
                true
            },
        );
        assert_eq!(seen, [0, 1, 2, 3, 4]);
        // audio arrives during the third's tick: the rest wait, and go on
        // from there; an ended job goes
        let n = std::cell::Cell::new(0);
        seen.clear();
        turn.run(
            &mut jobs,
            at(5),
            || if n.get() < 3 { 0 } else { YIELD + 1 },
            |j| {
                n.set(n.get() + 1);
                seen.push(*j);
                *j != 1
            },
        );
        assert_eq!(seen, [0, 1, 2]);
        assert_eq!(jobs, [0, 2, 3, 4]);
        assert!(!turn.late(at(10)) && turn.late(at(300)));
        // always waiting: one tick in STARVED + 1 rounds
        seen.clear();
        for k in 0..2 * (STARVED as u64 + 1) {
            turn.run(
                &mut jobs,
                at(10 + k),
                || YIELD + 1,
                |j| {
                    seen.push(*j);
                    true
                },
            );
        }
        assert_eq!(seen, [3, 4]);
        assert!(!turn.late(at(400)), "that turn is complete");
    }

    #[test]
    fn shedding_follows_the_backlog() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Shedding::new(t0);
        // caught up: nothing
        assert_eq!(s.observe(1, 0, at(10)), 0);
        // behind: up at once, then not before the gap
        assert_eq!(s.observe(BEHIND + 1, 0, at(20)), 1);
        assert_eq!(s.observe(BEHIND + 1, 0, at(100)), 1);
        assert_eq!(s.observe(BEHIND + 1, 0, at(300)), 2);
        // a lost block counts as behind
        assert_eq!(s.observe(0, 3, at(600)), 3);
        // caught up: down a level a calm second, not before LOSS_CALM
        // (the last raise was for a lost block)
        let mut lv = Vec::new();
        for ms in (700..20000).step_by(100) {
            let l = s.observe(0, 3, at(ms));
            if lv.last() != Some(&l) {
                lv.push(l);
                if l < 3 {
                    assert!(ms >= 600 + LOSS_CALM.as_millis() as u64, "{ms}");
                }
            }
        }
        // not below the level the overload started from + 1 (a floor)
        assert_eq!(lv, vec![3, 2, 1]);
        // a busy second (more than CAUGHT_UP waiting) holds the level
        let mut s = Shedding::new(t0);
        s.observe(BEHIND + 1, 0, at(0));
        for ms in (100..6000).step_by(100) {
            assert_eq!(s.observe(CAUGHT_UP + 1, 0, at(ms)), 1);
        }
    }

    /// Calm from `from` ms to `to`: the level at the end, and when (ms) it
    /// first reached `goal`.
    fn calm(
        s: &mut Shedding,
        lost: u64,
        t0: Instant,
        from: u64,
        to: u64,
        goal: u32,
    ) -> (u32, Option<u64>) {
        let mut reached = None;
        let mut l = 0;
        for ms in (from..to).step_by(100) {
            l = s.observe(0, lost, t0 + Duration::from_millis(ms));
            if l == goal && reached.is_none() {
                reached = Some(ms);
            }
        }
        (l, reached)
    }

    #[test]
    fn a_loss_keeps_the_level_that_overflowed_away_a_while() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Shedding::new(t0);
        // settled at 0, overloaded: up, then a block lost
        assert_eq!(s.observe(BEHIND + 1, 0, at(0)), 1);
        assert_eq!(s.observe(BEHIND + 1, 1, at(300)), 2);
        let hold = FLOOR_HOLD.as_millis() as u64;
        // down to 1, not 0, until the hold is over
        let (l, _) = calm(&mut s, 1, t0, 400, 300 + hold - 100, 0);
        assert_eq!(l, 1);
        let (l, back) = calm(&mut s, 1, t0, 300 + hold - 100, 300 + hold + 3000, 0);
        assert_eq!(l, 0);
        assert!(back.unwrap() >= 300 + hold);
        // overloaded and lost again soon after: the hold doubles
        let t = 300 + hold + 5000;
        s.observe(BEHIND + 1, 2, at(t));
        let (l, _) = calm(&mut s, 2, t0, t + 100, t + 2 * hold - 1000, 0);
        assert_eq!(l, 1, "held for twice as long");
        let (l, _) = calm(&mut s, 2, t0, t + 2 * hold - 1000, t + 2 * hold + 3000, 0);
        assert_eq!(l, 0);
    }

    #[test]
    fn the_floor_follows_the_level_the_overload_started_from() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Shedding::new(t0);
        // up to 2 and settled there
        s.observe(BEHIND + 1, 0, at(0));
        s.observe(BEHIND + 1, 0, at(300));
        let (l, _) = calm(&mut s, 0, t0, 400, 2400, 99);
        assert_eq!(l, 2);
        // from 2: an overload and a loss: the floor is 3
        s.observe(BEHIND + 1, 1, at(5000));
        let (l, _) = calm(&mut s, 1, t0, 5100, 40_000, 99);
        assert_eq!(l, 3);
    }

    #[test]
    fn a_long_calm_resets_the_hold() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = Shedding::new(t0);
        s.observe(BEHIND + 1, 1, at(0));
        s.observe(BEHIND + 1, 2, at(70_000)); // soon after the first hold
        assert_eq!(s.hold, 2 * FLOOR_HOLD);
        let late = 70_000 + 5 * 2 * FLOOR_HOLD.as_millis() as u64;
        s.observe(BEHIND + 1, 3, at(late));
        assert_eq!(s.hold, FLOOR_HOLD);
    }
}
