//! Where the card was when it stopped (`VICTORY_CRUMBS=1`, off by default).
//!
//! A removed device says that it hung or faulted, not in which draw. On
//! 2026-11-29 the card hung twice (for the second Windows wrote an engine
//! timeout, `LiveKernelEvent` 141) and nothing in the logs names the work it
//! stood in. The runtime's breadcrumbs (`VICTORY_D3D12_DRED=light`) name it,
//! at 19 ms a frame here: they keep a context for each of the thousands of
//! lists a frame. These are ours, by the same means, kept small enough to
//! stay on while the title is played.
//!
//! On the card. Memory that outlives a removed device (a heap opened on
//! memory of the process, `OpenExistingHeapFromAddress`) holds four words
//! for each list that is alive ([`Slots`]): `begun`, `reached`, `done`,
//! `ended`. A list writes them from its own command stream
//! (`WriteBufferImmediate`), each operation its number:
//! - right before a draw or dispatch, `begun` (`MARKER_IN`: written when
//!   everything before it has started) and `reached` (`MARKER_OUT`: written
//!   when everything before it has run through the card, without holding up
//!   what follows);
//! - right after it, `done` (`MARKER_OUT`);
//! - before the list closes, `ended`, the number of its last (`MARKER_OUT`).
//!
//! So of a list the card stands in: `reached` one beyond `done` says it
//! stands IN that operation; `reached` equal to `done` says it stands in
//! work without a crumb behind it (a copy, a clear, a barrier), before the
//! next; `ended` its last says the list ran to its end. The words are a
//! list's own because the documentation speaks of "the command stream" and
//! does not say that one list's `MARKER_OUT` waits for the lists before it:
//! with one pair for all, a later list could have moved them past the one
//! that hangs. (A list's first operation has nothing before it in its
//! stream, and then `MARKER_OUT` "behaves as if `MARKER_IN` was specified":
//! for a first operation the report adds that what the list did before it
//! may be meant.)
//!
//! On the CPU. Operations are numbered as they are recorded, by one counter
//! for all lists ([`SERIAL`]); a ring keeps the last 65,536 with their list,
//! pipeline, kind and two counts ([`OPS`]). Lists are recorded side by side
//! and run later, in the order they are handed over, so a second ring keeps
//! the lists as they were handed to the card, each with its words' place
//! and the first and the last number of its recording ([`SENT`]). A draw
//! costs a counter, six stores and two calls on its list.
//!
//! At the loss ([`report`]): the first list, in the order the card got them,
//! that did not run to its end, where in it the card stands, how far it had
//! begun, the pipelines by name.
//!
//! What has crumbs: the title's draws, dispatches and indirect executions
//! (`crate::draw`, the held ones of `crate::indirect::merge`), our clamps of
//! indirect records, the ambient passes (the stand-ins and the neutral
//! probe replacement), the mirror's light, the rest pipeline's draw
//! (`crate::mesh_rest`), the depth-plane pass, what Streamline records into
//! a title list (as one operation), the upscaling recorded in place of the
//! title's (the PC FidelityFX, `crate::upscale_fallback`: one operation),
//! and the passes of the two lists for the
//! card's copies (`Host::card_record`: the list that sends, the compare).
//! What has none: copies, clears, resolves, barriers, the preludes (and the
//! detiling in them), the present's composing, the lists of other queues.
//! Off while a frame is recorded (`VICTORY_RECORD`): the replay has no such
//! memory.
//!
//! `VICTORY_CRUMBS=in`: `begun` alone, one call a draw (for measuring what
//! the others cost).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};
use std::sync::{Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory as mem;

/// What the lists write.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    /// `begun` alone.
    In,
    /// All four words.
    Both,
}

thread_local! {
    /// A test's own word, for the lists it makes on its thread.
    static TEST: Cell<Option<Mode>> = const { Cell::new(None) };
    /// The pipelines this thread has told [`named`]: by address, and by
    /// the address and length of the name.
    static TOLD: RefCell<HashSet<(usize, usize, usize)>> = RefCell::new(HashSet::new());
}

/// `VICTORY_CRUMBS`: unset, empty or `0` off; `in`; anything else both.
pub(crate) fn mode() -> Mode {
    if cfg!(test)
        && let Some(mode) = TEST.get()
    {
        return mode;
    }
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() {
        return Mode::Off;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_CRUMBS").ok().as_deref().map(str::trim) {
        None | Some("" | "0") => Mode::Off,
        Some("in") => Mode::In,
        Some(_) => Mode::Both,
    })
}

/// For the lists a test makes on this thread from now on.
#[cfg(test)]
pub(crate) fn test_mode(mode: Option<Mode>) {
    TEST.set(mode);
}

/// What an operation is; its two counts mean what [`Op::text`] says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    /// Vertices, instances.
    Draw = 1,
    /// Indices, instances.
    Indexed = 2,
    /// Groups, 0.
    Mesh = 3,
    /// Groups along x, groups along y times z.
    Dispatch = 4,
    /// Records at most, what the records are (the title's kind: 0 draws,
    /// 1 indexed draws, 2 dispatches, 10 mesh dispatches).
    Indirect = 5,
    /// Which of [`OURS`], an amount: a pass of the layer's own.
    Ours = 6,
}

/// The layer's own passes ([`Kind::Ours`]'s first count).
pub(crate) const OURS: [&str; 12] = [
    "a pass of ours",
    "our clamp of indirect records",
    "our clamp of a batch of indirect records",
    "our pass over the card's copies",
    "our sending of bytes to the card's copies",
    "our ambient pass",
    "our compare of the card's copies",
    "our depth-plane pass",
    "what Streamline records (DLSS, frame generation)",
    "our mirror's light",
    "the rest pipeline's draw",
    "our upscaling in the title's place (the PC FidelityFX, or the plain bilinear one)",
];
/// See [`OURS`].
pub(crate) const CLAMP: u32 = 1;
pub(crate) const CLAMP_BATCH: u32 = 2;
pub(crate) const CARD_PASS: u32 = 3;
pub(crate) const CARD_SEND: u32 = 4;
pub(crate) const AMBIENT: u32 = 5;
pub(crate) const CARD_COMPARE: u32 = 6;
pub(crate) const PLANE: u32 = 7;
pub(crate) const STREAMLINE: u32 = 8;
pub(crate) const MIRROR: u32 = 9;
pub(crate) const REST: u32 = 10;
pub(crate) const UPSCALE: u32 = 11;

/// Operations kept, a power of two.
const OPS_LEN: usize = 1 << 16;
/// Lists handed over kept, a power of two.
const SENT_LEN: usize = 1 << 14;
/// Places for lists' words; each is [`WORDS`] words.
const SLOTS_LEN: usize = 1 << 14;
/// Of them the last so many go round among the lists of ours that are made
/// for one recording ([`List::brief`]): far more than are in the air (two
/// for a submission at most, and at most 256 lists' submissions fly unless
/// `VICTORY_LATE_WAIT_LISTS` says more: enough up to 2,000).
const BRIEF_LEN: usize = 1 << 12;
/// A list's words: `begun`, `reached`, `done`, `ended`.
const WORDS: usize = 4;
const BEGUN: usize = 0;
const REACHED: usize = 1;
const DONE: usize = 2;
const ENDED: usize = 3;

