//! Command allocators shared between host lists (`VICTORY_ALLOCATOR_SHARE=0`:
//! each list its own, as before).
//!
//! Every host list had an allocator of its own, for good. On this card
//! (RTX 5080, measured 2026-12-01, `membench::memory_bench_what_a_host_list_costs`)
//! an allocator alone costs 5 KB and a closed list 12 KB, but the first time
//! a list opens on an allocator the driver gives that allocator its first
//! chunk: 0.62 MB of the PC's memory a pair, all of it in RAM, and a pair
//! released gives back two thirds of it. 200 lists recorded one after the
//! other through ONE allocator cost 2.8 MB in all. The game keeps some 2,100
//! host lists alive (a frame records about 200 of them; the rest wait in the
//! pool, stand with the title's lists, or wait out their submission): 1.3 GB
//! and more for chunks most of which hold nothing.
//!
//! Here a list has no allocator of its own. It takes one when it opens
//! ([`open`]), records into it, and when it closes ([`closed`]) the next list
//! to open takes the same one and records behind it: the host allows any
//! number of closed lists in one allocator and one open list at a time. An
//! allocator is reset when every list recorded into it since its last reset
//! has itself been reset or has gone ([`done`]), which a list is only after
//! its submissions have run (as its own allocator was reset then). So that an
//! allocator in steady use is reset at all, it is sealed after [`SEAL`]
//! recordings: no list opens on it again until that reset.
//!
//! What it holds then: the commands of the recordings in the air, in a few
//! dozen allocators, where there were 2,100 first chunks. Measured in the
//! first room with ray tracing (2026-12-01, m_base_rt against m_share_rt):
//! 112 allocators alive for 1.1 million recordings, the RAM the game holds
//! 30.7 to 29.1 GB, 34.0 to 32.7 ms a frame.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Whether host lists share allocators.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_ALLOCATOR_SHARE").is_none_or(|v| v != "0");
        if !on {
            tracing::info!("host lists have a command allocator each (VICTORY_ALLOCATOR_SHARE=0)");
        }
        on
    })
}

/// Recordings an allocator takes before it is sealed.
const SEAL: u32 = 32;
/// The most allocators kept for the next list to open on; one more is let go.
const KEPT: usize = 96;

/// An allocator lists share.
pub(super) struct Shared {
    allocator: ID3D12CommandAllocator,
    /// Lists that recorded into it since its last reset and were not reset
    /// since (the one open on it too).
    users: AtomicU32,
    /// Recordings begun in it since its last reset.
    recordings: AtomicU32,
    /// No list opens on it again before its reset.
    sealed: AtomicBool,
}

// SAFETY: a D3D12 object (free-threaded); one list at a time is open on it,
// and it is reset only by the one thread that holds it alone (`open`, `done`).
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    pub(super) fn allocator(&self) -> &ID3D12CommandAllocator {
        &self.allocator
    }
}

/// A list's hold on the allocator its recording lies in.
pub(super) type Loan = std::sync::Arc<Shared>;

/// Allocators no list is open on and that are not sealed: the last given
/// back first, so that few of them take the recordings of a frame.
static OPENABLE: Mutex<Vec<Loan>> = Mutex::new(Vec::new());

/// Since the start: allocators made, recordings opened, allocators sealed,
/// resets, allocators let go as the stock was full; and those alive now.
pub(super) static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// What [`open`] does with the allocator it took from the stock, by its
/// `users` and `recordings`: reset first if every list recorded into it is
/// done with and something was recorded (it holds nothing that runs).
fn reset_at_open(users: u32, recordings: u32) -> bool {
    users == 0 && recordings > 0
}

/// Whether an allocator is sealed after its `recordings`-th recording.
fn seals(recordings: u32) -> bool {
    recordings >= SEAL
}

