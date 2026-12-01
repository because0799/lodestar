//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`victory_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! A 64 KiB page in a title buffer that holds all of it is in that buffer's
//! copy ([`crate::shadow`]), which every other access uses. A page outside
//! buffers has a page of its own in an **arena**: memory of ours with a copy
//! on the card ([`crate::shadow::by_address`]). The streamed structures lie
//! anywhere between other data (6.6 GB of title memory in 4 MiB windows, run
//! light-1; 8 GB in windows of 256 KiB, light-2), so a page is what is kept.
//!
//! This module keeps what a shader needs to find the pages:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one for all lists, entries only ever go from empty to filled.
//!   The CPU writes it in memory of its own and shaders read a copy of that
//!   on the card, brought up to date as title memory is (over the bus, every
//!   step of every ray waited for it);
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the pages are there from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before one of its dispatches the host makes ready what it can
//! see the dispatch name:
//!
//! - 256 KiB from each root view outside buffers, and where title memory has a
//!   packed ("dehydrated") structure there, all of it: the title ships its
//!   structures packed, and the builder's rehydration stages unpack each in
//!   place once it is streamed in;
//! - 4 MiB from each unordered access view outside buffers (structures built);
//! - the page of each pair of root constants that is a title address and of
//!   each root constant that is one in 256-byte units;
//! - the first page of every structure a list's upload memory names
//!   (a top-level build's instances).
//!
//! **What comes back to title memory**: what the builder stores in title
//! buffers of at most [`BACK`] bytes it names (the sizes the title reads to
//! make a structure smaller). Structures and scratch memory stay on the card
//! (the first whole run of the builder wrote garbage over the title's
//! objects). So an arena's page is the only place a structure is whole, and
//! title memory must not go over it: of a page the title wrote only the
//! dwords that changed since they were last taken go up. A packed structure
//! goes up whole when the builder comes to it, whatever is known of it: the
//! same bytes streamed in again do not differ from those last taken, and the
//! card holds them unpacked (run light-3: a quarter of the structures
//! unpacked a second time, into garbage all over their neighbours).
//!
//! **Stores are bounded**: a structure the builder misreads makes it store
//! anywhere. Pages of title buffers take its stores only once one of its
//! dispatches was given that buffer as an unordered access view (its scratch
//! memory, its results); what else a store reaches is an arena's.
//!
//! A packed structure is gone when title memory has no header of it any more
//! (looked at over [`SWEEP`] frames); the pages it alone has are given back.
//!
//! Pages taken by a fault are kept under a byte budget
//! (`VICTORY_RT_FAULT_MB`, 2048): the oldest that no structure owns and no
//! shader has looked at lately go back first, so later faults can still be
//! mapped, and at the budget as many go as the title's pages it turned down
//! ([`fault_cap`]). `VICTORY_RT_FAULT_KEEP=0` keeps the old, once-only
//! budget. A frame takes at most 4,095 (`VICTORY_BVH_FAULTS`).
//!
//! The dispatches that build or store note what they miss apart from the
//! walkers, each builder program in an area of its own ([`areas`]), and
//! what two of the builder's programs read through pointers is made ready
//! before they run ([`follow`]).
//!
//! shortcut: a page held for anything else is kept for the rest of the run.
//! shortcut: pages a list does not name are looked at again in turn, over
//! [`SWEEP`] frames.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer).
const COPIES: u32 = (1 << 12) - 1;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// An arena's bytes.
const ARENA: u64 = 64 << 20;
/// What is compared at a time.
const PIECE: usize = 4096;
/// Pages held, at most (3 GiB).
const MOST: usize = 3 << 14;
/// Pages of title memory with small title buffers in them, at most.
const WINDOWS: usize = 512;
/// The biggest packed structure taken for one.
const PACKED: u64 = 64 << 20;
/// For so many frames what a page holds may still be on its way.
const YOUNG: u64 = 4;
/// Free pages there are, at least, when a list is recorded.
const SPARE: usize = 1024;
/// A packed structure not named for so many frames is another one.
const AGAIN: u64 = 8;
/// From a root view; from one that is written (a structure being built).
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
/// The biggest title buffer whose builder results come back.
const BACK: u64 = 256 << 10;
/// Pages taken from the faults in one frame, at most, unless
/// `VICTORY_BVH_FAULTS` says otherwise ([`fault_cap`]): every page a frame's
/// notes can hold.
///
/// It was 128 (a ray in a structure that is not right goes anywhere, and
/// 2,048 a frame took all the pages there were in the first seconds, run
/// light-4). Ported from our tree (2026-11-30), where it was measured with
/// the builder's notes kept apart ([`BUILT_AREAS`]): the builder's programs
/// alone touch 12,000 to 18,000 pages that nothing names (vertex and index
/// data, instances, structures past their views' spans), a tenth of them a
/// frame at 128, so what was built meanwhile was built from zeros. With
/// every page a frame's notes can hold taken (and 2 GiB held,
/// [`FAULT_MB`]) a page is missed once instead of 2.2 times: the first room
/// went from 14.7 to 19.3 frames a second and a house interior from black
/// between its windows to lit (runs rt4_b, rt4_c, rt4_d).
const FAULTS: usize = MEMORY_FAULTS as usize - 1;
/// The once-only budget, when recycling is switched off.
const FAULTS_ALL: usize = 2048;
/// Note areas of the dispatches that build or store ([`areas`]): one for
/// each builder program (the last for all past them).
const BUILT_AREAS: usize = 64;
/// Frames over which every page is looked at once.
const SWEEP: usize = 128;
/// The faulted pages' budget in MiB when none is given.
///
/// Upstream's was 1,024. Ported from our tree (2026-11-30): ours held 32,768
/// pages (2 GiB) and never reached it; one house interior alone holds about
/// 0.97 GB of arenas with the builder, right at 1,024 MiB, where (unless the
/// room [`fault_cap`] can make is asked for) nothing new is taken any more.
const FAULT_MB: u64 = 2048;

/// The number of pages `VICTORY_RT_FAULT_MB` asks for (2048 MiB by default).
fn fault_pages(value: Option<&str>) -> usize {
    let mb = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(FAULT_MB);
    (mb.saturating_mul(1 << 20) / PAGE) as usize
}

fn fault_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| fault_pages(std::env::var("VICTORY_RT_FAULT_MB").ok().as_deref()))
}

/// Whether faulted pages are recycled under a budget. `=0` keeps the old,
/// once-only budget ([`FAULTS_ALL`]).
fn recycle_faults(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

fn fault_recycle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| recycle_faults(std::env::var("VICTORY_RT_FAULT_KEEP").ok().as_deref()))
}

/// `VICTORY_BVH_FAULTS=<a frame>[,<room>]`: how many pages a frame's faults
/// take at most ([`FAULTS`], 4,095, unless given; at most that), and whether
/// at the budget ([`fault_limit`]) the oldest pages make room for the title's
/// pages the budget turned down (`<room>` 1; 0, the default: as upstream has
/// it, nothing new is taken at the budget). A number left out, or not one,
/// is as not given.
///
/// The room is off unless asked for: it brings to life upstream's
/// retirement, which by reading has never run, and no run of either tree
/// has measured it (ours with 2 GiB never reached the budget). Retirement
/// protects only pages born or looked at in the last [`YOUNG`] frames, so a
/// page the walkers use every frame may go and come back again and again.
/// To be turned on after a run at the budget shows it helps.
///
/// The room: upstream's [`Memory::retire_faults`] lets pages go only while
/// more than the budget are held, and a page is taken only while fewer are,
/// so at the budget no page was ever let go and none taken again: what
/// shaders found through pointers from then on read zeros for good. Our tree
/// had the same fault in another form (2026-11-30, run rt2_b: the budget
/// reached in the first minute, "made=0" after it, a room dark on one side
/// for the rest of the run). Now as many go back as [`wanted_of`] counts of
/// the title's among those turned down. Ported from our tree (2026-11-30),
/// where the room came by setting pages aside.
fn fault_cap() -> (usize, bool) {
    static CAP: OnceLock<(usize, bool)> = OnceLock::new();
    *CAP.get_or_init(|| fault_cap_of(std::env::var("VICTORY_BVH_FAULTS").ok().as_deref()))
}

/// [`fault_cap`] for what the switch says (`None`: not given).
fn fault_cap_of(set: Option<&str>) -> (usize, bool) {
    let mut parts = set.unwrap_or("").split(',').map(|part| part.trim().parse::<u64>().ok());
    let a_frame = parts.next().flatten().map_or(FAULTS, |n| n.min(FAULTS as u64) as usize);
    let room = parts.next().flatten().is_some_and(|n| n != 0);
    (a_frame, room)
}

/// Of the pages noted that the budget turned down, in their order: how many
/// are the title's, up to `a_frame`. `look` says whether a page is the
/// title's, or `None` where it cannot be whatever the title's memory holds (a
/// small number taken for an address, one turned down already). Only a look
/// costs (a walk of the title's memory), so only looks are bounded, at
/// `2 * a_frame`.
///
/// Ported from our tree (fixed there 2026-11-30 01:58): a wrong structure
/// notes hundreds of small numbers, which come first in the order and,
/// counted as askings, used up every one before a page of the title's was
/// reached; at the budget none of the title's then ever came (run rt2_b).
fn wanted_of(pages: &[u64], a_frame: usize, mut look: impl FnMut(u64) -> Option<bool>) -> usize {
    let (mut wanted, mut looked) = (0, 0);
    for &page in pages {
        if wanted >= a_frame || looked >= 2 * a_frame {
            break;
        }
        if let Some(ours) = look(page) {
            looked += 1;
            wanted += usize::from(ours);
        }
    }
    wanted
}

/// Whether an arena is its copy's CPU side, so that the PC's memory holds it
/// once (on; `VICTORY_ARENA_OWN=0`: twice, as before, the arena and a CPU
/// side of the same 64 MiB that the refresh compares with it word by word).
/// Measured on 2026-12-01 in the first room with ray tracing, 28 arenas, two
/// pairs: 29.2 to 27.4 GB of RAM held, 9.9 to 8.0 GB of memory shared with
/// the card, the frame's time the same; the saved frames of the cafe, the
/// cell and the street right with it. Not with the upload checker, which
/// reads CPU sides as buffers.
fn arena_own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_ARENA_OWN").is_none_or(|v| v != "0") && !crate::host::upcheck::on();
        if on {
            tracing::info!("title memory by address: an arena is its copy's CPU side, held once in the PC's memory (VICTORY_ARENA_OWN=0: twice)");
        }
        on
    })
}

