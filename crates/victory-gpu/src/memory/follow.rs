//! What the structure builder's programs reach through addresses they are
//! handed in constants and tables, made ready before they run
//! (`VICTORY_BVH_FOLLOW`, on unless `0`, [`super::followed`]). Ported from
//! our tree (2026-11-30).
//!
//! The builder is Microsoft's `XboxBvhBuilder`, and its programs' containers
//! carry their DXIL with the names of their constants and buffers
//! (a script of ours, not in this repository, writes them out of the
//! pipeline book; `dxc -dumpbin` prints the declarations). So what a program
//! reads by address is known exactly, where [`super::ready`] can only take a
//! span from each root view and the page of each address in the constants:
//!
//! - `LoadInstances` (a top level's first stage, every frame): the instances
//!   at `vaInstanceDescsOrPointerToInstanceDescPointersArray`, 64 bytes each
//!   (with bit 4 of `Flags`; without it, pointers to them), and of every
//!   instance with a mask the first node of the structure it names (its
//!   last eight bytes). The instances are the title's own memory, a new
//!   place every frame, **filled after the dispatch is recorded**: what the
//!   page held when the dispatch was recorded was whatever lay there before
//!   (the program then read "structures" at addresses of the title's heap:
//!   in our tree 14-19 % of instances named a place with no structure, a
//!   tracer took 30-100 ms, and the light went out and came back, run
//!   rt5_a), and a page taken once after a fault was looked at again once in
//!   128 frames. So their bytes are taken when the list is submitted (from
//!   run rt5_b on the light stayed).
//! - `LeafRehydration` (a packed structure's leaves, once): the vertices and
//!   indices of every geometry its leaves name, through the table
//!   `geometryInputs` (the title's `D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC`s:
//!   counts, addresses, stride). The leaves are stored without their
//!   vertices; a page of them that was not there gave triangles of zeros for
//!   as long as the structure lived (1,778 pages missed in the first room;
//!   64 left with this). Which entries of the table: the packed leaves say
//!   ([`leaf_geometries`]). The numbers are not the table's first ones: at
//!   the load of a house interior the entries read lay up to 27 MiB past
//!   the view (573,000 entries on), and following the first 4,096 alone left
//!   1,050 pages of vertices and of the table itself unread (runs rt6_g and
//!   rt7_a). The table is written before the dispatch is recorded; the
//!   packed structure and the vertices may stream in until the list is
//!   submitted, so they are read again and taken then.
//!
//! In our tree the follow-ups cost 1.0 ms a frame (a house interior).
//!
//! Upstream's own rules kept: the memory is taken through [`take`] (timed
//! with the other holders), pages land through [`Memory::place`] and
//! [`Memory::take`], which tell the write watch of every byte that changed
//! (the arenas are owned), and at a recording pages are made ready through
//! [`Memory::ready`], whose looks are put off as `VICTORY_MEMORY_NO_WAIT`
//! says. A packed structure's own pages are not touched here: what lands
//! on them is [`Memory::land`]'s (and [`Memory::replaced`]'s). A follow-up
//! is queued just before its own dispatch's landing, so the arenas' refresh
//! that landing queues takes the follow-up's bytes to the card too; one of
//! its own is queued only where no landing follows (`memory::ready`).

use super::{Memory, PAGE, misses, take, timing};
use crate::host::HostList;

/// The programs followed, by the name their containers carry.
const NAMES: [&str; 2] = ["LoadInstances", "LeafRehydration"];

/// Most bytes one dispatch's follow-up makes ready.
const MOST: u64 = 256 << 20;

