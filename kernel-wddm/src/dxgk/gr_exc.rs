//! The graphics engine's stall interrupt on the host (issue #277), behind
//! `Trial\GrException` until proven. Off: no register is written.
//!
//! Measured (`nv_win_core::gpu::gr_exception`, trace of 2026-12-26): stock
//! has the engine's stall vector routed to the host (`400154h` =
//! `800000C0h`, leaf 6 bit 0, enabled) and handles graphics exceptions in
//! the host. This driver leaves the route at `400000C0h`, sees no interrupt
//! when pending work faults, and learns of the stopped channel from
//! Dxgkrnl's timeout.
//!
//! What this does (bit 0 of the value): at the point where the completion
//! thread may touch the tree it moves the route to the host, as stock has
//! it, and enables that one vector. The interrupt routine acknowledges the
//! leaf bit as stock does, reads the status words stock's routine reads
//! first, and masks the vector, because the engine keeps its exception
//! until it is serviced or reset and this driver does neither here. The
//! completion thread logs the status (`GrExc`, `GrExcP`) and enables the
//! vector again once the engine reports no exception (after the reset
//! that Dxgkrnl's timeout asks for).
//!
//! Not as stock, and the boundary of this change: stock's service itself
//! (96,982 register accesses in the traced round, see the module above) is
//! not reproduced, the engine's access switch `400500h` is not touched,
//! and the faulting channel is not reported to Dxgkrnl from here. With the
//! switch on, an exception is therefore seen at once and logged with the
//! engine's context, and recovery is still the timeout path.
//!
//! Start, stop and the re-enable run under the interrupt lock, like the
//! completion interrupt's (`intr::State`), whose enable clears every leaf
//! enable: the thread applies this one again after it.
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use nv_win_core::gpu::gr_exception::{self as gr, Status, Vector};
use nv_win_core::gpu::MmioAccess;

const LEAF: u32 = 0x00b8_1000;
const LEAF_EN_SET: u32 = 0x00b8_1200;
const LEAF_EN_CLEAR: u32 = 0x00b8_1400;
const TOP: u32 = 0x00b8_1600;
const TOP_EN_SET: u32 = 0x00b8_1608;
const TOP_EN_CLEAR: u32 = 0x00b8_1610;

/// `Trial\GrException` at device start. Bit 0: route the vector to the
/// host and report exceptions. Other bits: reserved, ignored.
pub(crate) static MODE: AtomicU32 = AtomicU32::new(0);

pub(crate) fn on() -> bool {
    MODE.load(Ordering::Relaxed) & 1 != 0
}

/// What the start found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The vector is routed to the host and enabled.
    Routed { before: u32, after: u32 },
    /// The route register holds no route: nothing was written.
    NoRoute(u32),
    /// The write did not take: the old word was written back.
    Refused { before: u32, after: u32 },
    /// The device is stopping.
    Closed,
}

/// One adapter's state. Zero-valid in the cleared adapter allocation.
pub(crate) struct State {
    /// The route is moved and the vector enabled. Changes under the
    /// interrupt lock only.
    live: AtomicBool,
    /// No start from here on (device stop).
    closed: AtomicBool,
    /// The route word before the move, to put back at the stop.
    before: AtomicU32,
    /// Leaf in bits 8..15, bit in bits 0..7.
    vector: AtomicU32,
    /// The interrupt routine masked the vector and waits for the thread.
    held: AtomicBool,
    /// Exceptions taken since the start.
    taken: AtomicU32,
    /// The last one the thread reported.
    reported: AtomicU32,
    fired: AtomicBool,
    status: [AtomicU32; 4],
}

impl State {
    #[cfg(test)]
    pub(crate) const fn new() -> Self {
        Self {
            live: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            before: AtomicU32::new(0),
            vector: AtomicU32::new(0),
            held: AtomicBool::new(false),
            taken: AtomicU32::new(0),
            reported: AtomicU32::new(0),
            fired: AtomicBool::new(false),
            status: [const { AtomicU32::new(0) }; 4],
        }
    }

    /// Device start, before the completion thread exists.
    pub(crate) fn open(&self) {
        self.held.store(false, Ordering::Relaxed);
        self.fired.store(false, Ordering::Relaxed);
        self.taken.store(0, Ordering::Relaxed);
        self.reported.store(0, Ordering::Relaxed);
        self.closed.store(false, Ordering::SeqCst);
    }

    /// Device stop: no start from here on. Returns whether there is a
    /// route to put back, in which case the caller runs `mask` under the
    /// interrupt lock.
    pub(crate) fn close(&self) -> bool {
        self.closed.store(true, Ordering::SeqCst);
        self.live()
    }

    pub(crate) fn live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    /// The vector is masked until the engine reports no exception.
    pub(crate) fn held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    fn where_(&self) -> Vector {
        let v = self.vector.load(Ordering::Acquire);
        Vector {
            leaf: v >> 8,
            bit: v & 0xff,
        }
    }