/// An allocator for a list that opens now: one from the stock (reset first
/// if all recorded into it is done with), or a new one. The caller resets
/// its list onto it; no other list opens on it until [`closed`].
pub(super) fn open(device: &ID3D12Device) -> windows::core::Result<Loan> {
    let taken = OPENABLE.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let shared = match taken {
        Some(shared) => {
            if reset_at_open(shared.users.load(Ordering::Acquire), shared.recordings.load(Ordering::Relaxed)) {
                // SAFETY: no list is open on it (it was in the stock) and every
                // list recorded into it has been reset or has gone: nothing of
                // it runs or will.
                unsafe { shared.allocator.Reset()? };
                shared.recordings.store(0, Ordering::Relaxed);
                STATS[3].fetch_add(1, Ordering::Relaxed);
            }
            shared
        }
        None => {
            // SAFETY: plain object creation.
            let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[5].fetch_add(1, Ordering::Relaxed);
            std::sync::Arc::new(Shared {
                allocator,
                users: AtomicU32::new(0),
                recordings: AtomicU32::new(0),
                sealed: AtomicBool::new(false),
            })
        }
    };
    shared.users.fetch_add(1, Ordering::AcqRel);
    shared.recordings.fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(1, Ordering::Relaxed);
    Ok(shared)
}

/// The list that opened on `loan` closed: the next list to open may take the
/// allocator, unless it has taken its share of recordings and waits for its
/// reset.
pub(super) fn closed(loan: &Loan) {
    if seals(loan.recordings.load(Ordering::Relaxed)) {
        if !loan.sealed.swap(true, Ordering::AcqRel) {
            STATS[2].fetch_add(1, Ordering::Relaxed);
        }
        // (Its list holds it; reset by `done` when the last one is.)
        return;
    }
    give(loan.clone());
}

/// To the stock, or let go if the stock is full.
fn give(shared: Loan) {
    let mut stock = OPENABLE.lock().unwrap_or_else(|e| e.into_inner());
    if stock.len() < KEPT {
        stock.push(shared);
    } else {
        drop(stock);
        // (Gone when the lists that still hold it are done with it.)
        STATS[4].fetch_add(1, Ordering::Relaxed);
    }
}

/// A list that recorded into `loan` was reset, or has gone: its recording is
/// done with (its submissions have run, as for a list's own allocator). The
/// last one of a sealed allocator resets it and gives it to the stock.
pub(super) fn done(loan: Loan) {
    if loan.users.fetch_sub(1, Ordering::AcqRel) != 1 || !loan.sealed.load(Ordering::Acquire) {
        // Others still hold recordings in it, or it is in the stock (or open
        // under another list): `open` resets it when it takes it next.
        return;
    }
    // Sealed, and this was its last recording: nobody else has it (a sealed
    // one is not in the stock, and no list is open on it).
    // SAFETY: every list recorded into it has been reset or has gone.
    if unsafe { loan.allocator.Reset() }.is_ok() {
        STATS[3].fetch_add(1, Ordering::Relaxed);
        loan.recordings.store(0, Ordering::Relaxed);
        loan.sealed.store(false, Ordering::Release);
        give(loan);
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        STATS[5].fetch_sub(1, Ordering::Relaxed);
    }
}

/// For the frame-rate line.
pub(super) fn line() -> Option<String> {
    if !on() {
        return None;
    }
    let s = STATS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let stock = OPENABLE.lock().unwrap_or_else(|e| e.into_inner()).len();
    Some(format!(
        "command allocators shared between host lists (VICTORY_ALLOCATOR_SHARE=0: one each): {} alive, {stock} of them free for the next list \
         to open on; since the start {} made, {} recordings opened, {} sealed after {SEAL} recordings, {} resets, {} let go as {KEPT} \
         were free",
        s[5], s[0], s[1], s[2], s[3], s[4]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An allocator taken from the stock is reset first only when nothing
    /// recorded into it is still to run; it is sealed after its share of
    /// recordings.
    #[test]
    fn an_allocator_is_reset_when_its_lists_are_done_with() {
        // Fresh, or just reset: nothing to reset.
        assert!(!reset_at_open(0, 0));
        // Recordings in it whose lists have all been reset: reset before the next.
        assert!(reset_at_open(0, 5));
        // A list still holds a recording in it: the next one goes behind it.
        assert!(!reset_at_open(1, 5));
        assert!(!reset_at_open(3, 31));
        // Sealed at its share, not before.
        assert!(!seals(SEAL - 1));
        assert!(seals(SEAL));
        assert!(seals(SEAL + 1));
    }
}