/// The builder's program a container holds, if it is one that is followed:
/// the name of its `.pdb` (`...\XboxBvhBuilder\<name>.pdb`).
pub(crate) fn program(container: &[u8]) -> Option<&'static str> {
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).position(|w| w == needle);
    let at = find(container, b"XboxBvhBuilder")?;
    let end = at + find(&container[at..], b".pdb")?;
    let start = container[..end].iter().rposition(|&b| b == b'\\' || b == b'/')? + 1;
    let stem = std::str::from_utf8(&container[start..end]).ok()?;
    NAMES.iter().copied().find(|n| *n == stem)
}

/// `VICTORY_BVH_FOLLOW_WAIT=1` (off unless given): the instances of a
/// `LoadInstances` are read at the submission as a read of the array
/// (`HostList::defer_host_read`): a copy of the title's into it that runs on
/// the card is waited for first, or card steps are refused around it
/// (`crate::host::card_steps`). Off, as our tree had it (2026-11-30, a plain
/// host step, measured there: 25-27 frames a second and the light that
/// stayed); on may cut submissions or wait where the title fills the array by
/// a card-side copy, and covers only the pointers of an array of pointers.
/// For an A/B run.
fn waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| waits_of(std::env::var_os("VICTORY_BVH_FOLLOW_WAIT").as_deref()))
}

/// [`waits`] for what the switch says.
fn waits_of(set: Option<&std::ffi::OsStr>) -> bool {
    set.is_some_and(|v| v == "1")
}

/// Whether `address` can be the title's GPU memory at all.
fn title(address: u64) -> bool {
    (1 << 32..1 << 37).contains(&address)
}

/// `len` bytes of title memory (zeros where it is not there).
fn bytes(address: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    crate::host::copy_mapped(out.as_mut_ptr(), address as *const u8, len, false);
    out
}

fn dword(of: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([of[at], of[at + 1], of[at + 2], of[at + 3]])
}

fn qword(of: &[u8], at: usize) -> u64 {
    u64::from(dword(of, at)) | u64::from(dword(of, at + 4)) << 32
}

/// `LoadInstancesConstants`: `vaHeader` (dwords 0, 1), the instances (2, 3),
/// `vaCentroidBox` (4, 5), `NumberOfElements` (6),
/// `NumberOfAllocatedElements` (7), `Flags` (8). Where the instances are, how
/// many, and whether they lie there themselves (or pointers to them do).
fn instances_of(constants: &[u32]) -> Option<(u64, u32, bool)> {
    let &[_, _, lo, hi, _, _, count, _, flags, ..] = constants else { return None };
    let at = u64::from(lo) | u64::from(hi) << 32;
    (title(at) && (1..=1 << 20).contains(&count)).then_some((at, count, flags & 16 != 0))
}

/// The spans of a table of `D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC`s (48
/// bytes: `Transform3x4`, `IndexFormat`, `VertexFormat`, `IndexCount`,
/// `VertexCount`, `IndexBuffer`, the vertices' address and stride): of as
/// many as are sound, the vertices, the indices and the transform.
fn geometry_spans(table: &[u8]) -> Vec<(u64, u64)> {
    let mut spans = Vec::new();
    let mut taken = 0u64;
    for desc in table.chunks_exact(48) {
        let (transform, index_format, index_count, vertex_count) = (qword(desc, 0), dword(desc, 8), dword(desc, 16), dword(desc, 20));
        let (indices, vertices, stride) = (qword(desc, 24), qword(desc, 32), qword(desc, 40));
        // (DXGI formats: 42 and 57 are indices of 32 and 16 bits, 53 the
        // title's packed ones, 0 none.)
        let sound = title(vertices)
            && (indices == 0 || title(indices))
            && (1..1 << 24).contains(&vertex_count)
            && (1..=1024).contains(&stride)
            && matches!(index_format, 0 | 42 | 53 | 57)
            && index_count < 1 << 26;
        if !sound || taken >= MOST {
            break;
        }
        // Each span bounded by what is left of [`MOST`]: one entry read from
        // title memory may say 16 GiB of vertices (a stale entry, or one
        // past the real table that passes as sound).
        let len = (u64::from(vertex_count) * stride).min(MOST - taken);
        spans.push((vertices, len));
        taken += len;
        if indices != 0 && taken < MOST {
            let len = (u64::from(index_count) * if index_format == 57 { 2 } else { 4 }).max(64).min(MOST - taken);
            spans.push((indices, len));
            taken += len;
        }
        if title(transform) {
            spans.push((transform, 48));
        }
    }
    spans
}

