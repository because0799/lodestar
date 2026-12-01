//! From where something is called, counted: a table of call sites (the code
//! addresses above a call, as the system walks the stack) with how often
//! each came and a weight summed for it (microseconds, bytes).
//!
//! A counter says how much; it does not say whose. "110 pieces of new memory
//! a second waited for until resident" (2026-12-01) names no maker: with a
//! table at the wait, the log lists the makers by the time they wait.
//! Addresses are printed as `+0x<offset in the program>`;
//! `tools\lodestar\symrva.py <exe> --text <log>` names them from the PDB.
//!
//! No allocation and no lock at a note (fixed tables of atomics): about a
//! microsecond for the stack walk. Fit for calls that come hundreds of times
//! a second, not for the hot path of a draw.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

const SITES: usize = 128;
const FRAMES: usize = 8;

/// A table of call sites.
pub(crate) struct Sites {
    hash: [AtomicU32; SITES],
    calls: [AtomicU64; SITES],
    weight: [AtomicU64; SITES],
    trace: [[AtomicUsize; FRAMES]; SITES],
    /// Calls that found no place in the table.
    lost: AtomicU64,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, capture: u32, trace: *mut *mut std::ffi::c_void, hash: *mut u32) -> u16;
    fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
}

impl Sites {
    pub(crate) const fn new() -> Sites {
        Sites {
            hash: [const { AtomicU32::new(0) }; SITES],
            calls: [const { AtomicU64::new(0) }; SITES],
            weight: [const { AtomicU64::new(0) }; SITES],
            trace: [const { [const { AtomicUsize::new(0) }; FRAMES] }; SITES],
            lost: AtomicU64::new(0),
        }
    }

    /// A call from where this is called from (the function that notes it is
    /// left out, with `skip` more above it), with `weight` for it.
    #[cfg(windows)]
    #[inline(never)]
    pub(crate) fn note(&self, skip: u32, weight: u64) {
        let mut frames = [std::ptr::null_mut(); FRAMES];
        let mut hash = 0u32;
        // SAFETY: room for `FRAMES` addresses and one word; the system walks this thread's stack.
        let n = unsafe { RtlCaptureStackBackTrace(2 + skip, FRAMES as u32, frames.as_mut_ptr(), &mut hash) } as usize;
        let hash = hash.max(1);
        let mut i = hash as usize % SITES;
        for _ in 0..SITES {
            let known = self.hash[i].load(Relaxed);
            let mine = known == hash
                || (known == 0
                    && match self.hash[i].compare_exchange(0, hash, Relaxed, Relaxed) {
                        Ok(_) => {
                            for (k, frame) in frames.iter().take(n).enumerate() {
                                self.trace[i][k].store(*frame as usize, Relaxed);
                            }
                            true
                        }
                        Err(theirs) => theirs == hash,
                    });
            if mine {
                self.calls[i].fetch_add(1, Relaxed);
                self.weight[i].fetch_add(weight, Relaxed);
                return;
            }
            i = (i + 1) % SITES;
        }
        self.lost.fetch_add(1, Relaxed);
    }

    #[cfg(not(windows))]
    pub(crate) fn note(&self, _skip: u32, _weight: u64) {}

    /// The sites with the most weight since the start: `what` they are, the
    /// weight divided by `per` and named `unit` ("ms" with 1,000 for
    /// microseconds). `None` while nothing was noted.
    pub(crate) fn line(&self, what: &str, per: f64, unit: &str) -> Option<String> {
        #[cfg(windows)]
        // SAFETY: the program's own module handle (its base address).
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        #[cfg(not(windows))]
        let base = 0usize;
        let mut sites: Vec<(u64, usize)> =
            (0..SITES).filter(|&i| self.hash[i].load(Relaxed) != 0).map(|i| (self.weight[i].load(Relaxed), i)).collect();
        if sites.is_empty() {
            return None;
        }
        sites.sort_unstable_by(|a, b| b.cmp(a));
        let mut text = format!(
            "{what}, by where they are asked for ({} sites, {} calls found no place), since the start:",
            sites.len(),
            self.lost.load(Relaxed)
        );
        for &(weight, i) in sites.iter().take(10) {
            text.push_str(&format!("\n    {:9.1} {unit} in {} calls:", weight as f64 / per, self.calls[i].load(Relaxed)));
            for frame in &self.trace[i] {
                let at = frame.load(Relaxed);
                if at == 0 {
                    break;
                }
                if at >= base && at - base < 0x1000_0000 {
                    text.push_str(&format!(" +{:#x}", at - base));
                } else {
                    text.push_str(&format!(" {at:#x}"));
                }
            }
        }
        Some(text)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// What notes the call (left out of the site, as `resident` is).
    #[inline(never)]
    fn noted(sites: &Sites, weight: u64) {
        sites.note(0, weight);
        std::hint::black_box(());
    }

    #[inline(never)]
    fn one(sites: &Sites) {
        noted(sites, 5);
        std::hint::black_box(());
    }

    #[inline(never)]
    fn other(sites: &Sites) {
        noted(sites, 100);
        std::hint::black_box(());
    }

    /// Calls from two places are two sites, each with its calls and weight;
    /// the heavier one is listed first.
    #[test]
    fn calls_are_counted_by_where_they_come_from() {
        static TABLE: Sites = Sites::new();
        assert!(TABLE.line("calls", 1.0, "units").is_none());
        // (One call instruction, so one site: the count is not known to the compiler.)
        for _ in 0..std::hint::black_box(3) {
            one(&TABLE);
        }
        other(&TABLE);
        let line = TABLE.line("calls", 1.0, "units").unwrap();
        let rows: Vec<&str> = line.lines().skip(1).collect();
        assert_eq!(rows.len(), 2, "{line}");
        assert!(rows[0].contains("100.0 units in 1 calls"), "{line}");
        assert!(rows[1].contains("15.0 units in 3 calls"), "{line}");
        assert!(rows[0].contains(" +0x"), "{line}");
    }
}