/// The number of the operation recorded last (0: none; never given).
static SERIAL: AtomicU32 = AtomicU32::new(0);

/// The last operations, each at its number's place: the number and the list
/// (the number 0 while the place is being written), the pipeline's address,
/// the kind, the two counts.
static OPS: [[AtomicU64; 4]; OPS_LEN] = [const { [const { AtomicU64::new(0) }; 4] }; OPS_LEN];

/// Lists handed to the card so far.
static SENT_AT: AtomicU64 = AtomicU64::new(0);

/// The last lists handed to the card, in that order: the list and its first
/// number (0: no operation), its last number and the title's frame, the
/// submission and the words' place, how many were handed over before it
/// (all ones while the place is being written).
static SENT: [[AtomicU64; 4]; SENT_LEN] = [const { [const { AtomicU64::new(0) }; 4] }; SENT_LEN];

/// Lists with crumbs made so far (their numbers start at 1).
static LISTS: AtomicU32 = AtomicU32::new(0);

/// Places never given yet, from 0 up; those given back; those that go
/// round ([`BRIEF_LEN`]); lists that found none.
static NEW_SLOT: AtomicU32 = AtomicU32::new(0);
static FREE_SLOTS: Mutex<Vec<u16>> = Mutex::new(Vec::new());
static BRIEF_SLOT: AtomicU32 = AtomicU32::new(0);
static NO_SLOT: AtomicU64 = AtomicU64::new(0);

/// Pipelines by address, told at a list's first bind of one.
static NAMES: RwLock<Option<HashMap<usize, String>>> = RwLock::new(None);

/// What the recordings of our lists made for one recording were, by the
/// list's address, until they are handed over ([`keep`], [`kept`]).
static KEPT: Mutex<Vec<(usize, Recorded)>> = Mutex::new(Vec::new());

fn next() -> u32 {
    loop {
        let serial = SERIAL.fetch_add(1, Relaxed).wrapping_add(1);
        if serial != 0 {
            return serial;
        }
    }
}

/// Operations recorded so far (it wraps with the numbers).
pub(crate) fn recorded() -> u32 {
    SERIAL.load(Relaxed)
}

/// A pipeline's name for the report: asked at a list's first bind of it.
/// What this thread told before costs no lock.
pub(crate) fn named(pso: usize, name: &str) {
    let key = (pso, name.as_ptr() as usize, name.len());
    if !TOLD.with_borrow_mut(|told| told.insert(key)) {
        return;
    }
    {
        let names = NAMES.read().unwrap_or_else(|e| e.into_inner());
        if names.as_ref().and_then(|n| n.get(&pso)).is_some_and(|n| n == name) {
            return;
        }
    }
    NAMES.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(pso, name.to_owned());
}

/// The lists' words on the card and the memory under them: the process has
/// one host device and one of these.
pub(crate) struct Slots {
    /// Of the process, never given back: read when the device is gone.
    memory: usize,
    /// The first word's address on the card.
    at: u64,
    _buffer: ID3D12Resource,
    _heap: ID3D12Heap,
}

// SAFETY: the objects are the device's free-threaded ones and are only kept;
// the memory is read through `words`.
unsafe impl Send for Slots {}
// SAFETY: as above.
unsafe impl Sync for Slots {}

static SLOTS: OnceLock<Option<Slots>> = OnceLock::new();

/// The words, made on `device` when first asked for.
fn slots(device: &ID3D12Device) -> Option<&'static Slots> {
    SLOTS.get_or_init(|| Slots::make(device)).as_ref()
}

/// The words, if a list ever asked for them.
fn made() -> Option<&'static Slots> {
    SLOTS.get().and_then(Option::as_ref)
}

impl Slots {
    fn make(device: &ID3D12Device) -> Option<Slots> {
        const BYTES: usize = SLOTS_LEN * WORDS * 4;
        // The card must take immediate writes from the lists that draw.
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: a plain query into a structure of ours.
        let asked =
            unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, (&raw mut options).cast(), size_of_val(&options) as u32) };
        if asked.is_err() || options.WriteBufferImmediateSupportFlags.0 & D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0 == 0 {
            tracing::warn!("VICTORY_CRUMBS: the host's lists take no immediate writes: off");
            return None;
        }
        // SAFETY: a plain allocation, kept for the life of the process.
        let memory = unsafe { mem::VirtualAlloc(std::ptr::null(), BYTES, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) } as usize;
        if memory == 0 {
            tracing::warn!("VICTORY_CRUMBS: no memory for the words: off");
            return None;
        }
        let made = crate::inplace::open(device, crate::inplace::From::Region(memory))
            .and_then(|heap| crate::inplace::place(device, &heap, 0, BYTES as u64).map(|buffer| (heap, buffer)));
        match made {
            Ok((heap, buffer)) => {
                crate::host::name(&buffer, || "crumbs".to_owned());
                // SAFETY: a live buffer.
                let at = unsafe { buffer.GetGPUVirtualAddress() };
                tracing::info!(
                    mode = ?mode(),
                    "VICTORY_CRUMBS: every draw and dispatch writes its number where a removed device leaves it"
                );
                Some(Slots { memory, at, _buffer: buffer, _heap: heap })
            }
            Err(e) => {
                tracing::warn!("VICTORY_CRUMBS: the host opens no heap on the process's memory ({e}): off");
                // SAFETY: the allocation above, used by nothing.
                unsafe { mem::VirtualFree(memory as *mut _, 0, mem::MEM_RELEASE) };
                None
            }
        }
    }

    /// What the card wrote last at a place.
    fn words(&self, slot: u16) -> [u32; WORDS] {
        let words = (self.memory + usize::from(slot) * WORDS * 4) as *const u32;
        // SAFETY: memory of ours, the place inside it; the card writes it,
        // hence volatile.
        std::array::from_fn(|i| unsafe { words.add(i).read_volatile() })
    }
}

/// What a list's recording was, for [`sent`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Recorded {
    /// 0: a list without crumbs.
    number: u32,
    slot: u16,
    first: u32,
    last: u32,
}

/// A host list's part: nothing but a refusal at each call while off.
pub(crate) struct List {
    /// The interface that writes; none: off.
    list: Option<ID3D12GraphicsCommandList2>,
    /// Its words' address on the card, and their place.
    at: u64,
    slot: u16,
    /// Whether the place is given back when the list goes.
    own: bool,
    /// All four words, or `begun` alone.
    both: bool,
    number: u32,
    /// The first and the last operation of the recording (0: none yet).
    first: AtomicU32,
    last: AtomicU32,
}

impl List {
    fn off() -> List {
        List { list: None, at: 0, slot: 0, own: false, both: false, number: 0, first: AtomicU32::new(0), last: AtomicU32::new(0) }
    }