/// Most geometries of one packed structure that are followed.
const GEOMETRIES: usize = 1 << 16;

/// The geometries the leaves of the packed structure at `packed` name, each
/// once, in order (at most [`GEOMETRIES`]): `LeafParams`' `offsetToLeaves`
/// and `numElements` say where its `count` packed leaves lie, in blocks of
/// 128 KiB for 2,048 leaves each, and a block begins with its leaves'
/// geometry numbers, 3 bytes each (as `LeafRehydration` itself reads them:
/// thread `i` of group `g` takes the 24 bits at `offset + (g << 17) + 3 i`).
fn leaf_geometries(packed: u64, offset: u32, count: u32) -> Vec<u32> {
    const BLOCK: u32 = 2048;
    let mut all = Vec::new();
    if !title(packed) || count == 0 || count > 1 << 22 {
        return all;
    }
    let (mut left, mut group) = (count, 0u64);
    while left > 0 {
        let n = left.min(BLOCK);
        all.extend(numbers(&bytes(packed + u64::from(offset) + (group << 17), n as usize * 3)));
        left -= n;
        group += 1;
    }
    all.sort_unstable();
    all.dedup();
    all.truncate(GEOMETRIES);
    all
}

/// The numbers of 3 bytes each that `block` holds.
fn numbers(block: &[u8]) -> impl Iterator<Item = u32> + '_ {
    block.chunks_exact(3).map(|b| u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

/// Pages, in order, as runs of pages that follow each other (first, pages).
fn runs(pages: impl IntoIterator<Item = u64>) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for page in pages {
        match runs.last_mut() {
            Some((first, n)) if *first + *n == page => *n += 1,
            _ => runs.push((page, 1)),
        }
    }
    runs
}

/// What `LeafRehydration` reads for the packed structure at `packed` beside
/// its arguments: of each geometry its leaves name the entry of `table`, and
/// that entry's vertices, indices and transform; as runs of whole pages
/// (first page, pages), in order and joined, up to [`MOST`] bytes.
fn leaf_reads(packed: u64, offset: u32, count: u32, table: u64) -> Vec<(u64, u64)> {
    let mut pages = std::collections::BTreeSet::new();
    let mut add = |at: u64, len: u64| {
        if len > 0 {
            pages.extend(at / PAGE..=(at + len - 1) / PAGE);
        }
    };
    // (Bounded before each geometry and each span, not after: the bytes are
    // the title's, whatever they say.)
    let mut taken = 0u64;
    for g in leaf_geometries(packed, offset, count) {
        if taken >= MOST {
            break;
        }
        // (`table` is a root view's address, the title's to say: no sum
        // past the end of the numbers.)
        let Some(entry) = table.checked_add(u64::from(g) * 48).filter(|&e| title(e)) else { continue };
        add(entry, 48);
        for (at, len) in geometry_spans(&bytes(entry, 48)) {
            let len = len.min(MOST - taken);
            if len == 0 {
                break;
            }
            add(at, len);
            taken += len;
        }
    }
    runs(pages)
}

/// With the memory, when a list is submitted (timed as `follow-ups landed`
/// in the ten-second line).
fn landed(work: impl FnOnce(&mut Memory)) {
    let _timed = timing::Timed::new(&timing::FOLLOW);
    if let Some(m) = take().as_mut() {
        work(m);
    }
}

