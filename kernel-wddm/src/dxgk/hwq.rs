//! Hardware queues behind `Trial\HwQueues` (issue #153). Off by default:
//! with the value absent or zero nothing here is reached and the driver
//! reports what it reported before (no node takes hardware queues).
//!
//! Bit 0: `DxgkDdiCreateHwQueue`, `DxgkDdiDestroyHwQueue` and
//! `DxgkDdiSubmitCommandToHwQueue` keep their queues in
//! `nv_win_core::scheduler::hw_queue::Table` and log what Dxgkrnl passes.
//! Bit 1: node 0 reports `ContextSchedulingSupported` in its metadata, which
//! is what makes Dxgkrnl create hardware queues. It is IGNORED while
//! [`SUBMIT_READY`] is false.
//!
//! What stock does is known now (621.47 on GB202, 2026-12-26; the records
//! and rules are in `nv_win_core::scheduler::hw_queue_wire`): one channel
//! group per context, one channel per queue, the GPFIFO ring owned by user
//! mode, and a submit that writes only the channel's put index and the
//! doorbell. The queue DDIs validate and log those records here.
//!
//! BOUNDARY (still not written, so no queue is bound and a submission to a
//! tracked queue is refused before any register is written):
//! - the channel of a queue with a ring at a user-mode GPU address, and the
//!   put / doorbell write of the submit;
//! - four reply fields of the queue record whose meaning is only inferred
//!   (`+5Ch`, `+78h`, `+7Ch`, `+84h`);
//! - the node list of the mode (no compute or clone nodes; compute work
//!   goes to node 0) and the second context format user mode then sends;
//! - asking Windows whether the feature is enabled
//!   (`DxgkCbIsFeatureEnabled(0)`), without which no node may report it;
//! - `DxgkDdiResetHwEngine` / `DxgkDdiResumeHwEngine` and the type 0Ch
//!   fault report.
#[cfg(not(test))]
use core::sync::atomic::{AtomicU32, Ordering};

/// `Trial\HwQueues`, read at device start.
#[cfg(not(test))]
static MODE: AtomicU32 = AtomicU32::new(0);

#[cfg(not(test))]
fn mode() -> u32 {
    MODE.load(Ordering::Relaxed)
}
#[cfg(not(test))]
fn set_mode(mode: u32) {
    MODE.store(mode, Ordering::Relaxed);
}

// Host tests run in parallel in one process and other test modules call
// the same queue DDIs, so there the value belongs to the test's thread.
#[cfg(test)]
std::thread_local! {
    static MODE: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}
#[cfg(test)]
fn mode() -> u32 {
    MODE.with(core::cell::Cell::get)
}
#[cfg(test)]
fn set_mode(mode: u32) {
    MODE.with(|m| m.set(mode));
}

pub(crate) const TRACK: u32 = 1;
pub(crate) const ADVERTISE: u32 = 2;

/// False until a queue can be bound to a channel and its progress fence
/// written as stock does. While false the driver never tells Dxgkrnl that
/// a node takes hardware queues, whatever the registry says.
pub(crate) const SUBMIT_READY: bool = false;

/// The node whose queues become hardware queues: the 3D engine's first
/// node. READ in 621.47 (`HANDOFF.md`, 2026-12-24): with hardware
/// scheduling "every queue of the graphics engine is a hardware queue on
/// node 0".
pub(crate) const NODE: u32 = 0;

pub(crate) fn configure(value: Option<u32>) -> u32 {
    let mode = value.unwrap_or(0) & (TRACK | ADVERTISE);
    set_mode(mode);
    mode
}

/// The queue DDIs use the table.
pub(crate) fn tracking() -> bool {
    mode() & TRACK != 0
}

/// `node` reports that it takes hardware queues.
pub(crate) fn advertised(node: u32) -> bool {
    advertised_in(mode(), SUBMIT_READY, node)
}

/// Advertising without tracking would send Dxgkrnl to the old model of the
/// queue DDIs, so it needs both bits.
pub(crate) const fn advertised_in(mode: u32, ready: bool, node: u32) -> bool {
    ready && node == NODE && mode & (TRACK | ADVERTISE) == TRACK | ADVERTISE
}

/// The user-mode record of `DxgkDdiCreateHwQueue`, validated as stock
/// validates it. `Ok(None)`: no record, which stock accepts.
///
/// # Safety
/// `arg.p_private_driver_data` must be readable for
/// `arg.private_driver_data_size` bytes when it is not null (Dxgkrnl passes
/// a kernel copy).
pub(crate) unsafe fn queue_request(
    arg: &super::DxgkArgCreateHwQueue,
) -> Result<Option<nv_win_core::scheduler::hw_queue_wire::QueueRequest>, nv_win_abi::NvStatus> {
    let data = if arg.p_private_driver_data.is_null() || arg.private_driver_data_size == 0 {
        None
    } else {
        Some(unsafe {
            core::slice::from_raw_parts(
                arg.p_private_driver_data.cast::<u8>(),
                arg.private_driver_data_size as usize,
            )
        })
    };
    nv_win_core::scheduler::hw_queue_wire::parse_queue_request(data)
}

/// The user-mode record of `DxgkDdiSubmitCommandToHwQueue`.
///
/// # Safety
/// As [`queue_request`], for `arg.dma_buffer_private_data`.
pub(crate) unsafe fn submission(
    arg: &super::DxgkArgSubmitCommandToHwQueue,
) -> Result<nv_win_core::scheduler::hw_queue_wire::Submission, nv_win_abi::NvStatus> {
    if arg.dma_buffer_private_data.is_null() {
        return Err(nv_win_abi::NvStatus::INVALID_ARGUMENT);
    }
    let data = unsafe {
        core::slice::from_raw_parts(
            arg.dma_buffer_private_data.cast::<u8>(),
            arg.dma_buffer_private_data_size as usize,
        )
    };
    nv_win_core::scheduler::hw_queue_wire::parse_submission(data)
}

#[cfg(test)]
#[path = "../../../tests/miniport/hwq.rs"]
mod tests;