/// What a draw or dispatch does with title memory by address.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    /// Stores by address, as the structure builder; `back`: its results in
    /// small title buffers come back.
    Builds { back: bool },
}

/// A page of title memory in an arena.
struct Held {
    /// Where in the arena's memory, and the arena's place in `copies`.
    at: usize,
    copy: usize,
    /// The write-watch asking after which it was last taken (0: never).
    taken: u64,
    /// The frame it was last looked at in, and the one it came in.
    looked: u64,
    born: u64,
    /// Packed structures that have bytes in it, and whether it is held for
    /// them alone.
    owners: u32,
    theirs: bool,
}

/// A packed structure the builder came to.
struct Packed {
    /// The frame it last did.
    frame: u64,
    len: u64,
    /// Its first two dwords in title memory.
    header: u64,
}

struct Memory {
    /// The CPU's entries (number, offset), and the copy shaders read.
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    /// The same for the dispatches that build or store, [`BUILT_AREAS`] note
    /// areas of [`MEMORY_FAULTS`] dwords, one for each builder program
    /// ([`areas`]). Ported from our tree (2026-11-30): with one area for the
    /// builder's programs and the walkers alike, a builder's note was often
    /// overwritten before it was read (a place holds one page number), and
    /// what a structure is built from or stored into must come at once: a
    /// walker that misses a page walks it right a few frames later, a
    /// structure built from a page that was not there stays wrong for as
    /// long as the title keeps it, and the title builds most of them once.
    built_faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`.
    copies: Vec<Arc<Shadow>>,
    /// Places of title buffers' copies among `copies`.
    numbers: HashMap<usize, usize>,
    /// Arenas: place in `copies`, address.
    arenas: Vec<(usize, usize)>,
    /// By title page.
    pages: HashMap<u64, Held>,
    /// Their numbers in the order they came, and where the sweep is.
    order: Vec<u64>,
    sweep: usize,
    /// Windows of title memory itself ([`Memory::map`]).
    windows: usize,
    /// Packed structures the builder came to: the frame it last did.
    packed: HashMap<u64, Packed>,
    /// Their addresses in the order they came, and where the sweep is.
    packed_order: Vec<u64>,
    packed_sweep: usize,
    /// Places of pages that are free: the copy, the address in the arena.
    free: Vec<(usize, usize)>,
    /// Copies of title buffers the builder may store in.
    open: std::collections::HashSet<usize>,
    /// Pages still held after a fault.
    fault_held: Faults,
    /// Per host view heap (by address): the first slot of its run, and how
    /// many copies have their view there.
    heaps: HashMap<usize, (u32, u32)>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
    stats: Stats,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
    #[cfg(feature = "diagnostics")]
    trace: trace::Trace,
}

/// Since the last report.
#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unknown: u64,
    back: u64,
    /// Pages looked at, bytes that changed, packed structures sent.
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    /// Pages that came for an address in constants, a written view, another
    /// view, a structure named in upload memory.
    came: [u64; 4],
    micros: u64,
    /// Looks put off while another asking held the range (VICTORY_MEMORY_NO_WAIT).
    put_off: u64,
    /// Of `micros`, in the write watch's answer.
    asked: u64,
    /// Pages taken for faults; of the title's pages the budget turned down,
    /// those wanted ([`wanted_of`]); faulted pages let go.
    taken: u64,
    turned: u64,
    retired: u64,
    /// Pages of the title's that dispatches which build or store found
    /// empty (each an input read as 0 or a store dropped), the frames that
    /// had any, and the most of one frame.
    built_lost: u64,
    built_frames: u64,
    built_most: u64,
    /// [`follow`]: dispatches followed, the pages that came for them when
    /// recorded, and the microseconds that took.
    followed: [u64; 3],
    /// [`follow`]: the structures instances name, by what their first page
    /// was before it was made ready: on the card already, and without a
    /// copy with title memory holding a packed structure, a header that is
    /// not packed, nothing, something else; and on the card only as taken
    /// for a fault.
    instances: [u64; 6],
}

/// Takes the page numbers of a note area of [`MEMORY_FAULTS`] dwords into
/// `into`, and clears them (dword 0 is the shaders' sink).
///
/// # Safety
/// `notes` is a mapping of at least that many dwords.
unsafe fn take_area(notes: *mut u32, into: &mut Vec<u64>) {
    for i in 1..MEMORY_FAULTS as usize {
        // SAFETY: inside the area; the GPU may be writing, a number missed
        // now is written again next frame.
        let at = unsafe { notes.add(i) };
        // SAFETY: as above.
        let page = unsafe { at.read_volatile() };
        if page != 0 {
            into.push(u64::from(page));
            // SAFETY: as above.
            unsafe { at.write_volatile(0) };
        }
    }
}

/// Pages taken from faults and still held. The order is only a hint: a page
/// given back with its packed structure leaves a stale entry, and one that is
/// protected goes to the back for the next pass.
#[derive(Default)]
struct Faults {
    live: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Faults {
    fn add(&mut self, page: u64) {
        if self.live.insert(page) {
            self.order.push_back(page);
        }
    }

    fn forgot(&mut self, page: u64) {
        self.live.remove(&page);
    }

    fn len(&self) -> usize {
        self.live.len()
    }

    /// The oldest pages to let go while over `limit`, leaving the protected
    /// ones in the ring. Each page is looked at at most once per call.
    fn retire(&mut self, limit: usize, mut protected: impl FnMut(u64) -> bool) -> Vec<u64> {
        let mut gone = Vec::new();
        for _ in 0..self.order.len() {
            if self.live.len() <= limit {
                break;
            }
            let Some(page) = self.order.pop_front() else { break };
            if !self.live.contains(&page) {
                continue;
            }
            if protected(page) {
                self.order.push_back(page);
                continue;
            }
            self.live.remove(&page);
            gone.push(page);
        }
        gone
    }
}

// SAFETY: the mappings are of memory the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// Nanoseconds threads waited for [`MEMORY`] and held it, summed, since the
/// last report.
static WAITED: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);

/// [`MEMORY`] taken, timed.
struct Taken(std::sync::MutexGuard<'static, Option<Memory>>, std::time::Instant);

fn take() -> Taken {
    let asked = std::time::Instant::now();
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    WAITED.fetch_add(asked.elapsed().as_nanos() as u64, Relaxed);
    Taken(guard, std::time::Instant::now())
}

impl Drop for Taken {
    fn drop(&mut self) {
        HELD.fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}

impl std::ops::Deref for Taken {
    type Target = Option<Memory>;
    fn deref(&self) -> &Option<Memory> {
        &self.0
    }
}

impl std::ops::DerefMut for Taken {
    fn deref_mut(&mut self) -> &mut Option<Memory> {
        &mut self.0
    }
}

/// Timings for the "title memory by address" line, taken (swapped to 0) when
/// it is written: calls of [`ready`] and the nanoseconds in them; the calls
/// that found [`MEMORY`] locked and the nanoseconds they waited for it (the
/// clock is read for the wait only when the lock is not free at once); the
/// arenas tried ([`Memory::another`] past its once-a-frame refusal) and their
/// nanoseconds; the deferred [`Memory::land`] calls at submissions, with
/// their own wait for the lock, and their nanoseconds; the
/// [`Memory::bring_up`] calls (refreshes of every copy recorded into a list)
/// and their nanoseconds.
mod timing {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) static READY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static WAIT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static ANOTHER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static LAND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static BRING_UP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// [`super::follow`]'s work at submissions.
    pub(super) static FOLLOW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// Counts a call into `what` and its nanoseconds when it is dropped.
    pub(super) struct Timed(&'static [AtomicU64; 2], std::time::Instant);

    impl Timed {
        pub(super) fn new(what: &'static [AtomicU64; 2]) -> Timed {
            Timed(what, std::time::Instant::now())
        }
    }

    impl Drop for Timed {
        fn drop(&mut self) {
            self.0[0].fetch_add(1, Relaxed);
            self.0[1].fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    /// `(calls, nanoseconds)` of `what` since it was last taken.
    pub(super) fn take(what: &[AtomicU64; 2]) -> (u64, u64) {
        (what[0].swap(0, Relaxed), what[1].swap(0, Relaxed))
    }
}

/// [`MEMORY`], locked; the wait counted in [`timing::WAIT`] when it was not
/// free at once.
fn lock_memory() -> std::sync::MutexGuard<'static, Option<Memory>> {
    match MEMORY.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _waited = timing::Timed::new(&timing::WAIT);
            MEMORY.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
    /// The slot a program of a structure's size stores into ([`asks_size`]),
    /// to be noted with [`note_stored`] once its dispatch is recorded; `None`
    /// for any other program or with `VICTORY_COPY_STORED=0`.
    pub(crate) size_slot: Option<u64>,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let bytes = u64::from(MEMORY_PAGES) * 8;
        // Zeroed, and watched for writes as the title's memory is.
        let entries = crate::upload::reserve(bytes as usize)?;
        let directory = crate::shadow::by_address(entries as u64, bytes, false)?;
        // Ours alone to write ([`fill`]): its writes are told, not asked for.
        crate::watch::own(entries, bytes as usize);
        crate::host::name(&directory.buffer, || "title memory by address: directory".into());
        let (faults, data) = host.shared_buffer(u64::from(MEMORY_FAULTS) * 4)?;
        crate::host::name(&faults, || "title memory by address: faults".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, MEMORY_FAULTS as usize * 4) };
        // SAFETY: a live buffer.
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        let built_bytes = BUILT_AREAS * MEMORY_FAULTS as usize * 4;
        let (built, built_data) = host.shared_buffer(built_bytes as u64)?;
        crate::host::name(&built, || "title memory by address: faults of dispatches that build".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(built_data, 0, built_bytes) };
        // SAFETY: a live buffer.
        let built_gpu = unsafe { built.GetGPUVirtualAddress() };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: (entries as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            built_faults: (built, built_data.cast::<u32>(), built_gpu),
            copies: Vec::new(),
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: HashMap::new(),
            order: Vec::new(),
            sweep: 0,
            windows: 0,
            packed: HashMap::new(),
            packed_order: Vec::new(),
            packed_sweep: 0,
            free: Vec::new(),
            open: Default::default(),
            fault_held: Faults::default(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            stats: Stats::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
            #[cfg(feature = "diagnostics")]
            trace: Default::default(),
        })
    }

    /// The directory's entry of `page`.
    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the directory.
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    /// The place in `copies` of the copy that holds `page`, if one does.
    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        // SAFETY: an entry of the directory.
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    /// What of [`Memory::possible`] needs no look at the title's memory: above
    /// 4 GiB, in the directory and not turned down this frame. (Ported from
    /// our tree, 2026-11-30, for [`wanted_of`].)
    fn plausible(&self, page: u64) -> bool {
        // Not the last entry: addresses past the directory read it, and it
        // stays empty.
        page >= 0x1_0000 && page < u64::from(MEMORY_PAGES) - 1 && !self.refused.contains(&page)
    }

    /// Whether `page` can be given a place: in the directory, not turned down
    /// this frame, and the title's GPU memory. (A shader's pointer, or a
    /// constant taken for an address, may be anything.)
    fn possible(&mut self, page: u64) -> bool {
        if !self.plausible(page) {
            return false;
        }
        let at = (page * PAGE) as usize;
        let ours = crate::texture::committed(at as *const u8, PAGE as usize)
            && crate::watch::writes(at, at + PAGE as usize, true).is_some();
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    /// Whether a page the builders noted is the title's, for the count of
    /// what they missed: one with a copy by now is, without asking; of the
    /// rest, while `looks` last, as [`Memory::possible`] says (a walk of the
    /// write watch over 64 KiB, under the lock); past them, only whether the
    /// memory is committed. The notes are up to 64 areas of 4,095 a frame, and
    /// upstream bounded its asking by what a frame takes; so is this, at twice
    /// that (as [`wanted_of`]). Ported from our tree (2026-11-30), where every
    /// page noted was asked about.
    fn the_titles(&mut self, page: u64, looks: &mut usize) -> bool {
        if !self.plausible(page) {
            return false;
        }
        if self.copy_of(page).is_some() {
            return true;
        }
        if *looks > 0 {
            *looks -= 1;
            return self.possible(page);
        }
        crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
    }

    /// Gives a copy a number, if one is left.
    fn number(&mut self, shadow: Arc<Shadow>) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        if self.copies.len() >= COPIES as usize {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(COPIES, "title memory by address: no number left for another copy; its pages read zeros"));
            return None;
        }
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        self.copies.push(shadow);
        let n = self.copies.len() - 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    /// Gives `page` a place, if it has none and the memory is the title's;
    /// whether it has one then.
    fn map(&mut self, page: u64) -> bool {
        if self.copy_of(page).is_some() {
            // Named by an argument now (take_faults asks only for pages
            // without a copy): if it was taken for a fault it is held for
            // more than that from here on, and [`Memory::retire_faults`]
            // never lets it go with what the builder stored in it. Ported
            // from our tree's `named` (2026-11-30).
            self.fault_held.forgot(page);
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return false;
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            let Some(n) = self.number(shadow.clone()) else {
                return false;
            };
            // Every page the copy holds whole, not only the one asked for.
            // shortcut: a page of a title buffer inside this one that has a
            // copy of its own is given this copy too.
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    let entry = self.entry(at / PAGE);
                    // SAFETY: an entry of the directory.
                    if unsafe { entry.read() } == 0 {
                        close(entry, n, at - first);
                    }
                    at += PAGE;
                }
            }
            // SAFETY: as above.
            if unsafe { self.entry(page).read() } == 0 {
                close(self.entry(page), n, start - shadow.span().0);
            }
            return true;
        }
        // Small title buffers in it: what the builder stores in them comes
        // back, so title memory itself.
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            if let Some(shadow) = crate::shadow::by_address(start, PAGE, false)
                && let Some(n) = self.number(shadow)
            {
                self.windows += 1;
                fill(self.entry(page), n, 0);
                return true;
            }
            return false;
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, "title memory by address: no more pages are taken; others read zeros"));
            return false;
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        true
    }

    /// Another arena's pages.
    ///
    /// After one that could not be made, no other is tried before
    /// the next frame. `ready` asks for one at every dispatch of the builder
    /// while the spares are low (thousands a frame); once the reservation
    /// failed every ask searched the address range again under this lock,
    /// and frames took 30 s until the title's watchdog ended the run (RTX
    /// 4090, 11-27: 19 arenas for minutes, the recording threads 70 % in
    /// the kernel under `upload::reserve`). A reservation whose copy could
    /// not be made is given back, not left behind.
    fn another(&mut self) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static FAILED: AtomicU64 = AtomicU64::new(u64::MAX);
        static WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        let frame = crate::frame::current();
        if FAILED.load(Relaxed) == frame {
            return false;
        }
        let _timed = timing::Timed::new(&timing::ANOTHER);
        let arenas = self.arenas.len();
        let failed = |why: usize| {
            FAILED.store(frame, Relaxed);
            let n = WHY[why].fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    arenas,
                    times = n,
                    "title memory by address: no other arena ({}); none tried again this frame",
                    ["the address range has no room for one", "its copy could not be made"][why]
                );
            }
        };
        let Some(at) = crate::upload::reserve(ARENA as usize) else {
            failed(0);
            return false;
        };
        // Written here alone ([`Memory::bring`], [`Memory::take`]), and every
        // write told: the kernel is not asked about 64 MiB for each list
        // that brings the arenas up to date.
        crate::watch::own(at, ARENA as usize);
        // With `arena_own`, the arena is its copy's CPU side: one copy of it
        // in the PC's memory, not two.
        let Some(n) = crate::shadow::by_address(at as u64, ARENA, arena_own()).and_then(|s| self.number(s)) else {
            failed(1);
            crate::watch::disown(at);
            // SAFETY: the reservation just made, which nothing else knows of.
            unsafe {
                windows_sys::Win32::System::Memory::VirtualFree(at as *mut _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE)
            };
            return false;
        };
        self.arenas.push((n, at));
        // The lowest first.
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    /// `page` is held at `at` in the arena that is `copy`.
    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false });
        self.order.push(page);
        fill(self.entry(page), copy, at as u64 - self.copies[copy].span().0);
    }

    /// Give `page`'s arena place back and clear its directory entry.
    fn release(&mut self, page: u64) {
        self.fault_held.forgot(page);
        let Some(held) = self.pages.remove(&page) else { return };
        self.free.push((held.copy, held.at));
        // SAFETY: an entry of the directory, under the mutex.
        unsafe { self.entry(page).write_volatile(0) };
        // The directory is owned (`watch::own`): a write not told is not
        // found, and the card's copy would still name the place given back
        // after another page took it ([`Memory::retire_faults`] comes here
        // without [`Memory::gone`]'s telling). Ported from our tree
        // (2026-11-30), where every directory write was told.
        crate::watch::owner_wrote(self.entry(page) as usize, 8);
    }

    /// The packed structure at `address` is gone: the pages it alone had are
    /// given back.
    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            let Some(held) = self.pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            if held.owners == 0 && held.theirs {
                self.release(page);
                crate::watch::owner_wrote(self.entry(page) as usize, 8);
            }
        }
        self.stats.gone += 1;
    }

    /// Faulted pages the builder may still store to stay: those of a packed
    /// structure, and ones taken or looked at in the last [`YOUNG`] frames.
    /// The rest go back oldest first until the budget is met, with `room`
    /// more for the title's pages the budget turned down ([`fault_cap`]).
    fn retire_faults(&mut self, room: usize) {
        let frame = self.frame;
        let pages = &self.pages;
        let gone = self.fault_held.retire(fault_limit().saturating_sub(room), |page| {
            pages.get(&page).is_some_and(|held| {
                held.owners != 0
                    || held.theirs
                    || held.born.saturating_add(YOUNG) >= frame
                    || held.looked.saturating_add(YOUNG) >= frame
            })
        });
        self.stats.retired += gone.len() as u64;
        for page in gone {
            self.release(page);
        }
    }

    /// The packed structure at `address` gave way to another one at the same
    /// address ([`Memory::land`]): as [`Memory::gone`], but its pages stay
    /// where they are, and the new structure takes them as they are.
    ///
    /// Given back and placed again, they would go to other places in the
    /// arenas (the free list hands them out last-in first), while the
    /// submission that lands the new structure has asked the write watch
    /// already: the card's directory would still name the old places when
    /// the builder unpacks the new structure there, and its packed bytes
    /// would go up to the new places, where nothing unpacks them again. Rays
    /// then walk packed bytes as nodes until their iteration limit: frames
    /// of seconds, for as long as such a structure stays in the scene (seen
    /// when streaming in fast, where new structures often reuse the
    /// addresses of ones streamed out).
    fn replaced(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            if let Some(held) = self.pages.get_mut(&page) {
                held.owners = held.owners.saturating_sub(1);
            }
        }
        self.stats.gone += 1;
    }

    /// Whether the packed structure at `address` is still in title memory.
    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    /// Looks at some of the pages and packed structures again.
    fn look_again(&mut self) {
        for _ in 0..self.order.len().div_ceil(SWEEP) {
            self.sweep = (self.sweep + 1) % self.order.len();
            let page = self.order[self.sweep];
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            } else {
                self.order.swap_remove(self.sweep);
                if self.order.is_empty() {
                    break;
                }
            }
        }
        for _ in 0..self.packed_order.len().div_ceil(SWEEP) {
            self.packed_sweep = (self.packed_sweep + 1) % self.packed_order.len();
            let address = self.packed_order[self.packed_sweep];
            if !self.packed.contains_key(&address) {
                self.packed_order.swap_remove(self.packed_sweep);
                if self.packed_order.is_empty() {
                    break;
                }
            } else if !self.there(address) {
                self.gone(address);
            }
        }
    }

    /// A dispatch of the builder was given `address` to write: if it is in a
    /// title buffer's copy, stores by address reach that from here on.
    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        // (Its pages hold what the CPU writes beside the builder's scratch.)
        self.copies[n].keep_stores();
        let (first, len) = self.copies[n].span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if self.copy_of(page) == Some(n) {
                fill(self.entry(page), n, page * PAGE - first);
            }
        }
    }

    /// [`Memory::map`] of the pages of `[address, address + len)`, up to the
    /// first that is not the title's, and what the title wrote there since
    /// they were taken goes into the arenas.
    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.bring(first, end);
    }

    /// Takes the pages `[first, end)` that are in arenas from title memory
    /// where it wrote them.
    fn bring(&mut self, first: u64, end: u64) {
        // Once a frame: the builder names the same pages list after list.
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        // Not while a submission asks the write watch (seconds a frame in
        // longer play runs): every recording thread waits on the mutex. The
        // pages keep what they last took and a later draw looks again. A page
        // never taken waits.
        let never = (first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame && h.taken == 0));
        if !never && no_wait() && crate::watch::would_wait((first * PAGE) as usize, (end * PAGE) as usize, true) {
            self.stats.put_off += 1;
            return;
        }
        let started = std::time::Instant::now();
        let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
        self.stats.asked += started.elapsed().as_micros() as u64;
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            let shadow = &self.copies[held.copy];
            let base = held.at - shadow.span().0 as usize;
            // The arena is the copy's CPU side: the dwords that changed are
            // noted for the card as they go in, and nothing is told to the
            // write watch (no refresh asks it about the arena).
            let own = shadow.own();
            let mut title = [0u8; PIECE];
            // The pieces that took something: from the first to past the last.
            let mut wrote = (usize::MAX, 0);
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                let changed = if own && !never {
                    shadow.put_own(base + piece, &title) / 4
                } else {
                    // SAFETY: a page of an arena of ours, under the mutex.
                    let ours = unsafe { std::slice::from_raw_parts_mut((held.at + piece) as *mut u8, PIECE) };
                    // (The first time whole, and sent whole below.)
                    merge(&title, ours, never)
                };
                if changed != 0 {
                    wrote = (wrote.0.min(piece), piece + PIECE);
                }
                self.stats.changed += changed as u64 * 4;
            }
            if !own && wrote.0 < wrote.1 {
                crate::watch::owner_wrote(held.at + wrote.0, wrote.1 - wrote.0);
            }
            if never {
                shadow.resend(base, base + PAGE as usize);
            }
        }
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    /// The bytes of a packed structure title memory has at `address` by now,
    /// and its first two dwords.
    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    /// At the submission of a list whose builder dispatch was given `address`
    /// outside buffers, in the order of its copies: what title memory has
    /// there now goes up. When the dispatch is recorded it may not be there
    /// yet: the title's queue waits for its streaming. (Nothing is asked of
    /// the write watch here: the submission's asking stands.)
    fn land(&mut self, address: u64) {
        let page = address / PAGE;
        if !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize) {
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            // Anything else: what came since its page was first taken.
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false);
                }
            }
            return;
        };
        if let Some(known) = self.packed.get_mut(&address) {
            let soon = known.frame + AGAIN >= self.frame;
            known.frame = self.frame;
            if known.header == header && soon {
                return;
            }
            if known.header != header {
                self.replaced(address);
            }
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            self.packed.insert(address, Packed { frame: self.frame, len, header });
            self.packed_order.push(address);
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                }
            }
            self.stats.packed_bytes += len;
        }
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            self.take(page, from as usize, to as usize, true);
        }
        self.stats.packed += 1;
    }

    /// A place in an arena for a page of committed title memory, at a
    /// submission: only one there is already (the list brings up the arenas
    /// it knew when it was recorded).
    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        self.take(page, 0, PAGE as usize, true);
        true
    }

    /// Bytes `from..to` of `page` from title memory into its arena's page, at
    /// a submission; `whole`: sent whether they differ from those last taken
    /// or not.
    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool) {
        let Some(held) = self.pages.get(&page) else { return };
        let shadow = &self.copies[held.copy];
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut at = from;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), (page as usize * PAGE as usize + at) as *const u8, n, false);
            if shadow.own() {
                // The arena is the copy's CPU side: the dwords that differ go
                // in and are noted for the card ([`Memory::bring`]).
                shadow.put_own(base + at, &title[..n]);
            } else {
                // SAFETY: a page of an arena of ours, under the mutex.
                let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
                if *ours != title[..n] {
                    ours.copy_from_slice(&title[..n]);
                    crate::watch::owner_wrote(held.at + at, n);
                }
            }
            at += n;
        }
        if whole {
            shadow.resend(base + from, base + to);
        }
    }

    /// `VICTORY_BVH_MISSES`: the pages of the title's the program of `area`
    /// found empty (an `m` line), and of the first of them what title memory
    /// holds (`p` lines: where 64-byte nodes begin with a structure's header,
    /// how much of the page is zeros, its first words).
    fn said_lost(&self, area: usize, lost: &[u64]) {
        if lost.is_empty() {
            return;
        }
        misses::lost(self.frame, area, lost);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        for &page in lost.iter().take(3) {
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 400 {
                break;
            }
            let mut held = vec![0u8; PAGE as usize];
            crate::host::copy_mapped(held.as_mut_ptr(), (page * PAGE) as *const u8, PAGE as usize, false);
            let dword = |at: usize| u32::from_le_bytes([held[at], held[at + 1], held[at + 2], held[at + 3]]);
            let headers: Vec<String> = (0..PAGE as usize)
                .step_by(256)
                .filter(|&at| dword(at) & 0xFFFF == 6 && dword(at) >> 16 & 0x7E00 == 0 && dword(at + 4) != 0)
                .take(4)
                .map(|at| format!("+{at:#x}: {:08x} {:08x}", dword(at), dword(at + 4)))
                .collect();
            let zeros = held.chunks_exact(4).filter(|w| *w == [0, 0, 0, 0]).count() * 4 * 100 / PAGE as usize;
            misses::say(format!(
                "p {} {area} {:x} zeros {zeros}% first {:08x} {:08x} {:08x} {:08x} headers {}",
                self.frame,
                page,
                dword(0),
                dword(4),
                dword(8),
                dword(12),
                if headers.is_empty() { "-".to_owned() } else { headers.join(", ") }
            ));
        }
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        // SAFETY: the walkers' area is the faults' mapping.
        unsafe { take_area(self.faults.1, &mut pages) };
        // The builder programs' areas in use: the first (dispatches that
        // build or store with no program's name), and one for each so far.
        let mut built = Vec::new();
        // Walks of the write watch spent on telling the title's pages from
        // other numbers, this frame ([`Memory::the_titles`]).
        let mut looks = 2 * fault_cap().0;
        for area in 0..areas::used() {
            let before = built.len();
            // SAFETY: area `area` of the builders' mapping ([`BUILT_AREAS`]).
            unsafe { take_area(self.built_faults.1.add(area * MEMORY_FAULTS as usize), &mut built) };
            if misses::logged() && built.len() > before {
                let mut lost: Vec<u64> = built[before..].to_vec();
                lost.sort_unstable();
                lost.dedup();
                lost.retain(|&page| self.the_titles(page, &mut looks));
                self.said_lost(area, &lost);
            }
        }
        // What the dispatches that build or store found empty, of the
        // title's own memory: counted, said, and taken like the rest. (A note
        // is of the moment the dispatch ran: a page that has a copy by now
        // was missed all the same.)
        built.sort_unstable();
        built.dedup();
        let lost = built.iter().filter(|&&page| self.the_titles(page, &mut looks)).count() as u64;
        if lost > 0 {
            self.stats.built_lost += lost;
            self.stats.built_frames += 1;
            self.stats.built_most = self.stats.built_most.max(lost);
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if said < 30 || said.is_multiple_of(200) {
                let some: Vec<String> = built.iter().step_by(built.len().div_ceil(8).max(1)).map(|&p| format!("{:#x}", p * PAGE)).collect();
                tracing::warn!(
                    frame = self.frame,
                    pages = lost,
                    noted = built.len(),
                    ?some,
                    "title memory by address: dispatches that build or store touched pages of the title's that had no copy: what they read there was 0 and what they stored there is lost (a structure built once stays wrong)"
                );
            }
        }
        pages.extend(built);
        if pages.is_empty() {
            return;
        }
        pages.sort_unstable();
        pages.dedup();
        let (a_frame, room) = fault_cap();
        // Taken, and those the budget turned down.
        let (mut made, mut rest) = (0, Vec::new());
        let limit = if fault_recycle() { fault_limit() } else { FAULTS_ALL };
        for &page in &pages {
            if made < a_frame && self.copy_of(page).is_none() {
                if self.fault_held.len() >= limit {
                    rest.push(page);
                } else if self.map(page) {
                    made += 1;
                    if self.pages.contains_key(&page) {
                        self.fault_held.add(page);
                    }
                }
            }
            // A page may be faulted again before what it holds is on the
            // card. What the title wrote since it was taken goes up here.
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            }
        }
        if fault_recycle() {
            // Room for the title's pages turned down: they are taken when
            // they are noted again, next frame.
            let wanted = if room && !rest.is_empty() {
                wanted_of(&rest, a_frame, |page| self.plausible(page).then(|| self.possible(page)))
            } else {
                0
            };
            self.stats.turned += wanted as u64;
            self.retire_faults(wanted);
        }
        self.stats.taken += made as u64;
        self.stats.faults += pages.len() as u64;
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if said < 40 || said.is_multiple_of(100) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            tracing::warn!(
                frame = self.frame,
                pages = pages.len(),
                made,
                held = self.pages.len(),
                ?some,
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
            );
        }
    }

    /// The structures named in a list's upload memory around `address`
    /// (instances of a top-level build: a structure's address is their last
    /// 8 bytes): the first page of each.
    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        // SAFETY: the block is handed out and stays mapped; the title wrote
        // it before it recorded the dispatch.
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
            }
        }
    }

    /// A small title buffer whose results come back, if its pages are
    /// windows of title memory itself (or a copy of the buffer's own).
    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copies[k].refresh(list, at, n);
                self.copies[k].shader_writes(list, at, n, 1);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    /// Every copy is brought up to date when `list` is submitted, after what
    /// it deferred so far (once until a copy of the title's intervenes).
    fn bring_up(&self, list: &HostList) {
        let _timed = timing::Timed::new(&timing::BRING_UP);
        let (start, len) = self.directory.1.span();
        self.directory.1.refresh(list, start, len);
        for shadow in &self.copies {
            let (start, len) = shadow.span();
            shadow.refresh(list, start, len);
        }
    }

    /// Every ten seconds or so, what was used.
    fn report(&mut self) {
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        let (on_card, spilled, most) = crate::shadow::arena_bytes();
        let ms = |(_, nanos): (u64, u64)| nanos as f64 / 1e6 / frames;
        let calls = |(calls, _): (u64, u64)| calls as f64 / frames;
        let (ready, wait, another, land, bring_up, follow) = (
            timing::take(&timing::READY),
            timing::take(&timing::WAIT),
            timing::take(&timing::ANOTHER),
            timing::take(&timing::LAND),
            timing::take(&timing::BRING_UP),
            timing::take(&timing::FOLLOW),
        );
        tracing::info!(
            "title memory by address: {} pages ({} MB) in {} arenas ({} MB on the card of at most {}, {} MB in shared memory), {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms ({:.2} ms asking the write watch), {:.1} looks put off; the mutex held {:.2} ms and waited for {:.2} ms over all threads; {} windows; since the last line {} KB of packed structures came and {} of them went, \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; \
             pages taken for faults: {:.1} a frame of at most {} (VICTORY_BVH_FAULTS), {} held of at most {} (VICTORY_RT_FAULT_MB), \
             since the last line {} of the title's turned down at the budget and {} let go; \
             dispatches that build or store found {} pages of the title's empty since the last line (in {} frames, {} in the worst; {} note areas in use); \
             programs followed past their arguments (VICTORY_BVH_FOLLOW): {} dispatches, {} pages came, {:.2} ms a frame when recorded, {:.3} ms at submissions ({:.1}); \
             structures the instances named: {} on the card, {} without a copy and packed in title memory, {} a header not packed, {} nothing there, {} something else, {} on the card only as taken for a fault; \
             timings per frame: {:.3} ms in ready over {:.0} calls, of it {:.3} ms waiting for the lock ({:.1} waits), \
             {:.3} ms making arenas ({:.2} tried), {:.3} ms in bring-ups ({:.1}), {:.3} ms landing at submissions ({:.0})",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            on_card >> 20,
            most >> 20,
            spilled >> 20,
            self.copies.len(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            s.asked as f64 / 1000.0 / frames,
            s.put_off as f64 / frames,
            HELD.swap(0, Relaxed) as f64 / 1e6 / frames,
            WAITED.swap(0, Relaxed) as f64 / 1e6 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.fault_held.len(),
            s.taken as f64 / frames,
            fault_cap().0,
            self.fault_held.len(),
            if fault_recycle() { fault_limit() } else { FAULTS_ALL },
            s.turned,
            s.retired,
            s.built_lost,
            s.built_frames,
            s.built_most,
            areas::used(),
            s.followed[0],
            s.followed[1],
            s.followed[2] as f64 / 1000.0 / frames,
            ms(follow),
            calls(follow),
            s.instances[0],
            s.instances[1],
            s.instances[2],
            s.instances[3],
            s.instances[4],
            s.instances[5],
            ms(ready),
            calls(ready),
            ms(wait),
            calls(wait),
            ms(another),
            calls(another),
            ms(bring_up),
            calls(bring_up),
            ms(land),
            calls(land)
        );
        self.stats.from = Some((now, self.frame));
    }
}

/// Whether the builder's programs `LoadInstances` and `LeafRehydration` are
/// followed past their arguments ([`follow`]); `VICTORY_BVH_FOLLOW=0`: they
/// are not, as upstream had it. On by default: ported from our tree
/// (2026-11-30), where it mended the light that went out (stale instances)
/// and 1,778 missed pages of vertices in the first room, for 1.0 ms a frame.
fn followed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| followed_of(std::env::var_os("VICTORY_BVH_FOLLOW").as_deref()))
}

/// [`followed`] for what the switch says.
fn followed_of(set: Option<&std::ffi::OsStr>) -> bool {
    set.is_none_or(|v| v != "0")
}

/// A list with this key ([`HostList::used`]) asks the builder for sizes.
const SIZES: usize = usize::MAX - (9 << 33);

/// Whether a submission that asks for the sizes of structures is waited for,
/// and landed, before the title goes on (`VICTORY_BVH_SIZES_WAIT=1`; off).
///
/// Off: it does not help. In run light-15, with it, 33 of 154 copies had the
/// slot's old size still (all of them recorded one frame after the size was
/// asked for) against 53 of 230 in light-11, 48 of 275 dynamic structures
/// were good, and the title asks in every frame, so every frame waits (109 ms
/// against 90). The title reads the slot before our submission of the asking
/// list is through, or reads it for another purpose; not known.
///
/// The title asks for a new structure's compacted size (a program of one
/// thread stores it into a small buffer), reads it a frame or two later
/// without looking whether it is there, takes memory of that size and copies
/// the structure into it. With submissions that land up to two frames late it
/// read what the slot held before, some other structure's size, and the copy
/// wrote over its neighbours: of 230 such copies of run light-11, 99 were
/// asked for two frames earlier and landed in that frame, none of those with
/// the right size.
fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_NO_WAIT").is_some_and(|v| v == "1"))
}

fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a dispatch of the builder is its program of a structure's size:
/// one thread, the structure's address and what to store (1: the compacted
/// size) as constants, a small title buffer to store into.
fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1..=3, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

/// The 4 KiB pages the builder's programs of a size store in
/// (`VICTORY_BVH_SIZE_COPY=1`, `crate::host::place::late_size_copy`).
static SIZE_PAGES: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());

fn size_page(at: u64) {
    SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner()).insert(at / 4096);
}

/// Whether `[at, at + len)` lies in pages the builder's programs of a size
/// store in.
pub(crate) fn in_size_pages(at: u64, len: u64) -> bool {
    let pages = SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    len > 0 && (at / 4096..=(at + len - 1) / 4096).all(|p| pages.contains(&p))
}

/// The key ([`HostList::first_use`]) of a slot of 8 bytes that a program of
/// a structure's size of the list stored into ([`asks_size`]: its first
/// written view is the slot itself, `w=d8b732300`, `d8b732308`, ... in run
/// port_d's miss log). shortcut: the slot's address in 8-byte units is cut
/// to 33 bits, so slots 64 GiB apart share a key.
fn stored_key(slot: u64) -> usize {
    usize::MAX - (10 << 33) - ((slot >> 3) & 0x1_FFFF_FFFF) as usize
}

/// Whether a program of a structure's size of `list` stored into every slot
/// of 8 bytes of `[at, at + len)` so far (`VICTORY_COPY_STORED`,
/// `crate::host::HostList::place_read`). Ported from our tree (2026-11-30)
/// with this rule added: upstream's answer of the size
/// (`VICTORY_BVH_SIZE_ANSWER`) keeps the slot in title memory at the
/// maximum, and a slot the list did not store into may hold an older
/// structure's size on the card.
pub(crate) fn stored_here(list: &HostList, at: u64, len: u64) -> bool {
    len > 0 && (at..at + len).step_by(8).all(|slot| list.used(stored_key(slot)))
}

/// Notes that a program of a structure's size of `list` stores into `slot`
/// ([`Ready::size_slot`]), once its dispatch is recorded in the list. Not
/// earlier, in [`ready`]: a mark for a dispatch that is then dropped (no
/// view heap room, a root view that cannot be bound) would let
/// [`stored_here`] read back the card's older bytes of the slot over the
/// answer's maximum (found in review of the port, 2026-11-30).
pub(crate) fn note_stored(list: &HostList, slot: u64) {
    list.first_use(stored_key(slot));
}

/// Whether one of `lists` asks for sizes.
pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

mod follow;
pub(crate) use follow::program as builder_program;

/// The copy that holds `[address, address + len)` for the shaders that find
/// memory by address, and the offset of `address` in it: if the range lies
/// in one page and that page is no arena's (a window of title memory around
/// a small buffer, or a title buffer's own copy: what shaders store there
/// comes back to title memory, [`Memory::small`]). For
/// `crate::host::HostList::place_read`; ported from our tree (2026-11-30).
/// The directory's second dword of a page is still the page's byte offset in
/// its copy ([`fill`]; 0 for a window, which begins at its page).
pub(crate) fn window_at(address: u64, len: u64) -> Option<(Arc<Shadow>, u64)> {
    let guard = take();
    let m = guard.as_ref()?;
    let page = address / PAGE;
    if len == 0 || (address + len - 1) / PAGE != page || m.pages.contains_key(&page) {
        return None;
    }
    let shadow = m.copies.get(m.copy_of(page)?)?.clone();
    // SAFETY: an entry of the directory, under the mutex.
    let offset = u64::from(unsafe { m.entry(page).add(1).read_volatile() });
    let at = offset + address % PAGE;
    (at + len <= shadow.span().1).then_some((shadow, at))
}

/// `VICTORY_BVH_MISSES`: a buffer copy of the title's that reads or writes
/// memory shaders may reach by address (`c <frame> <to> <from> <len> <how>`;
/// `placed`: done on the card at its place in the list, `read`: on the CPU
/// at submission and read back from the card when the list has run
/// (`crate::host::HostList::place_read`), `late`: done when the list has run,
/// out of title memory (`VICTORY_BVH_SIZE_COPY=1`,
/// `crate::host::place::late_size_copy`), `cpu`: on the CPU at submission
/// alone; then ` answered` where a slot of the source holds an answer of
/// `VICTORY_BVH_SIZE_ANSWER`). Ported from our tree (2026-11-30), where these lines found the
/// sizes the title was handed from the slots' last use; `late` is upstream's
/// way, new here.
pub(crate) fn said_copy(to: usize, from: usize, len: usize, placed: bool, read: bool, late: bool) {
    const FIRST: usize = 1 << 32;
    if (to < FIRST && from < FIRST) || !misses::logged() {
        return;
    }
    // (New here: whether the source holds an answer of the size, so that a
    // run tells the copies the answer covered from those it did not.)
    let answered = if crate::dxr::answered(from as u64, len as u64) { " answered" } else { "" };
    misses::say(format!("c {} {to:x} {from:x} {len:x} {}{answered}", crate::frame::current(), copy_how(placed, read, late)));
}

/// The last field of a [`said_copy`] line.
fn copy_how(placed: bool, read: bool, late: bool) -> &'static str {
    match (placed, read, late) {
        (true, ..) => "placed",
        (false, true, _) => "read",
        (false, false, true) => "late",
        (false, false, false) => "cpu",
    }
}

/// What the dispatches that build or store by address find empty, kept apart
/// by program: each builder program notes its misses in a note area of its
/// own of [`Memory::built_faults`] (a place of an area holds one page
/// number; with one area for all of them and the walkers', pages the
/// builder missed were never taken). Ported from our tree (2026-11-30), where
/// it lived in the miss log's module.
mod areas {
    use std::sync::Mutex;

    /// The programs in the order they came: program `n` notes what it misses
    /// in area `n + 1` (those past the areas in the last one).
    static PROGRAMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Most programs registered: one area each, the last area for the rest.
    /// Every dispatch that builds or stores by address comes here (the
    /// title's own storing shaders too, thousands a frame, under the memory's
    /// lock), so the list stops growing when the areas run out.
    const NAMED: usize = super::BUILT_AREAS - 2;

    /// The note areas in use: the first, one for each program so far, and
    /// the last once the areas have run out.
    pub(super) fn used() -> usize {
        let n = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).len();
        if n >= NAMED { super::BUILT_AREAS } else { n + 1 }
    }

    /// The note area of the program `name` (area 0: no name).
    pub(super) fn of(name: &str) -> usize {
        if name.is_empty() {
            return 0;
        }
        of_in(&mut PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()), name)
    }

    /// [`of`] with the list of programs given.
    pub(super) fn of_in(programs: &mut Vec<String>, name: &str) -> usize {
        let n = match programs.iter().position(|p| p == name) {
            Some(n) => n,
            None if programs.len() >= NAMED => return super::BUILT_AREAS - 1,
            None => {
                programs.push(name.to_owned());
                programs.len() - 1
            }
        };
        area_of(n)
    }

    /// The area of the `n`th program: one each, the last for all past them.
    pub(super) fn area_of(n: usize) -> usize {
        (n + 1).min(super::BUILT_AREAS - 1)
    }

    /// The program whose area `area` is, if it is one program's alone.
    pub(super) fn name(area: usize) -> Option<String> {
        let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        area.checked_sub(1).filter(|_| area < super::BUILT_AREAS - 1).and_then(|n| programs.get(n).cloned())
    }
}

/// `VICTORY_BVH_MISSES=<file>` (off unless given; any build): every dispatch
/// that builds or stores by address with what it names (`d <frame>
/// <program> t=<threads> a=<root views> w=<those written> c=<root
/// constants>`, once a frame for the same line), every page of the title's a
/// program found empty (`m <frame> <program> <pages>`, as the notes are read:
/// a frame or two after the dispatch), what title memory holds on the first
/// of them (`p` lines), and the first structures instances name that the
/// card does not hold as built (`i` lines, [`follow`]). To see which
/// argument the missed pages lie beside (scripts of ours that read the log,
/// not in this repository), and so what [`ready`] has to make
/// ready more of. Ported from our tree (2026-11-30), where it found the
/// stale instances and the leaves unpacked without their vertices. Its `c`
/// lines are the title's buffer copies ([`said_copy`]).
mod misses {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    struct Log {
        file: std::io::BufWriter<std::fs::File>,
        frame: u64,
        said: std::collections::HashSet<u64>,
    }