    fn on_slot(words: &Slots, list: &ID3D12GraphicsCommandList, slot: u16, own: bool, both: bool) -> List {
        let Ok(list) = list.cast::<ID3D12GraphicsCommandList2>() else {
            if own {
                FREE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).push(slot);
            }
            return List::off();
        };
        List {
            list: Some(list),
            at: words.at + u64::from(slot) * (WORDS as u64 * 4),
            slot,
            own,
            both,
            number: LISTS.fetch_add(1, Relaxed).wrapping_add(1).max(1),
            first: AtomicU32::new(0),
            last: AtomicU32::new(0),
        }
    }

    /// For a host list made on `device`, as [`mode`] says now: it keeps a
    /// place for its words as long as it lives.
    pub(crate) fn of(device: &ID3D12Device, list: &ID3D12GraphicsCommandList) -> List {
        let mode = mode();
        if mode == Mode::Off {
            return List::off();
        }
        let Some(words) = slots(device) else {
            return List::off();
        };
        let given_back = FREE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let slot = given_back.or_else(|| {
            let new = NEW_SLOT.fetch_add(1, Relaxed) as usize;
            (new < SLOTS_LEN - BRIEF_LEN).then_some(new as u16)
        });
        let Some(slot) = slot else {
            NEW_SLOT.store((SLOTS_LEN - BRIEF_LEN) as u32, Relaxed);
            NO_SLOT.fetch_add(1, Relaxed);
            return List::off();
        };
        List::on_slot(words, list, slot, true, mode == Mode::Both)
    }

    /// For a list of ours that is recorded once and handed over (the lists
    /// for the card's copies): its words' place is one of those that go
    /// round. With no `device`: only if the words are made already.
    pub(crate) fn brief(device: Option<&ID3D12Device>, list: &ID3D12GraphicsCommandList) -> List {
        let mode = mode();
        if mode == Mode::Off {
            return List::off();
        }
        let Some(words) = device.map_or_else(made, slots) else {
            return List::off();
        };
        let slot = SLOTS_LEN - BRIEF_LEN + BRIEF_SLOT.fetch_add(1, Relaxed) as usize % BRIEF_LEN;
        List::on_slot(words, list, slot as u16, false, mode == Mode::Both)
    }

    pub(crate) fn on(&self) -> bool {
        self.list.is_some()
    }

    /// A new recording begins: nothing of the last one counts.
    pub(crate) fn opened(&self) {
        if self.on() {
            self.first.store(0, Relaxed);
            self.last.store(0, Relaxed);
        }
    }

    /// Right before a draw or dispatch is recorded on the list; `pso` is
    /// the pipeline it runs (its address; 0: one of ours). [`List::after`]
    /// follows the draw.
    #[inline]
    pub(crate) fn op(&self, kind: Kind, pso: usize, a: u32, b: u32) {
        let Some(list) = &self.list else {
            return;
        };
        let serial = next();
        let cell = &OPS[serial as usize & (OPS_LEN - 1)];
        cell[0].store(0, Relaxed);
        fence(Release);
        cell[1].store(pso as u64, Relaxed);
        cell[2].store(kind as u64, Relaxed);
        cell[3].store(u64::from(a) | u64::from(b) << 32, Relaxed);
        cell[0].store(u64::from(serial) | u64::from(self.number) << 32, Release);
        if self.last.swap(serial, Relaxed) == 0 {
            self.first.store(serial, Relaxed);
        }
        let words = [
            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: self.at + 4 * BEGUN as u64, Value: serial },
            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: self.at + 4 * REACHED as u64, Value: serial },
        ];
        let modes = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT];
        // SAFETY: an open list; the words are copied when recorded; the
        // buffer lives as long as the process.
        unsafe { list.WriteBufferImmediate(if self.both { 2 } else { 1 }, words.as_ptr(), Some(modes.as_ptr())) };
    }

    /// Right after the draw or dispatch [`List::op`] was called for (also
    /// if it turned out not to be recorded).
    #[inline]
    pub(crate) fn after(&self) {
        let Some(list) = &self.list else {
            return;
        };
        if !self.both {
            return;
        }
        self.word(list, DONE);
    }

    /// Before the list closes.
    pub(crate) fn closing(&self) {
        let Some(list) = &self.list else {
            return;
        };
        if !self.both {
            return;
        }
        self.word(list, ENDED);
    }

    /// The recording's last number to one of the words, once everything
    /// before has run through the card.
    fn word(&self, list: &ID3D12GraphicsCommandList2, which: usize) {
        let last = self.last.load(Relaxed);
        if last == 0 {
            return;
        }
        let word = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: self.at + 4 * which as u64, Value: last };
        // SAFETY: as in `op`.
        unsafe { list.WriteBufferImmediate(1, &word, Some(&D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT)) };
    }

    /// The recording's draws and dispatches so far, said in order (the last
    /// `most` of them), for a failure of the list itself: a close the host
    /// refuses names no command, and the release build keeps no other note
    /// of what went into a list. None: off, or nothing recorded.
    pub(crate) fn said(&self, most: usize) -> Option<String> {
        if !self.on() {
            return None;
        }
        let (first, last) = (self.first.load(Relaxed), self.last.load(Relaxed));
        if first == 0 {
            return Some(format!("list {}: no draw or dispatch recorded since its reset", self.number));
        }
        let span = last.wrapping_sub(first);
        let from = span.saturating_sub(OPS_LEN as u32 - 1);
        let ops: Vec<Op> = (from..=span).filter_map(|k| op_at(first.wrapping_add(k))).filter(|o| o.list == self.number).collect();
        let names = NAMES.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        let name = |pso: usize| match names.get(&pso) {
            Some(name) => format!("pipeline {name}"),
            None => format!("a pipeline never named ({pso:#x})"),
        };
        // (The ring holds the last `OPS_LEN` operations of all lists: of a
        // recording that others wrote far past, the earliest are forgotten.)
        let forgotten = recorded().wrapping_sub(first) as usize >= OPS_LEN || span as usize >= OPS_LEN;
        let mut text = if forgotten {
            format!(
                "list {}: {} draws and dispatches still remembered of its recording since its reset (the earliest are forgotten), the last {}:",
                self.number,
                ops.len(),
                ops.len().min(most)
            )
        } else {
            format!("list {}: {} draws and dispatches recorded since its reset, the last {}:", self.number, ops.len(), ops.len().min(most))
        };
        for o in &ops[ops.len().saturating_sub(most)..] {
            text.push_str("\n    ");
            text.push_str(&o.text(&name));
        }
        Some(text)
    }

    /// What the recording was (when it is closed).
    pub(crate) fn recorded(&self) -> Recorded {
        if !self.on() {
            return Recorded::default();
        }
        Recorded { number: self.number, slot: self.slot, first: self.first.load(Relaxed), last: self.last.load(Relaxed) }
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // (A host list goes when nothing of it is in the air.)
        if self.on() && self.own {
            FREE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
        }
    }
}