impl Memory {
    /// Before a dispatch of the builder's `program`: what it reaches beyond
    /// its arguments (the module's text). `constants`: its root constants;
    /// `tables`: its root views of structured buffers it reads, with their
    /// strides; `addresses`: its root views, in the root's order. How many
    /// pages came for it when recorded, and whether work was left for the
    /// list's submission (the list's copies must then be brought up behind
    /// it).
    pub(super) fn follow(&mut self, list: &HostList, program: &str, constants: &[u32], tables: &[(u32, u64)], addresses: &[u64]) -> (u64, bool) {
        let before = self.pages.len();
        let deferred = match program {
            "LoadInstances" => {
                let Some((at, count, array)) = instances_of(constants) else { return (0, false) };
                // A place for every page of them now (the list brings up the
                // arenas it knows when it is recorded); what they hold, and
                // the structures they name, when it is submitted.
                let len = u64::from(count) * if array { 64 } else { 8 };
                self.ready(at, len);
                let work = move || landed(|m| m.instances(at, count, array));
                if waits() {
                    list.defer_host_read(at as usize, len as usize, work);
                } else {
                    list.defer_host(work);
                }
                true
            }
            "LeafRehydration" => {
                let Some(&(_, table)) = tables.iter().find(|t| t.0 == 48) else { return (0, false) };
                // `LeafParams`: `offsetToLeaves` is its dword 3, `numElements`
                // its dword 11; the packed structure is the first root view
                // (it is unpacked where it lies).
                let (Some(&packed), Some(&offset), Some(&count)) = (addresses.first(), constants.get(3), constants.get(11)) else {
                    return (0, false);
                };
                // A place for every page now (the list brings up the arenas
                // it knows when it is recorded); their bytes, and whatever
                // the packed structure names by then, when it is submitted.
                for (first, pages) in leaf_reads(packed, offset, count, table) {
                    self.ready(first * PAGE, pages * PAGE);
                }
                list.defer_host(move || {
                    landed(|m| {
                        for (first, pages) in leaf_reads(packed, offset, count, table) {
                            m.land_span(first * PAGE, pages * PAGE);
                        }
                    });
                });
                true
            }
            _ => false,
        };
        (self.pages.len().saturating_sub(before) as u64, deferred)
    }

    /// At a submission: the pages of `[at, at + len)` that are an arena's
    /// take what title memory holds there now; one without a place is given
    /// one of those that are free ([`Memory::place`], which takes all of it).
    fn land_span(&mut self, at: u64, len: u64) {
        if len == 0 {
            return;
        }
        for page in at / PAGE..=(at + len - 1) / PAGE {
            if self.copy_of(page).is_none() {
                self.place(page);
                continue;
            }
            if self.pages.contains_key(&page) {
                let from = at.max(page * PAGE) - page * PAGE;
                let to = (at + len).min((page + 1) * PAGE) - page * PAGE;
                self.take(page, from as usize, to as usize, false);
            }
        }
    }

    /// `VICTORY_BVH_MISSES`: the first structures instances name that the
    /// card does not hold as built, with what title memory has there.
    fn said_structure(&self, structure: u64, at: u64, i: usize, what: &str) {
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if !misses::logged() || SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 80 {
            return;
        }
        let head = bytes(structure, 64);
        let words: Vec<String> = (0..16).map(|i| format!("{:08x}", dword(&head, i * 4))).collect();
        misses::say(format!("i {} structure {structure:x} ({what}) of the instance {i} at {at:x}: {}", self.frame, words.join(" ")));
    }