    /// Whether the log is written.
    pub(super) fn logged() -> bool {
        log().is_some()
    }

    fn log() -> Option<&'static Mutex<Log>> {
        static LOG: OnceLock<Option<Mutex<Log>>> = OnceLock::new();
        LOG.get_or_init(|| {
            let path = std::env::var_os("VICTORY_BVH_MISSES").filter(|p| !p.is_empty())?;
            let file = std::fs::File::create(&path)
                .inspect_err(|e| tracing::warn!(error = %e, "VICTORY_BVH_MISSES: the file could not be made"))
                .ok()?;
            tracing::info!("VICTORY_BVH_MISSES: the builder's dispatches and the pages they miss are written down");
            Some(Mutex::new(Log { file: std::io::BufWriter::new(file), frame: u64::MAX, said: Default::default() }))
        })
        .as_ref()
    }

    /// A name with no blanks in it, for a field of a line.
    fn word(name: &str) -> String {
        name.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect()
    }

    /// The `d` line of a dispatch that builds or stores.
    pub(super) fn dispatch(frame: u64, name: &str, addresses: &[u64], written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) {
        let Some(log) = log() else { return };
        let line = dispatch_line(name, addresses, written, constants, threads);
        let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
        if log.frame != frame {
            log.frame = frame;
            log.said.clear();
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            line.hash(&mut h);
            h.finish()
        };
        if log.said.insert(key) {
            let _ = writeln!(log.file, "d {frame} {line}");
        }
    }