/// What the recordings of a submission's lists were, in their order
/// (nothing, and no memory taken, while no list has crumbs).
pub(crate) fn all<'a>(lists: impl Iterator<Item = &'a List>) -> Vec<Recorded> {
    if made().is_none() {
        return Vec::new();
    }
    lists.map(List::recorded).collect()
}

/// [`sent`] for each.
pub(crate) fn sent_all(recorded: &[Recorded], submission: u64) {
    for &recorded in recorded {
        sent(recorded, submission);
    }
}

/// A list is handed to the card: called in the order the card gets them, by
/// the thread that hands them over, with the number of the submission (0: a
/// list of ours between submissions).
pub(crate) fn sent(recorded: Recorded, submission: u64) {
    if recorded.number == 0 {
        return;
    }
    let at = SENT_AT.fetch_add(1, Relaxed);
    let cell = &SENT[at as usize & (SENT_LEN - 1)];
    cell[3].store(u64::MAX, Relaxed);
    fence(Release);
    cell[0].store(u64::from(recorded.number) | u64::from(recorded.first) << 32, Relaxed);
    cell[1].store(u64::from(recorded.last) | (crate::frame::current() & 0xffff_ffff) << 32, Relaxed);
    cell[2].store(submission & 0xffff_ffff_ffff | u64::from(recorded.slot) << 48, Relaxed);
    cell[3].store(at, Release);
}

/// Keeps what the recording of a list of ours was until the list is handed
/// over, by the list's address ([`kept`]).
pub(crate) fn keep(list: usize, recorded: Recorded) {
    if recorded.number == 0 {
        return;
    }
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(l, _)| *l != list);
    // (Lists recorded and never handed over: not kept for ever.)
    if all.len() >= 64 {
        all.remove(0);
    }
    all.push((list, recorded));
}

/// What [`keep`] kept for the list (nothing: a list without crumbs).
pub(crate) fn kept(list: usize) -> Recorded {
    if made().is_none() {
        return Recorded::default();
    }
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    all.iter().position(|(l, _)| *l == list).map(|at| all.remove(at).1).unwrap_or_default()
}

/// An operation as the ring has it.
#[derive(Clone, Copy, Debug)]
struct Op {
    serial: u32,
    list: u32,
    pipeline: usize,
    kind: u8,
    a: u32,
    b: u32,
}

impl Op {
    fn text(&self, name: &dyn Fn(usize) -> String) -> String {
        let what = match self.kind {
            1 => format!("a draw of {} vertices, {} instances", self.a, self.b),
            2 => format!("an indexed draw of {} indices, {} instances", self.a, self.b),
            3 => format!("a mesh dispatch of {} groups", self.a),
            4 => format!("a dispatch of {} x {} groups", self.a, self.b),
            5 => format!(
                "an indirect execution of up to {} {}",
                self.a,
                match self.b {
                    0 => "draws",
                    1 => "indexed draws",
                    2 => "dispatches",
                    10 => "mesh dispatches",
                    _ => "records",
                }
            ),
            6 => format!("{} ({})", OURS.get(self.a as usize).copied().unwrap_or(OURS[0]), self.b),
            other => format!("an operation of kind {other} ({}, {})", self.a, self.b),
        };
        let pipeline = match (self.kind, self.pipeline) {
            (6, _) => String::new(),
            (_, 0) => ", its pipeline not told".to_owned(),
            (_, pso) => format!(", {}", name(pso)),
        };
        format!("{what}{pipeline} (operation {})", self.serial)
    }
}

/// A list as the ring of the lists handed over has it.
#[derive(Clone, Copy, Debug)]
struct Sent {
    list: u32,
    slot: u16,
    first: u32,
    last: u32,
    frame: u32,
    submission: u64,
}

fn op_at(serial: u32) -> Option<Op> {
    if serial == 0 {
        return None;
    }
    let cell = &OPS[serial as usize & (OPS_LEN - 1)];
    let head = cell[0].load(Acquire);
    if head as u32 != serial {
        return None;
    }
    let (pipeline, kind, counts) = (cell[1].load(Relaxed), cell[2].load(Relaxed), cell[3].load(Relaxed));
    fence(Acquire);
    // (Written over meanwhile: not this operation's.)
    (cell[0].load(Relaxed) == head).then_some(Op {
        serial,
        list: (head >> 32) as u32,
        pipeline: pipeline as usize,
        kind: kind as u8,
        a: counts as u32,
        b: (counts >> 32) as u32,
    })
}

/// The last `most` lists handed to the card, the oldest of them first.
fn sent_now(most: usize) -> Vec<Sent> {
    let end = SENT_AT.load(Relaxed);
    let mut all = Vec::new();
    for at in end.saturating_sub(most.min(SENT_LEN) as u64)..end {
        let cell = &SENT[at as usize & (SENT_LEN - 1)];
        // (The place's own number before and after: not while it is
        // written, and not another list's that came to the place.)
        if cell[3].load(Acquire) != at {
            continue;
        }
        let words = [0, 1, 2].map(|i| cell[i].load(Relaxed));
        fence(Acquire);
        if cell[3].load(Relaxed) != at {
            continue;
        }
        all.push(Sent {
            list: words[0] as u32,
            first: (words[0] >> 32) as u32,
            last: words[1] as u32,
            frame: (words[1] >> 32) as u32,
            submission: words[2] & 0xffff_ffff_ffff,
            slot: (words[2] >> 48) as u16,
        });
    }
    all
}

/// Whether the number lies in a recording that went from `first` to `last`.
fn within(serial: u32, first: u32, last: u32) -> bool {
    first != 0 && serial != 0 && serial.wrapping_sub(first) <= last.wrapping_sub(first)
}

/// How far the card is with a list handed over, by the list's words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// It ran to its end.
    Ended,
    /// Some of its words are this recording's.
    Under,
    /// None is: not begun, or the words were written over.
    Not,
}

fn state(e: &Sent, words: [u32; WORDS], both: bool) -> State {
    if both && words[ENDED] == e.last {
        State::Ended
    } else if words[..ENDED].iter().any(|&w| within(w, e.first, e.last)) {
        State::Under
    } else {
        State::Not
    }
}

/// The lists whose words are theirs still: of each place the newest list
/// handed over, if it has operations. (A place is one list's at a time; the
/// list before it at that place has run, or it would not have been given.)
fn live(sent: &[Sent]) -> Vec<bool> {
    let mut newest: HashMap<u16, usize> = HashMap::new();
    for (at, e) in sent.iter().enumerate() {
        if e.first != 0 {
            newest.insert(e.slot, at);
        }
    }
    let mut live = vec![false; sent.len()];
    for at in newest.into_values() {
        live[at] = true;
    }
    live
}

/// What the card's words say, at a removed device (none: no crumbs).
pub(crate) fn report() -> Option<String> {
    let slots = made()?;
    let sent = sent_now(SENT_LEN);
    let names = NAMES.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let name = |pso: usize| match names.get(&pso) {
        Some(name) => format!("pipeline {name}"),
        None => format!("a pipeline never named ({pso:#x})"),
    };
    Some(told(mode() == Mode::Both, &|slot| slots.words(slot), &op_at, recorded(), &sent, &name))
}