    /// Moves the route to the host and enables its vector. Under the
    /// interrupt lock. Also the way to apply the enables again after the
    /// completion interrupt's start cleared every leaf enable.
    pub(crate) fn enable(&self, bar: &mut impl MmioAccess) -> Start {
        if self.closed.load(Ordering::SeqCst) {
            return Start::Closed;
        }
        if self.live() {
            let v = self.where_();
            if !self.held() {
                bar.write32(LEAF_EN_SET + 4 * v.leaf, v.mask());
            }
            bar.write32(TOP_EN_SET, v.subtree());
            let now = bar.read32(gr::ROUTE);
            return Start::Routed {
                before: self.before.load(Ordering::Relaxed),
                after: now,
            };
        }
        let before = bar.read32(gr::ROUTE);
        let Some(v) = gr::vector(before) else {
            return Start::NoRoute(before);
        };
        let mut after = before;
        if !gr::is_host(before) {
            bar.write32(gr::ROUTE, gr::to_host(before));
            after = bar.read32(gr::ROUTE);
            if after != gr::to_host(before) {
                bar.write32(gr::ROUTE, before);
                return Start::Refused { before, after };
            }
        }
        self.before.store(before, Ordering::Relaxed);
        self.vector.store(v.leaf << 8 | v.bit, Ordering::Release);
        self.held.store(false, Ordering::Release);
        // A bit left pending from before the move is not an exception of
        // this start.
        bar.write32(LEAF + 4 * v.leaf, v.mask());
        bar.write32(LEAF_EN_SET + 4 * v.leaf, v.mask());
        self.live.store(true, Ordering::Release);
        bar.write32(TOP_EN_SET, v.subtree());
        Start::Routed { before, after }
    }

    /// Withdraws the enable and puts the route back. Under the interrupt
    /// lock.
    pub(crate) fn mask(&self, bar: &mut impl MmioAccess) {
        if self.live.swap(false, Ordering::AcqRel) {
            let v = self.where_();
            bar.write32(TOP_EN_CLEAR, v.subtree());
            bar.write32(LEAF_EN_CLEAR + 4 * v.leaf, v.mask());
            bar.write32(gr::ROUTE, self.before.load(Ordering::Relaxed));
            self.held.store(false, Ordering::Release);
        }
    }

    /// The interrupt routine's part. DIRQL: registers and atomics only.
    /// Returns whether a deferred call is wanted.
    pub(crate) fn service(&self, bar: &mut impl MmioAccess) -> bool {
        if !self.live() {
            return false;
        }
        let v = self.where_();
        let top = bar.read32(TOP);
        if top == u32::MAX || top & v.subtree() == 0 {
            return false;
        }
        let leaf = LEAF + 4 * v.leaf;
        let pending = bar.read32(leaf) & bar.read32(LEAF_EN_SET + 4 * v.leaf) & v.mask();
        if pending != 0 {
            // Held off first: the engine keeps the vector raised.
            bar.write32(LEAF_EN_CLEAR + 4 * v.leaf, v.mask());
            // Stock's first write of its service.
            bar.write32(leaf, v.mask());
            self.status[0].store(bar.read32(gr::INTR), Ordering::Relaxed);
            self.status[1].store(bar.read32(gr::EXCEPTION), Ordering::Relaxed);
            self.status[2].store(bar.read32(gr::GPC_PENDING), Ordering::Relaxed);
            self.status[3].store(bar.read32(gr::CURRENT), Ordering::Relaxed);
            self.held.store(true, Ordering::Release);
            self.taken.fetch_add(1, Ordering::AcqRel);
            self.fired.store(true, Ordering::Release);
        }
        bar.write32(TOP_EN_CLEAR, v.subtree());
        bar.write32(TOP_EN_SET, v.subtree());
        pending != 0
    }

    /// The deferred call's part: whether the completion thread is to be
    /// woken. DISPATCH_LEVEL.
    pub(crate) fn deferred(&self) -> bool {
        self.fired.swap(false, Ordering::AcqRel)
    }

    /// The thread's part: the status of an exception not yet reported,
    /// with its number since the start.
    pub(crate) fn take(&self) -> Option<(u32, Status)> {
        let taken = self.taken.load(Ordering::Acquire);
        if taken == self.reported.load(Ordering::Relaxed) {
            return None;
        }
        self.reported.store(taken, Ordering::Relaxed);
        Some((
            taken,
            Status {
                intr: self.status[0].load(Ordering::Relaxed),
                exception: self.status[1].load(Ordering::Relaxed),
                gpc_pending: self.status[2].load(Ordering::Relaxed),
                current: self.status[3].load(Ordering::Relaxed),
            },
        ))
    }

    /// Enables the vector again once the engine reports no exception.
    /// Under the interrupt lock. Returns whether it was enabled.
    pub(crate) fn rearm(&self, bar: &mut impl MmioAccess) -> bool {
        if !self.live() || !self.held() || self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let status = Status {
            intr: bar.read32(gr::INTR),
            ..Status::default()
        };
        if status.exception_pending() || status.intr == u32::MAX {
            return false;
        }
        let v = self.where_();
        // What the engine raised while it was held off belongs to the
        // exception already reported.
        bar.write32(LEAF + 4 * v.leaf, v.mask());
        self.held.store(false, Ordering::Release);
        bar.write32(LEAF_EN_SET + 4 * v.leaf, v.mask());
        bar.write32(TOP_EN_SET, v.subtree());
        true
    }
}

#[cfg(test)]
#[path = "gr_exc/tests.rs"]
mod tests;