    /// What a `d` line says after its frame.
    pub(super) fn dispatch_line(name: &str, addresses: &[u64], written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> String {
        let hex = |all: &[u64]| all.iter().map(|a| format!("{a:x}")).collect::<Vec<_>>().join(",");
        let constants = constants.iter().map(|c| format!("{c:x}")).collect::<Vec<_>>().join(",");
        let [x, y, z] = threads.unwrap_or_default();
        format!("{} t={x}x{y}x{z} a={} w={} c={constants}", word(name), hex(addresses), hex(written))
    }

    /// A line of its own in the log.
    pub(super) fn say(line: String) {
        let Some(log) = log() else { return };
        let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(log.file, "{line}");
    }

    /// The pages of the title's that the program of `area` found empty.
    pub(super) fn lost(frame: u64, area: usize, pages: &[u64]) {
        let Some(log) = log() else { return };
        let program = super::areas::name(area).map_or_else(|| "-".to_owned(), |n| word(&n));
        let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
        let pages = pages.iter().map(|p| format!("{p:x}")).collect::<Vec<_>>().join(",");
        let _ = writeln!(log.file, "m {frame} {program} {pages}");
        let _ = log.file.flush();
    }
}

/// [`fill`] of a page stores by address do not reach.
fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

/// The offset first: a shader that sees the number sees it too.
fn fill(entry: *mut u32, n: usize, offset: u64) {
    // SAFETY: an entry of the directory, under the mutex.
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
    crate::watch::owner_wrote(entry as usize, 8);
}

/// The bytes of a packed structure whose first two dwords these are: the
/// version (6) with the marks of a bottom level and of one that is packed,
/// and its size unpacked in 64-byte nodes.
fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    // The header counts its nodes of 64 bytes without the last one: the
    // builder's own program of a structure's size stores one more.
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

/// Puts what `title` holds into `ours` (what was last taken): the dwords that
/// differ. How many.
fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.chunks_exact(4).zip(ours.chunks_exact_mut(4)) {
        if t != o {
            o.copy_from_slice(t);
            changed += 1;
        }
    }
    changed
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name is made ready (`addresses`: its root views, of them
/// `written` those it writes; `constants`: its root constants, see the
/// module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted. None if the host cannot hold it; the draw is then dropped.
/// `name`: the pipeline's, whose note area a dispatch that builds or stores
/// is given ([`areas`]) and which the miss log says ([`misses`]).
/// `program`: the builder's program it is, if one that is followed further,
/// and `tables` its root views of structured buffers it reads with their
/// strides ([`follow`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    name: &str,
    program: Option<&'static str>,
    tables: &[(u32, u64)],
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let _timed = timing::Timed::new(&timing::READY);
    let mut guard = take();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        m.look_again();
        m.report();
        #[cfg(feature = "diagnostics")]
        m.trace.look(frame);
    }
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        m.trace.dispatch(frame, list, addresses, written, constants, threads);
    }
    let builds = use_ != Use::Reads;
    if builds {
        misses::dispatch(frame, name, addresses, written, constants, threads);
    }
    if builds && sizes_wait() && asks_size(written, constants, threads) {
        list.first_use(SIZES);
    }
    if builds && crate::host::place::by_address_sources() && asks_size(written, constants, threads) {
        size_page(written[0]);
    }
    while builds && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {}
    m.stats.uses[usize::from(builds)] += 1;
    // Once per list and page named: the builder dispatches hundreds of times
    // a frame with the same arguments.
    const READ: usize = usize::MAX - 0x6d;
    let named = |kind: usize, at: u64| list.first_use(usize::MAX - (kind << 26) - (at / PAGE) as usize);
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units (the builder's alone). A constant that only
    // looks like one names memory nothing reads; one that is not the title's
    // memory is refused.
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            let at = u64::from(c) | u64::from(high) << 32;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            let at = u64::from(c) << 8;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
    }
    let mut came = [held(m) - before, 0, 0, 0];
    // What the program reaches beyond its arguments, once a list for the
    // same constants and tables (the pages are looked at once a frame).
    // Before the arguments' own work: a structure's landing below queues a
    // refresh of the arenas behind the follow-up's landing, and then the
    // follow-up needs none of its own (one per followed dispatch, a refresh
    // of every copy, doubled the refreshes of lists that unpack much).
    let mut follow_left = false;
    if builds
        && let Some(program) = program
        && followed()
    {
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (program, constants.get(..12), tables, addresses.first()).hash(&mut h);
            h.finish() as usize
        };
        if list.first_use(usize::MAX - (7 << 33) - (key & 0x7FFF_FFFF)) {
            let started = std::time::Instant::now();
            let (pages, deferred) = m.follow(list, program, constants, tables, addresses);
            follow_left = deferred;
            m.stats.followed[0] += 1;
            m.stats.followed[1] += pages;
            m.stats.followed[2] += started.elapsed().as_micros() as u64;
        }
    }
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        // (Several structures to a page.)
        let mut packed = false;
        if builds
            && list.first_use(usize::MAX - (3 << 33) - (at >> 8) as usize)
            && crate::shadow::in_buffer(at, 1).is_none()
            && m.possible(at / PAGE)
        {
            // What it needs, as far as it is known now; the rest when the
            // list is submitted ([`Memory::land`]).
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                for page in at / PAGE..=(at + len - 1) / PAGE {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && new
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs = true;
                    }
                }
                m.bring(at / PAGE, (at + len - 1) / PAGE + 1);
            }
            list.defer_host(move || {
                let _timed = timing::Timed::new(&timing::LAND);
                if let Some(m) = take().as_mut() {
                    m.land(at);
                }
            });
            m.bring_up(list);
            follow_left = false;
        }
        if builds && written.contains(&at) && list.first_use(usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize) {
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && list.first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            m.opens(at);
            if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                #[cfg(feature = "diagnostics")]
                {
                    let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                    (built.1, built.2) = (frame, built.2 + 1);
                }
                let before = held(m);
                m.ready(at, BUILT);
                came[1] += held(m).saturating_sub(before);
            }
        }
        if packed || !named(2, at) {
            continue;
        }
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                m.named_in_upload(at);
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                m.ready(at, if builds { VIEW } else { PAGE });
                came[2] += held(m).saturating_sub(before);
            }
        }
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    let key = std::ptr::from_ref(heap) as usize;
    let (base, made) = match m.heaps.get(&key) {
        Some(&run) => run,
        None => {
            // Held for the heap's life: not given back with a list's slots.
            let base = heap.dynamic(COPIES + 1)?;
            // Every slot of the run: a number shows no view of another kind.
            for n in 0..=COPIES {
                heap.null_raw_uav_at(base + n);
            }
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
    }
    m.heaps.insert(key, (base, m.copies.len() as u32));
    // Every copy by every list that has come to by-address memory, whoever
    // numbered it: an arena another list made while this one was being
    // recorded was brought up to date by that list's submission alone, which
    // may run after this one's (structures unpacked from zeros, and then
    // written over by the arena's first upload: in frames that stream much in
    // half of them, run light-8).
    let first_read = list.first_use(READ);
    // (Also when a follow-up was left for the submission and no refresh is
    // queued behind it yet: its bytes go to the card with this one.)
    if list.first_use(usize::MAX - (6 << 33) - m.copies.len()) || follow_left {
        m.bring_up(list);
    }
    if first_read {
        list.keep(&m.faults.0);
        list.keep(&m.built_faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        m.dump.walked(addresses);
    }
    let directory = &m.directory.1;
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        // (Dispatches that build or store note what they miss apart, each
        // program in an area of its own.)
        faults: if builds {
            m.built_faults.2 + (areas::of(name) * MEMORY_FAULTS as usize * 4) as u64
        } else {
            m.faults.2
        },
        base,
        // Noted as stored into only once the dispatch is recorded
        // (`crate::draw`'s `dispatch`, [`note_stored`]): `ready` may still
        // return `None` above, and the draw may still be dropped after it.
        size_slot: (builds
            && crate::host::place::stored() != crate::host::place::Stored::Off
            && asks_size(written, constants, threads))
        .then(|| written[0]),
    })
}