/// The words of a frame line: that the card writes, and how far behind the
/// lists handed over it is.
pub(crate) fn line() -> Option<String> {
    let slots = made()?;
    let both = mode() == Mode::Both;
    // (About a frame of lists: those in the air are a fifth of them.)
    let sent = sent_now(1024);
    let live = live(&sent);
    let mut states = [0u32; 3];
    for (e, _) in sent.iter().zip(&live).filter(|(_, live)| **live) {
        states[state(e, slots.words(e.slot), both) as usize] += 1;
    }
    // (`begun` alone does not tell a list that ran from one under way.)
    let how = if both {
        format!(
            "{} had run to their end, {} were under way, {} not begun",
            states[State::Ended as usize],
            states[State::Under as usize],
            states[State::Not as usize]
        )
    } else {
        format!("{} were begun, {} not (begun alone)", states[State::Under as usize], states[State::Not as usize])
    };
    Some(format!(
        "crumbs (VICTORY_CRUMBS): {} operations recorded, {} lists handed over; of the last {} with operations {how}; {} lists \
         found no place for their words",
        recorded(),
        SENT_AT.load(Relaxed),
        states.iter().sum::<u32>(),
        NO_SLOT.load(Relaxed)
    ))
}

/// Operations said one by one, at most.
const SAY_MOST: usize = 8;

/// [`report`], from what was read: `words` gives a place's words, `op` an
/// operation by its number, `newest` the number recorded last, `sent` the
/// lists handed over (the oldest first), `name` a pipeline.
fn told(
    both: bool,
    words: &dyn Fn(u16) -> [u32; WORDS],
    op: &dyn Fn(u32) -> Option<Op>,
    newest: u32,
    sent: &[Sent],
    name: &dyn Fn(usize) -> String,
) -> String {
    let live = live(sent);
    let lists: Vec<(usize, State)> =
        sent.iter().enumerate().filter(|(at, _)| live[*at]).map(|(at, e)| (at, state(e, words(e.slot), both))).collect();
    if lists.is_empty() {
        return "crumbs: no list with a draw or dispatch was handed to the card".to_owned();
    }
    // A list's operations in order, and whether some may be forgotten (the
    // ring holds the last `OPS_LEN`).
    let ops_of = |e: &Sent| {
        let span = e.last.wrapping_sub(e.first);
        let forgotten = newest.wrapping_sub(e.first) as usize >= OPS_LEN || span as usize >= OPS_LEN;
        // (Of a list longer than the ring its end, where the words point.)
        let from = span.saturating_sub(OPS_LEN as u32 - 1);
        let mut ops = Vec::new();
        for k in from..=span {
            if let Some(o) = op(e.first.wrapping_add(k))
                && o.list == e.list
            {
                ops.push(o);
            }
        }
        (ops, forgotten)
    };
    let list_text = |e: &Sent, ops: usize| {
        let whose = if e.submission == 0 { "a list of ours for the card's copies".to_owned() } else { format!("submission {}", e.submission) };
        format!("list {} of {whose}, frame {}, {ops} operations", e.list, e.frame)
    };
    // "the 2nd of the list", or of what is left of it in the ring.
    let ord = |at: usize, forgotten: bool| format!("{} of {}", nth(at), if forgotten { "those remembered" } else { "the list" });
    if !both {
        // `begun` alone: the newest list the card had begun.
        let Some((at, _)) = lists.iter().rev().find(|(_, s)| *s == State::Under) else {
            return "crumbs (begun alone): the card had begun none of the lists remembered".to_owned();
        };
        let e = &sent[*at];
        let (ops, forgotten) = ops_of(e);
        let begun = words(e.slot)[BEGUN];
        let Some(here) = ops.iter().position(|o| o.serial == begun) else {
            return format!(
                "crumbs (begun alone): the card had begun operation {begun} of {}, which is not remembered any more",
                list_text(e, ops.len())
            );
        };
        let mut text = format!(
            "crumbs (begun alone): the card had begun {}, the {} of {}; whether what lies before it had run to its end is not known",
            ops[here].text(name),
            if forgotten { format!("{} remembered", nth(here)) } else { nth(here) },
            list_text(e, ops.len())
        );
        for o in ops[..here].iter().rev().take(SAY_MOST) {
            text.push_str(&format!("; before it: {}", o.text(name)));
        }
        if forgotten {
            text.push_str("; some of the list's operations may be forgotten");
        }
        return text;
    };
    // The first list, as the card got them, that did not run to its end.
    let Some(first) = lists.iter().position(|(_, s)| *s != State::Ended) else {
        return format!(
            "crumbs: EVERYTHING with a crumb that was handed to the card had run to its end ({} lists looked at): it stood in work \
             without one (a copy, a clear, a list of another queue), or had nothing left",
            lists.len()
        );
    };
    let behind = &lists[first + 1..];
    let under = behind.iter().filter(|(_, s)| *s == State::Under).count();
    let ended = behind.iter().filter(|(_, s)| *s == State::Ended).count();
    let (at, how) = lists[first];
    let e = &sent[at];
    let (ops, forgotten) = ops_of(e);
    let w = words(e.slot);
    let mut text = format!("crumbs: {first} lists before it had run to their end; THE FIRST THAT DID NOT: {}", list_text(e, ops.len()));
    // Lists without a draw or dispatch handed over between the last list
    // that ran and this one: what they do has no crumb either.
    let from = if first == 0 { 0 } else { lists[first - 1].0 + 1 };
    let without = sent.get(from..at).map_or(0, |lists| lists.iter().filter(|e| e.first == 0).count());
    let before = if without == 0 {
        String::new()
    } else {
        format!(", or in one of the {without} lists without a draw or dispatch handed over just before it")
    };
    if how == State::Not {
        text.push_str(&format!(
            ": the card had not begun it, or its words are not readable: it stood before it, in work without a crumb (a prelude's \
             uploads, a copy{before}), or had not got to it"
        ));
        if let Some(o) = ops.first() {
            text.push_str(&format!("; its first operation would be {}", o.text(name)));
        }
    } else {
        let place = |word: u32| within(word, e.first, e.last).then(|| ops.iter().position(|o| o.serial == word)).flatten();
        let (reached, done, begun) = (place(w[REACHED]), place(w[DONE]), place(w[BEGUN]));
        let raw = format!("(its words: begun {}, reached {}, done {})", w[BEGUN], w[REACHED], w[DONE]);
        // Where `done` would be if nothing of the list is done yet: before
        // its first.
        let after_done = match (done, within(w[DONE], e.first, e.last)) {
            (Some(d), _) => Some(d + 1),
            (None, false) => Some(0),
            // (Done, and not remembered.)
            (None, true) => None,
        };
        match (reached, after_done) {
            (Some(r), Some(next)) if r == next => {
                text.push_str(&format!(": THE CARD STOOD IN {}, the {}", ops[r].text(name), ord(r, forgotten)));
                if r == 0 && !forgotten {
                    text.push_str(&format!(
                        " (the list's first: or in work without a crumb before it: in this list, or in a prelude's uploads before \
                         the list{before})"
                    ));
                }
            }
            (Some(r), Some(next)) if r + 1 == next => {
                text.push_str(&format!(
                    ": the card stood in work without a crumb (a copy, a clear, a barrier) behind {}, the {}",
                    ops[r].text(name),
                    ord(r, forgotten)
                ));
                match ops.get(next) {
                    Some(o) => text.push_str(&format!(", and before {}", o.text(name))),
                    None => text.push_str(", its last: in what the list does at its end"),
                }
            }
            (None, Some(0)) if !within(w[REACHED], e.first, e.last) => {
                text.push_str(&format!(
                    ": the card had begun it and reached none of its operations: it stood before its first, in work without a \
                     crumb (what the list did before it, or a prelude's uploads before the list{before})"
                ));
                if let Some(o) = ops.first() {
                    text.push_str(&format!("; its first is {}", o.text(name)));
                }
            }
            _ => text.push_str(&format!(": where in it is not told by its words {raw}")),
        }
        match begun {
            Some(b) => text.push_str(&format!("; the card had begun the list up to the {}", ord(b, forgotten))),
            None => text.push_str("; how far the card had begun it is not told"),
        }
        text.push(' ');
        text.push_str(&raw);
    }
    if forgotten {
        text.push_str("; some of the list's operations may be forgotten (65,536 are remembered)");
    }
    text.push_str(&format!("; of the {} lists behind it {under} were under way and {ended} had run to their end", behind.len()));
    text
}