    /// At a submission: the instances of a `LoadInstances` as the title has
    /// them now, and the first node of every structure they name.
    fn instances(&mut self, at: u64, count: u32, array: bool) {
        let each = if array { 64 } else { 8 };
        self.land_span(at, u64::from(count) * each);
        let held = bytes(at, count as usize * each as usize);
        let mut seen = std::collections::HashSet::new();
        for i in 0..count as usize {
            let instance = if array {
                held[i * 64..][..64].to_vec()
            } else {
                let to = qword(&held, i * 8);
                if !title(to) {
                    continue;
                }
                if seen.insert(to / PAGE) || (to + 63) / PAGE != to / PAGE {
                    self.land_span(to, 64);
                }
                bytes(to, 64)
            };
            // (An instance without a mask is not looked into.)
            let (mask, structure) = (instance[51], qword(&instance, 56));
            if mask == 0 || !title(structure) || !seen.insert(structure / PAGE) {
                continue;
            }
            // What the structure's first node is: on the card already (built
            // or unpacked there, or taken before), or only what title memory
            // holds: packed, a header that is not packed, nothing.
            let page = structure / PAGE;
            let kind = if self.fault_held.live.contains(&page) {
                // (On the card, but only as title memory was when a shader
                // first missed it: nothing built or unpacked it there.)
                self.said_structure(structure, at, i, "taken for a fault alone");
                5
            } else if self.copy_of(page).is_some() {
                0
            } else {
                let head = bytes(structure, 8);
                match (dword(&head, 0), dword(&head, 4)) {
                    (0, 0) => 3,
                    (version, _) if version & 0xFFFF == 6 && version >> 16 & 0x100 != 0 => 1,
                    (version, _) if version & 0xFFFF == 6 => 2,
                    _ => 4,
                }
            };
            self.stats.instances[kind] += 1;
            if kind != 0 && kind != 5 {
                self.said_structure(structure, at, i, "without a copy");
                self.place(page);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_followed_program_is_known_by_its_containers_name() {
        let container = |name: &str| {
            let mut c = b"DXBC....".to_vec();
            c.extend_from_slice(br"X:\src\3rdparty\Microsoft\XboxBvhBuilder\Build\Release\Output\XboxBvhBuilder\");
            c.extend_from_slice(name.as_bytes());
            c.extend_from_slice(b".pdb\0\0tail");
            c
        };
        assert_eq!(super::program(&container("LoadInstances")), Some("LoadInstances"));
        assert_eq!(super::program(&container("LeafRehydration")), Some("LeafRehydration"));
        // One that is not followed, and a container of something else.
        assert_eq!(super::program(&container("PrefixSum64")), None);
        assert_eq!(super::program(b"DXBC a shader of the title's, no builder here"), None);
        assert_eq!(super::program(br"XboxBvhBuilder\ and no name after it"), None);
    }

    #[test]
    fn words_are_read_little_endian() {
        let bytes = [0x78, 0x56, 0x34, 0x12, 0x0d, 0, 0, 0];
        assert_eq!(super::dword(&bytes, 0), 0x1234_5678);
        assert_eq!(super::qword(&bytes, 0), 0xd_1234_5678);
        assert!(super::title(0xd_1234_5678) && !super::title(0x1234_5678) && !super::title(1 << 37));
    }

    #[test]
    fn the_instances_are_where_the_constants_say() {
        // vaHeader, the instances at 0xd5c6c4200, the box, 3220 of 4347, flags with bit 4.
        let constants = [0xb9d3_0000, 0xd, 0x5c6c_4200, 0xd, 0xb744_f010, 0x10, 0xc94, 0x10fb, 0x11, 0, 8];
        assert_eq!(super::instances_of(&constants), Some((0xd_5c6c_4200, 0xc94, true)));
        // Without the bit: pointers to them.
        let mut pointers = constants;
        pointers[8] = 1;
        assert_eq!(super::instances_of(&pointers), Some((0xd_5c6c_4200, 0xc94, false)));
        // None, an address that is no title memory, too few constants.
        let mut none = constants;
        none[6] = 0;
        assert_eq!(super::instances_of(&none), None);
        let mut low = constants;
        low[3] = 0;
        assert_eq!(super::instances_of(&low), None);
        assert_eq!(super::instances_of(&constants[..8]), None);
    }

    #[test]
    fn a_geometry_table_gives_its_vertices_and_indices() {
        let desc = |transform: u64, format: u32, indices: (u32, u64), vertices: (u32, u64, u64)| {
            let mut d = Vec::new();
            d.extend_from_slice(&transform.to_le_bytes());
            d.extend_from_slice(&format.to_le_bytes());
            d.extend_from_slice(&16u32.to_le_bytes());
            d.extend_from_slice(&indices.0.to_le_bytes());
            d.extend_from_slice(&vertices.0.to_le_bytes());
            d.extend_from_slice(&indices.1.to_le_bytes());
            d.extend_from_slice(&vertices.1.to_le_bytes());
            d.extend_from_slice(&vertices.2.to_le_bytes());
            d
        };
        // As the title's: packed indices (format 53), 1788 of them, 1058 vertices of 8 bytes.
        let mut table = desc(0xd_1a58_9840, 53, (0x6fc, 0x7_16b9_42a0), (0x422, 0x7_16b9_0080, 8));
        // 16-bit indices, no transform.
        table.extend(desc(0, 57, (300, 0x7_2000_0000), (100, 0x7_2100_0000, 12)));
        // The end of the table: zeros.
        table.extend(vec![0u8; 96]);
        assert_eq!(
            super::geometry_spans(&table),
            vec![
                (0x7_16b9_0080, 0x422 * 8),
                (0x7_16b9_42a0, 0x6fc * 4),
                (0xd_1a58_9840, 48),
                (0x7_2100_0000, 1200),
                (0x7_2000_0000, 600),
            ]
        );
        // Nothing sound: nothing.
        assert!(super::geometry_spans(&vec![0u8; 480]).is_empty());
        assert!(super::geometry_spans(&desc(0, 99, (3, 0x7_2000_0000), (3, 0x7_2100_0000, 12))).is_empty());
        // An entry that says 16 GiB of vertices and as many indices as pass:
        // bounded at MOST in all, not after the span that went past it.
        let huge = desc(0, 42, ((1 << 26) - 1, 0x7_2000_0000), ((1 << 24) - 1, 0x7_2100_0000, 1024));
        let spans = super::geometry_spans(&[huge.clone(), huge].concat());
        assert_eq!(spans, vec![(0x7_2100_0000, super::MOST)]);
    }

    /// `VICTORY_BVH_FOLLOW_WAIT=1` alone makes the instances' landing a read
    /// of the array that waits for the card's copies; off as our tree had it.
    #[test]
    fn the_instances_wait_for_the_cards_copies_only_when_told() {
        use std::ffi::OsStr;
        assert!(!super::waits_of(None));
        assert!(!super::waits_of(Some(OsStr::new("0"))));
        assert!(!super::waits_of(Some(OsStr::new(""))));
        assert!(super::waits_of(Some(OsStr::new("1"))));
    }

    #[test]
    fn packed_leaves_name_their_geometries_in_three_bytes() {
        // 573,000 (the house's far entries), 1 and the largest; a byte left
        // over at the end is no number.
        let block = [0x48, 0xBE, 0x08, 1, 0, 0, 0xFF, 0xFF, 0xFF, 7];
        assert_eq!(super::numbers(&block).collect::<Vec<_>>(), [573_000, 1, 0xFF_FFFF]);
        assert_eq!(super::numbers(&[]).count(), 0);
    }

    #[test]
    fn pages_join_into_runs() {
        assert_eq!(super::runs([3, 4, 5, 9, 11, 12]), [(3, 3), (9, 1), (11, 2)]);
        assert_eq!(super::runs([7]), [(7, 1)]);
        assert!(super::runs([]).is_empty());
        // What is not the title's memory names nothing.
        assert!(super::leaf_geometries(0x1000, 0x200, 16).is_empty());
        assert!(super::leaf_geometries(0x7_0000_0000, 0x200, 0).is_empty());
    }
}