/// Drops the per-heap slot record when its host view heap is released.
pub(crate) fn release_heap(key: usize) {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = guard.as_mut() {
        m.heaps.remove(&key);
    }
}

#[cfg(test)]
pub(crate) fn has_heap(key: usize) -> bool {
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|m| m.heaps.contains_key(&key))
}

/// `VICTORY_BVH_TRACE=1`: the sizes the builder is asked for (its program of
/// one thread that stores a structure's compacted size) and when title memory
/// has them, and the copies to a place of that size.
#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;

    #[derive(Default)]
    pub(super) struct Trace {
        /// Frame, where the size goes, the structure, what title memory had.
        asked: Vec<(u64, u64, u64, u64)>,
        /// By structure, what its size was when last seen to change.
        sizes: HashMap<u64, (u64, u64)>,
        said: u32,
        /// By structure, where its compacted size was last asked to go.
        slots: HashMap<u64, u64>,
        /// The copies of the last frames to a place of a size seen: frame,
        /// where, how big (to find copies that land on each other).
        recent: std::collections::VecDeque<(u64, u64, u64)>,
        /// Since the last summary ([`Tally`]).
        tally: Tally,
    }

    /// What the copies to a place of the compacted size came to, summed
    /// over [`SUMMARY`] frames: the line "bvh trace summary" (not bounded by
    /// the per-event lines' count, so the whole run is seen).
    #[derive(Default)]
    struct Tally {
        since: u64,
        copies: u64,
        /// Copies of a structure whose size never came to title memory.
        unseen: u64,
        /// Copies made while the size's place held another value than the
        /// one that came: what the title read there was not the size.
        stale: u64,
        /// Copies that land on another copy of the same frame, or of the
        /// [`NEAR`] frames before, and the bytes written over.
        same: u64,
        near: u64,
        over: u64,
    }

    const SUMMARY: u64 = 600;
    const NEAR: u64 = 10;

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_TRACE").is_some_and(|v| v == "1"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said < 6000 {
                tracing::info!("bvh trace: {text}");
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut gone = Vec::new();
            for i in 0..self.asked.len() {
                let (then, at, structure, was) = self.asked[i];
                let now = value(at);
                if now != was {
                    self.sizes.insert(structure, (now, frame));
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: {was:#x} -> {now:#x}"));
                } else if frame > then + 60 {
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: still {was:#x}"));
                }
            }
            for i in gone.into_iter().rev() {
                self.asked.swap_remove(i);
            }
            while self.recent.front().is_some_and(|r| r.0 + NEAR < frame) {
                self.recent.pop_front();
            }
            let t = &mut self.tally;
            if t.since == 0 {
                t.since = frame;
            } else if frame >= t.since + SUMMARY {
                tracing::info!(
                    "bvh trace summary: frames {}-{frame}: {} copies to a place of the compacted size, {} of a structure whose size never came, \
                     {} made while the size's place held another value (read stale), {} landing on a copy of the same frame and {} on one of the {NEAR} before \
                     ({} KB written over)",
                    t.since,
                    t.copies,
                    t.unseen,
                    t.stale,
                    t.same,
                    t.near,
                    t.over >> 10
                );
                self.tally = Tally { since: frame, ..Tally::default() };
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            if !on() {
                return;
            }
            let _ = addresses;
            let list = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say(format!("frame {frame} list {list:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    self.asked.push((frame, at, structure, was));
                    self.slots.insert(structure, at);
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                let known = self.sizes.get(&from).copied();
                // The copies to a place of the compacted size (the third
                // constant 0xc in every run looked at).
                if constants.get(2) == Some(&0xc) {
                    let t = &mut self.tally;
                    t.copies += 1;
                    match known {
                        None => t.unseen += 1,
                        Some((size, _)) => {
                            if self.slots.get(&from).is_some_and(|&at| value(at) != size) {
                                t.stale += 1;
                            }
                            for &(then, there, len) in &self.recent {
                                // (The same place again is a structure made
                                // anew where it was: not one on another.)
                                let over = (to + size).min(there + len).saturating_sub(to.max(there));
                                if over > 0 && there != to {
                                    if then == frame {
                                        t.same += 1;
                                    } else {
                                        t.near += 1;
                                    }
                                    t.over += over;
                                }
                            }
                            self.recent.push_back((frame, to, size));
                        }
                    }
                }
                self.say(format!("frame {frame} list {list:x}: copies {from:#x} to {to:#x} constants {:x?}, its size was {known:x?}", &constants[..constants.len().min(4)]));
            }
        }
    }
}

/// `VICTORY_MEMORY_DUMP=<folder>`: when a file `go` appears there, the arenas
/// as the card holds them are copied out and written (`arena-<n>.bin`), with
/// `pages.txt` (title page, arena, offset) and the structures the walking
/// programs were given: to look at the structures offline.
#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        walked: std::collections::BTreeSet<u64>,
        /// Views the builder was given to write outside buffers: the first
        /// and the last frame, how often.
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// The frame it is written at, and the copies.
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        /// The copies that are no arena's, of at most [`SMALL`] bytes
        /// (windows of title memory around small buffers, small title
        /// buffers the builder stores in): what was copied out, where it is
        /// mapped, the title address it begins at and its bytes. Ported from
        /// our tree (2026-11-30), so that structures held in title buffers
        /// can be checked offline too.
        small: Vec<(ID3D12Resource, usize, u64, u64)>,
        done: bool,
    }

    /// The most bytes of a copy that is no arena's and is written out too.
    const SMALL: u64 = 1 << 20;

    impl Dump {
        pub(super) fn walked(&mut self, addresses: &[u64]) {
            if !self.done && self.walked.len() < 64 {
                self.walked.extend(addresses);
            }
        }
    }

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer, not counted; the barrier is
                    // used while the buffer lives.
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        /// At a list's first use: the copies are recorded into it.
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for a in &self.dump.walked {
                    text += &format!("walked {a:#x}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in &self.packed {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in &self.pages {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                // The small copies behind the arenas, as files of the same
                // name: every page they hold whole.
                let small = std::mem::take(&mut self.dump.small);
                for (i, &(_, _, first, len)) in small.iter().enumerate() {
                    let n = copies.len() + i;
                    for page in first.div_ceil(PAGE)..(first + len) / PAGE {
                        text += &format!("{:#x} {n} {:#x}\n", page * PAGE, page * PAGE - first);
                    }
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    // SAFETY: a mapping of an arena's bytes; the copies ran
                    // frames ago.
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                for (i, &(_, data, _, len)) in small.iter().enumerate() {
                    // SAFETY: as above, of the copy's bytes.
                    let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, len as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{}.bin", copies.len() + i)), bytes);
                }
                tracing::info!(arenas = copies.len(), small = small.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, _) in &self.arenas {
                let buffer = &self.copies[n].buffer;
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                // SAFETY: an open list; live buffers of those sizes. The list
                // has not used the arena yet.
                unsafe {
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, 0, ARENA);
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            for (k, shadow) in self.copies.iter().enumerate() {
                let (first, len) = shadow.span();
                if self.arenas.iter().any(|a| a.0 == k) || len == 0 || len > SMALL {
                    continue;
                }
                let Some((to, data)) = host.shared_buffer(len.next_multiple_of(PAGE)) else { break };
                // SAFETY: as above.
                unsafe {
                    crate::barstat::rb(&list.list, &[turn(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, &shadow.buffer, 0, len);
                    crate::barstat::rb(&list.list, &[turn(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                self.dump.small.push((to, data as usize, first, len));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn size_pages_are_recorded_and_found_by_the_page() {
        // (Addresses of their own: the pages are kept for the process.)
        assert!(!super::in_size_pages(0x7777_1000, 8));
        super::size_page(0x7777_1234);
        assert!(super::in_size_pages(0x7777_1230, 8));
        assert!(super::in_size_pages(0x7777_1000, 4096));
        assert!(!super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_1230, 0));
        super::size_page(0x7777_2000);
        assert!(super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_2ffc, 8));
    }

    #[test]
    fn a_copy_line_says_how_the_copy_went() {
        assert_eq!(super::copy_how(true, false, false), "placed");
        assert_eq!(super::copy_how(false, true, false), "read");
        assert_eq!(super::copy_how(false, false, true), "late");
        assert_eq!(super::copy_how(false, false, false), "cpu");
    }

    #[test]
    fn slots_stored_into_have_keys_of_their_own() {
        let (a, b) = (super::stored_key(0xd_8b73_2300), super::stored_key(0xd_8b73_2308));
        assert_ne!(a, b);
        // Below the other bands of keys a list is asked about, above the next.
        for key in [a, b, super::stored_key(0), super::stored_key(u64::MAX)] {
            assert!(key <= usize::MAX - (10 << 33) && key > usize::MAX - (11 << 33), "{key:#x}");
        }
    }

    use super::*;

    /// A timed call is counted once with its time, and taking the numbers
    /// leaves them at zero for the next line.
    #[test]
    fn timings_are_taken_once() {
        use std::sync::atomic::AtomicU64;
        static WHAT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        drop(timing::Timed::new(&WHAT));
        {
            let _timed = timing::Timed::new(&WHAT);
            std::hint::black_box(0);
        }
        let (calls, _nanos) = timing::take(&WHAT);
        assert_eq!(calls, 2);
        assert_eq!(timing::take(&WHAT), (0, 0));
    }

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        // A dword of it.
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        // Unpacked, a top level, another version, no size, too big.
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }

    #[test]
    fn fault_budget_and_switch_have_sane_defaults() {
        // (2048 MiB: our tree's 32,768 pages, 2026-11-30.)
        assert_eq!(fault_pages(None), 32 << 10);
        assert_eq!(fault_pages(Some(" 2 ")), 32);
        assert_eq!(fault_pages(Some("0")), 32 << 10);
        assert_eq!(fault_pages(Some("nope")), 32 << 10);
        assert!(recycle_faults(None));
        assert!(recycle_faults(Some("1")));
        assert!(!recycle_faults(Some(" 0 ")));
    }

    /// `VICTORY_BVH_FAULTS=<a frame>[,<room>]`: 4,095 a frame, and no room
    /// made at the budget unless asked for.
    #[test]
    fn the_pages_a_frame_takes_for_faults_are_as_the_switch_says() {
        assert_eq!(fault_cap_of(None), (4095, false));
        assert_eq!(fault_cap_of(Some("")), (4095, false));
        assert_eq!(fault_cap_of(Some(" 128 ")), (128, false));
        assert_eq!(fault_cap_of(Some("128,0")), (128, false));
        assert_eq!(fault_cap_of(Some("128,1")), (128, true));
        assert_eq!(fault_cap_of(Some(",1")), (4095, true));
        assert_eq!(fault_cap_of(Some("x,1")), (4095, true));
        assert_eq!(fault_cap_of(Some("4095,x")), (4095, false));
        // More than a frame's notes can hold is what they hold.
        assert_eq!(fault_cap_of(Some("99999")), (MEMORY_FAULTS as usize - 1, false));
    }

    /// A page taken for a fault and then named by a root argument (built
    /// into, stored to, read by a walker's argument) leaves the faults' ring
    /// ([`Memory::map`]): let go at the budget, what the builder stored there
    /// would be lost. As our tree's `named` (2026-11-30).
    #[test]
    fn a_page_named_after_its_fault_is_not_let_go_with_the_faults() {
        let mut held = Faults::default();
        for page in 1..=3 {
            held.add(page);
        }
        // Page 2 is named (map finds it has a copy).
        held.forgot(2);
        assert_eq!(held.retire(0, |_| false), [1, 3]);
        assert_eq!(held.len(), 0);
    }

    /// At the budget the title's pages are wanted whatever comes before them
    /// in the order ([`wanted_of`]): numbers that cannot be addresses of the
    /// title's cost no asking, looks at the title's memory are bounded, and a
    /// frame wants no more than it may take. (Ported with the fix of our
    /// tree, 2026-11-30 01:58; it fails with the rule before it.)
    #[test]
    fn small_numbers_noted_as_pages_do_not_use_up_the_askings() {
        let a_frame = 128;
        // As run rt2_b had them in every frame: some 400 numbers under 4 GiB
        // that shaders took for addresses, then pages of the title's.
        let low = (1..=400u64).map(|i| i * 3);
        let title = (0..60u64).map(|i| 0xb_6d61 + i);
        let pages: Vec<u64> = low.chain(title).collect();
        let mut looks = 0;
        let wanted = wanted_of(&pages, a_frame, |page| {
            (page >= 0x1_0000).then(|| {
                looks += 1;
                true
            })
        });
        assert_eq!(wanted, 60, "every page of the title's is wanted");
        assert_eq!(looks, 60, "no look at a number that cannot be an address");
        // Pages that need a look and are not the title's: the looks are
        // bounded.
        let strange: Vec<u64> = (0..1000u64).map(|i| 0x2_0000 + i).collect();
        let mut looks = 0;
        let wanted = wanted_of(&strange, a_frame, |_| {
            looks += 1;
            Some(false)
        });
        assert_eq!((wanted, looks), (0, 2 * a_frame));
        // More of the title's than a frame takes: a frame's worth.
        let many: Vec<u64> = (0..1000u64).map(|i| 0x3_0000 + i).collect();
        assert_eq!(wanted_of(&many, a_frame, |_| Some(true)), a_frame);
    }

    /// At the budget, room is made: the ring lets go of `room` more than
    /// the budget alone asks (upstream's own rule let none go at the budget,
    /// [`fault_cap`]).
    #[test]
    fn room_at_the_budget_lets_the_oldest_idle_pages_go() {
        let mut held = Faults::default();
        for page in 1..=4 {
            held.add(page);
        }
        // At the budget (4 of 4): none goes without room.
        assert!(held.retire(4, |_| false).is_empty());
        // Room for two of the title's: the two oldest that are idle.
        assert_eq!(held.retire(4usize.saturating_sub(2), |page| page == 1), [2, 3]);
        assert_eq!(held.len(), 2);
    }

    /// Each builder program notes its misses in an area of its own, the last
    /// area takes every program past the areas, and area 0 is for
    /// dispatches with no name ([`areas`]).
    #[test]
    fn every_builder_program_has_a_note_area_of_its_own() {
        assert_eq!(areas::area_of(0), 1);
        assert_eq!(areas::area_of(BUILT_AREAS - 3), BUILT_AREAS - 2);
        assert_eq!(areas::area_of(BUILT_AREAS - 2), BUILT_AREAS - 1);
        assert_eq!(areas::area_of(5000), BUILT_AREAS - 1);
        assert_eq!(areas::of(""), 0);
        // (The registry is the process's: names of this test's own.)
        let (a, b) = (areas::of("test-area-a"), areas::of("test-area-b"));
        assert!(a >= 1 && b > a && b < BUILT_AREAS);
        assert_eq!(areas::of("test-area-a"), a);
        assert_eq!(areas::name(a).as_deref(), Some("test-area-a"));
        assert_eq!(areas::name(0), None);
        assert!(areas::used() > b);
        // When the areas run out the list stops growing: every program past
        // them shares the last area, and so does one seen first.
        let mut programs = Vec::new();
        for n in 0..BUILT_AREAS - 2 {
            assert_eq!(areas::of_in(&mut programs, &format!("p{n}")), n + 1);
        }
        assert_eq!(areas::of_in(&mut programs, "one more"), BUILT_AREAS - 1);
        assert_eq!(areas::of_in(&mut programs, "and another"), BUILT_AREAS - 1);
        assert_eq!(programs.len(), BUILT_AREAS - 2);
        assert_eq!(areas::of_in(&mut programs, "p0"), 1);
    }

    /// The miss log's `d` line: blanks in a name do not split its fields.
    #[test]
    fn a_dispatch_line_of_the_miss_log_says_its_arguments() {
        assert_eq!(
            misses::dispatch_line("Load Instances", &[0xd_5c6c_4200], &[], &[0x10, 0xc94], Some([64, 1, 1])),
            "Load_Instances t=64x1x1 a=d5c6c4200 w= c=10,c94"
        );
        assert_eq!(misses::dispatch_line("x", &[], &[1, 2], &[], None), "x t=0x0x0 a= w=1,2 c=");
    }

    /// `VICTORY_BVH_FOLLOW`: on unless `0`.
    #[test]
    fn the_builders_programs_are_followed_unless_told_not_to() {
        use std::ffi::OsStr;
        assert!(followed_of(None));
        assert!(followed_of(Some(OsStr::new("1"))));
        assert!(followed_of(Some(OsStr::new(""))));
        assert!(!followed_of(Some(OsStr::new("0"))));
    }

    /// On the card (not run without a device): a page given back tells the
    /// write watch of its directory entry, so the card's directory does not
    /// keep naming the place another page takes next.
    ///
    /// Ignored like the other tests on the card (it makes the process's host,
    /// an arena on the card and memory above 4 GiB): run it by name. It
    /// passes alone (2026-11-30).
    #[test]
    #[ignore = "on the card; a process of its own: cargo test -p victory-gpu --lib a_page_given_back_tells_the_write_watch -- --ignored --nocapture"]
    fn a_page_given_back_tells_the_write_watch() {
        let Some(mut m) = Memory::new() else {
            eprintln!("title memory by address cannot be made here: not run");
            return;
        };
        // Memory of ours where the title's would be: committed, watched for
        // writes, above 4 GiB.
        let Some(at) = crate::upload::reserve(4 * PAGE as usize) else {
            eprintln!("no memory above 4 GiB: not run");
            return;
        };
        let page = (at as u64).div_ceil(PAGE);
        m.frame = 100;
        if !m.map(page) || !m.pages.contains_key(&page) {
            eprintln!("no arena page here: not run");
            return;
        }
        let entry = m.entry(page) as usize;
        let Some((before, _)) = crate::watch::asked(entry, entry + 8) else {
            eprintln!("the directory is not owned here (VICTORY_MEMORY_OWNED=0): not run");
            return;
        };
        m.release(page);
        assert_eq!(m.copy_of(page), None);
        let (_, written) = crate::watch::asked(entry, entry + 8).expect("still owned");
        let page_of_entry = entry / crate::watch::PAGE;
        assert!(
            written.iter().any(|&(p, w)| p == page_of_entry && w > before),
            "the entry cleared by release() was not told: {written:?} (asked before: {before})"
        );
    }

    #[test]
    fn the_oldest_idle_fault_pages_go_back_first() {
        let mut held = Faults::default();
        for page in 1..=4 {
            held.add(page);
        }
        let gone = held.retire(2, |page| page == 2);
        assert_eq!(gone, [1, 3]);
        assert_eq!(held.len(), 2);
        assert!(held.live.contains(&2) && held.live.contains(&4));

        // A page given back with its packed structure is not counted twice.
        held.forgot(4);
        held.add(5);
        let gone = held.retire(1, |page| page == 5);
        assert_eq!(gone, [2]);
        assert_eq!(held.len(), 1);
        assert!(held.live.contains(&5));
    }
}