/// "3rd" for 2.
fn nth(at: usize) -> String {
    let n = at + 1;
    let tail = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(serial: u32, list: u32, kind: Kind, a: u32) -> Op {
        Op { serial, list, pipeline: 0x1000 + list as usize, kind: kind as u8, a, b: 1 }
    }

    fn s(list: u32, first: u32, last: u32, submission: u64) -> Sent {
        Sent { list, slot: list as u16, first, last, frame: 7, submission }
    }

    /// What a list's words are when the card stands as said: `(begun,
    /// reached, done, ended)`.
    type Words = [(u16, [u32; WORDS])];

    fn say(both: bool, words: &Words, ops: &[Op], sent: &[Sent]) -> String {
        let op = |serial: u32| ops.iter().find(|o| o.serial == serial).copied();
        let word = |slot: u16| words.iter().find(|(s, _)| *s == slot).map_or([0; WORDS], |(_, w)| *w);
        let newest = ops.iter().map(|o| o.serial).max().unwrap_or(0);
        told(both, &word, &op, newest, sent, &|p| format!("pipeline p{p:x}"))
    }

    /// Three lists handed over in the order 1, 3, 2; lists 1 and 2 were
    /// recorded side by side (their numbers interleave), list 3 has no
    /// operation.
    fn three() -> (Vec<Op>, Vec<Sent>) {
        let ops = vec![
            o(10, 1, Kind::Draw, 100),
            o(11, 2, Kind::Mesh, 200),
            o(12, 1, Kind::Draw, 101),
            o(13, 2, Kind::Mesh, 201),
            o(14, 1, Kind::Indexed, 102),
            o(15, 2, Kind::Dispatch, 202),
        ];
        (ops, vec![s(1, 10, 14, 5), s(3, 0, 0, 5), s(2, 11, 15, 6)])
    }

    #[test]
    fn the_card_stands_in_an_operation() {
        let (ops, sent) = three();
        // List 1: its first is done, its second reached and not done, its
        // third begun.
        let text = say(true, &[(1, [14, 12, 10, 0])], &ops, &sent);
        assert!(text.starts_with("crumbs: 0 lists before it had run to their end; THE FIRST THAT DID NOT: list 1 of submission 5, frame 7, 3 operations"), "{text}");
        assert!(text.contains("THE CARD STOOD IN a draw of 101 vertices, 1 instances, pipeline p1001 (operation 12), the 2nd of the list"), "{text}");
        assert!(!text.contains("the list's first"), "{text}");
        assert!(text.contains("the card had begun the list up to the 3rd of the list"), "{text}");
        assert!(text.contains("(its words: begun 14, reached 12, done 10)"), "{text}");
        assert!(text.contains("of the 1 lists behind it 0 were under way and 0 had run to their end"), "{text}");
        // In its first: nothing done yet, and the caveat.
        let text = say(true, &[(1, [10, 10, 0, 0])], &ops, &sent);
        assert!(text.contains("THE CARD STOOD IN a draw of 100 vertices"), "{text}");
        assert!(
            text.contains("the 1st of the list (the list's first: or in work without a crumb before it: in this list, or in a prelude's uploads before the list)"),
            "{text}"
        );
        // List 1 ran to its end, the card stands in list 2's second, a list
        // behind another as the card got them.
        let text = say(true, &[(1, [14, 14, 14, 14]), (2, [15, 13, 11, 0])], &ops, &sent);
        assert!(text.contains("1 lists before it had run to their end; THE FIRST THAT DID NOT: list 2 of submission 6"), "{text}");
        assert!(text.contains("THE CARD STOOD IN a mesh dispatch of 201 groups, pipeline p1002 (operation 13), the 2nd of the list"), "{text}");
        // In list 2's first, with a list without operations handed over
        // between the two: that one's work is named as what it may be.
        let text = say(true, &[(1, [14, 14, 14, 14]), (2, [11, 11, 0, 0])], &ops, &sent);
        assert!(text.contains("THE CARD STOOD IN a mesh dispatch of 200 groups, pipeline p1002 (operation 11), the 1st of the list (the list's first"), "{text}");
        assert!(text.contains("before the list, or in one of the 1 lists without a draw or dispatch handed over just before it)"), "{text}");
        let text = say(true, &[(1, [14, 14, 14, 14]), (2, [11, 0, 0, 0])], &ops, &sent);
        assert!(text.contains("it stood before its first, in work without a crumb"), "{text}");
        assert!(text.contains("before the list, or in one of the 1 lists without a draw or dispatch handed over just before it); its first is a mesh dispatch of 200 groups"), "{text}");
        let text = say(true, &[(1, [14, 14, 14, 14])], &ops, &sent);
        assert!(text.contains("the card had not begun it, or its words are not readable"), "{text}");
        assert!(text.contains("a copy, or in one of the 1 lists without a draw or dispatch handed over just before it), or had not got to it"), "{text}");
        // Words left by an earlier recording at the place say nothing.
        let text = say(true, &[(1, [3, 3, 3, 3])], &ops, &sent);
        assert!(text.contains("THE FIRST THAT DID NOT: list 1 of submission 5"), "{text}");
        assert!(text.contains("the card had not begun it, or its words are not readable"), "{text}");
        assert!(text.contains("its first operation would be a draw of 100 vertices"), "{text}");
    }

    #[test]
    fn or_in_work_without_a_crumb() {
        let (ops, sent) = three();
        // Behind the list's second operation, before its third.
        let text = say(true, &[(1, [14, 12, 12, 0])], &ops, &sent);
        assert!(text.contains("the card stood in work without a crumb (a copy, a clear, a barrier) behind a draw of 101 vertices"), "{text}");
        assert!(text.contains("the 2nd of the list, and before an indexed draw of 102 indices"), "{text}");
        assert!(!text.contains("THE CARD STOOD IN"), "{text}");
        // Behind its last: in what the list does at its end.
        let text = say(true, &[(1, [14, 14, 14, 0])], &ops, &sent);
        assert!(text.contains("behind an indexed draw of 102 indices, 1 instances, pipeline p1001 (operation 14), the 3rd of the list, its last"), "{text}");
        // Begun, nothing reached: before its first.
        let text = say(true, &[(1, [10, 0, 0, 0])], &ops, &sent);
        assert!(text.contains("the card had begun it and reached none of its operations: it stood before its first, in work without a crumb"), "{text}");
        assert!(text.contains("before the list); its first is a draw of 100 vertices"), "{text}");
        // Words that fit no place are said as they are, not read into.
        let text = say(true, &[(1, [14, 14, 10, 0])], &ops, &sent);
        assert!(text.contains("where in it is not told by its words (its words: begun 14, reached 14, done 10)"), "{text}");
        // Everything ran: said so, with how many lists.
        let text = say(true, &[(1, [14, 14, 14, 14]), (2, [15, 15, 15, 15])], &ops, &sent);
        assert_eq!(
            text,
            "crumbs: EVERYTHING with a crumb that was handed to the card had run to its end (2 lists looked at): it stood in work \
             without one (a copy, a clear, a list of another queue), or had nothing left"
        );
        // Lists behind the one that stands may be under way or ended (the
        // card runs lists side by side): counted, not read into.
        let text = say(true, &[(1, [12, 12, 10, 0]), (2, [15, 15, 15, 15])], &ops, &sent);
        assert!(text.contains("THE FIRST THAT DID NOT: list 1"), "{text}");
        assert!(text.contains("of the 1 lists behind it 0 were under way and 1 had run to their end"), "{text}");
    }

    #[test]
    fn a_place_is_its_newest_lists() {
        let (ops, mut sent) = three();
        // The place of list 1 was another recording's before: that one is
        // not looked at, whatever the words say of its numbers.
        sent.insert(0, Sent { list: 9, slot: 1, first: 3, last: 4, frame: 6, submission: 2 });
        let text = say(true, &[(1, [14, 12, 10, 0])], &ops, &sent);
        assert!(text.starts_with("crumbs: 0 lists before it had run to their end; THE FIRST THAT DID NOT: list 1 of submission 5"), "{text}");
        // Nothing handed over.
        assert_eq!(say(true, &[], &ops, &[]), "crumbs: no list with a draw or dispatch was handed to the card");
        assert_eq!(say(true, &[], &ops, &[s(3, 0, 0, 1)]), "crumbs: no list with a draw or dispatch was handed to the card");
        // A list of ours between submissions.
        let ours = vec![Op { serial: 20, list: 4, pipeline: 0, kind: Kind::Ours as u8, a: CARD_PASS, b: 40 }];
        let text = say(true, &[(4, [20, 20, 0, 0])], &ours, &[s(4, 20, 20, 0)]);
        assert!(text.contains("list 4 of a list of ours for the card's copies, frame 7, 1 operations"), "{text}");
        assert!(text.contains("THE CARD STOOD IN our pass over the card's copies (40) (operation 20), the 1st of the list"), "{text}");
        // An indirect one says what its records are; a pipeline not told is said so.
        let indirect = Op { serial: 2, list: 1, pipeline: 0, kind: Kind::Indirect as u8, a: 64, b: 10 };
        assert_eq!(indirect.text(&|_| unreachable!()), "an indirect execution of up to 64 mesh dispatches, its pipeline not told (operation 2)");
        assert_eq!(
            [nth(0), nth(1), nth(2), nth(3), nth(10), nth(11), nth(20), nth(111)],
            ["1st", "2nd", "3rd", "4th", "11th", "12th", "21st", "112th"].map(str::to_owned)
        );
    }

    #[test]
    fn begun_alone_says_what_its_list_did_before() {
        let (ops, sent) = three();
        let text = say(false, &[(1, [14, 0, 0, 0]), (2, [13, 0, 0, 0])], &ops, &sent);
        assert!(text.starts_with("crumbs (begun alone): the card had begun a mesh dispatch of 201 groups, pipeline p1002 (operation 13), the 2nd of list 2 of submission 6"), "{text}");
        assert!(text.contains("before it: a mesh dispatch of 200 groups"), "{text}");
        assert!(!text.contains("draw of 10"), "{text}");
        assert_eq!(say(false, &[], &ops, &sent), "crumbs (begun alone): the card had begun none of the lists remembered");
    }

    #[test]
    fn what_is_forgotten_is_said() {
        // The list's operations were recorded more than a ring ago: those
        // still there are said, and that some may be missing.
        let ops = vec![o(12, 1, Kind::Draw, 101), o(14, 1, Kind::Draw, 102), o(14 + OPS_LEN as u32, 5, Kind::Draw, 1)];
        let sent = vec![s(1, 10, 14, 5)];
        let text = say(true, &[(1, [14, 12, 10, 0])], &ops, &sent);
        // `done` is the forgotten first: where the card stands is not read
        // into the words.
        assert!(text.contains("where in it is not told by its words (its words: begun 14, reached 12, done 10)"), "{text}");
        assert!(text.contains("some of the list's operations may be forgotten"), "{text}");
        assert!(text.contains("the card had begun the list up to the 2nd of those remembered"), "{text}");
        // A list longer than the ring: its end is looked at, where the words
        // point.
        let far = 3 * OPS_LEN as u32;
        let ops = vec![o(far - 2, 1, Kind::Draw, 7), o(far - 1, 1, Kind::Draw, 8), o(far, 1, Kind::Draw, 9)];
        let text = say(true, &[(1, [far, far - 1, far - 2, 0])], &ops, &[s(1, 10, far, 5)]);
        assert!(text.contains("THE CARD STOOD IN a draw of 8 vertices, 1 instances, pipeline p1001 (operation 196607), the 2nd of those remembered"), "{text}");
        assert!(!text.contains("the list's first"), "{text}");
        // Numbers wrap.
        let top = u32::MAX;
        let ops = vec![o(top - 1, 1, Kind::Draw, 1), o(top, 1, Kind::Draw, 2), o(1, 1, Kind::Draw, 3), o(2, 1, Kind::Draw, 4)];
        assert!(within(1, top - 1, 2) && within(top, top - 1, 2) && !within(3, top - 1, 2) && !within(5, 0, 9) && !within(0, top - 1, 2));
        let text = say(true, &[(1, [2, 1, top, 0])], &ops, &[s(1, top - 1, 2, 9)]);
        assert!(text.contains("THE CARD STOOD IN a draw of 3 vertices, 1 instances, pipeline p1001 (operation 1), the 3rd of the list"), "{text}");
    }

    /// Whatever the words and the rings hold (the report is made while other
    /// threads still write them, at the worst moment there is), it is words
    /// and no panic.
    #[test]
    fn any_words_make_a_report() {
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        let mut rnd = |n: u32| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % u64::from(n.max(1))) as u32
        };
        for _ in 0..20_000 {
            let lists = 1 + rnd(5);
            let (mut ops, mut sent) = (Vec::new(), Vec::new());
            let mut serial = if rnd(8) == 0 { u32::MAX - rnd(20) } else { rnd(50) };
            for _ in 0..rnd(7) {
                let list = 1 + rnd(lists);
                let (mut first, mut last) = (0, 0);
                for _ in 0..rnd(5) {
                    serial = serial.wrapping_add(1 + rnd(3)).max(1);
                    // (Some are no longer remembered.)
                    if rnd(10) != 0 {
                        ops.push(o(serial, list, Kind::Draw, 1));
                    }
                    if first == 0 {
                        first = serial;
                    }
                    last = serial;
                }
                // (Some lists are not among those handed over; some had no
                // operation; some numbers are of two lists; some places of
                // two.)
                if rnd(6) != 0 {
                    sent.push(Sent { slot: rnd(4) as u16, ..s(list, first, last, u64::from(rnd(3))) });
                }
            }
            let word = |r: u32| if ops.is_empty() || r.is_multiple_of(5) { r } else { ops[r as usize % ops.len()].serial };
            let words: Vec<(u16, [u32; WORDS])> = (0..4).map(|slot| (slot, std::array::from_fn(|_| word(rnd(100))))).collect();
            let text = say(rnd(2) == 0, &words, &ops, &sent);
            assert!(text.starts_with("crumbs"), "{text}");
        }
    }

    #[test]
    fn the_rings_keep_what_is_recorded() {
        // The list part is off without an interface: the ring is written
        // here as `List::op` writes it.
        let serial = next();
        let cell = &OPS[serial as usize & (OPS_LEN - 1)];
        cell[1].store(0xabc, Relaxed);
        cell[2].store(Kind::Mesh as u64, Relaxed);
        cell[3].store(7 | 9 << 32, Relaxed);
        cell[0].store(u64::from(serial) | 42 << 32, Relaxed);
        let op = op_at(serial).expect("kept");
        assert_eq!((op.list, op.pipeline, op.kind, op.a, op.b), (42, 0xabc, 3, 7, 9));
        assert!(op_at(serial.wrapping_add(OPS_LEN as u32)).is_none(), "another number at the same place");
        named(0xabc, "one");
        named(0xabc, "two");
        assert_eq!(NAMES.read().unwrap().as_ref().unwrap()[&0xabc], "two");
        // (Told by this thread before: no lock, and nothing changes.)
        let one = "one".to_owned();
        named(0xabd, &one);
        named(0xabd, &one);
        assert_eq!(NAMES.read().unwrap().as_ref().unwrap()[&0xabd], "one");
        assert!(op.text(&|_| "pipeline two".to_owned()).starts_with("a mesh dispatch of 7 groups, pipeline two (operation"));
        // What a list of ours recorded is kept until it is handed over.
        assert_eq!(kept(0x77).number, 0);
    }

    /// On the card itself: a list's crumbs land where the process reads
    /// them, and the report finds the list among those handed over.
    #[test]
    fn the_card_writes_the_words() {
        let Some(host) = crate::host::host() else {
            return;
        };
        test_mode(Some(Mode::Both));
        let list = host.new_list().unwrap();
        if !list.crumbs.on() {
            // (A host that opens no heap on the process's memory: said in
            // the log, and nothing to test.)
            test_mode(None);
            return;
        }
        let (from, _) = host.shared_buffer(1 << 16).unwrap();
        let (to, _) = host.shared_buffer(1 << 16).unwrap();
        for i in 0..3 {
            list.crumbs.op(Kind::Ours, 0, 0, i);
            // SAFETY: an open list and two live buffers in the common state.
            unsafe { list.list.CopyBufferRegion(&to, 0, &from, 0, 64) };
            list.crumbs.after();
        }
        let recorded = list.crumbs.recorded();
        assert!(recorded.number != 0 && recorded.first != 0 && recorded.last != recorded.first);
        list.close();
        host.execute(&[&list]);
        let words = made().expect("made for the list");
        assert_eq!(words.words(recorded.slot), [recorded.last; WORDS], "the card wrote the last operation's number to the four words");
        assert!(op_at(recorded.first).is_some_and(|o| o.list == recorded.number && o.kind == Kind::Ours as u8));
        let sent = sent_now(SENT_LEN);
        let mine = sent.iter().rposition(|e| (e.list, e.slot, e.first, e.last) == (recorded.number, recorded.slot, recorded.first, recorded.last));
        let mine = mine.expect("among the lists handed over");
        assert!(live(&sent)[mine]);
        assert_eq!(state(&sent[mine], words.words(recorded.slot), true), State::Ended);
        assert!(line().is_some_and(|l| l.contains("had run to their end")));
        // `begun` alone: the other words stay.
        test_mode(Some(Mode::In));
        let alone = host.new_list().unwrap();
        alone.crumbs.op(Kind::Ours, 0, 0, 9);
        alone.crumbs.after();
        alone.crumbs.op(Kind::Ours, 0, 0, 10);
        alone.crumbs.after();
        let second = alone.crumbs.recorded();
        assert_ne!(second.slot, recorded.slot, "a place of its own");
        alone.close();
        host.execute(&[&alone]);
        let w = words.words(second.slot);
        assert_eq!((w[BEGUN], w[REACHED], w[DONE], w[ENDED]), (second.last, 0, 0, 0), "begun alone was written");
        test_mode(None);
        // A list of ours made for one recording has a place that goes round.
        test_mode(Some(Mode::Both));
        let brief = host.new_list().unwrap();
        let part = List::brief(None, &brief.list);
        assert!(part.on() && usize::from(part.recorded().slot) >= SLOTS_LEN - BRIEF_LEN);
        keep(0x1234, part.recorded());
        assert_eq!(kept(0x1234).number, part.recorded().number);
        assert_eq!(kept(0x1234).number, 0, "taken once");
        drop(part);
        brief.close();
        test_mode(None);
        // A place given back is given again.
        let slot = second.slot;
        drop(alone);
        test_mode(Some(Mode::Both));
        let again = host.new_list().unwrap();
        assert_eq!(again.crumbs.recorded().slot, slot);
        again.close();
        test_mode(None);
        // A list made without the word has none.
        let plain = host.new_list().unwrap();
        assert!(!plain.crumbs.on());
        plain.crumbs.op(Kind::Ours, 0, 0, 11);
        plain.crumbs.after();
        assert_eq!(plain.crumbs.recorded().number, 0);
        plain.close();
    }
}
