# Even frames: what makes the frame times uneven

The goal: find out why the frame rate is unsteady, then have as few drops as possible and frames of one
length. This note says what is measured, what the runs showed, and what is not known yet.

PC and scene as in [memory.md](memory.md): the title's first room with ray tracing, release build, the game's
window in the background, the title not paced by any clock (`VICTORY_FRAME_INTERVAL_MS=0`).

## What is measured, and with what

- A frame's time is the interval between two presents (`host.rs` `frame_times_line`).
- Every build logs a line a second: `frame times: N frames, median, p95, p99, longest; over 50 ms, over
  100 ms`.
- **Every present of a run**: `VICTORY_BENCH_CSV=<file>` (any build; `frame,elapsed_ms,frame_ms,draws`).
  `tools/lodestar/frame_series.py` reads it: percentiles, how the long frames are spread, whether a long
  frame is paid back by the next (a late present of work done on time) or not (more work), whether they
  come at a beat.
- **What a frame's present came out of**: the diagnostics build's `VICTORY_TIMELINE=<s>+<s>,<frames>,<file>`
  writes for each frame the chain of work and waits by cause; `tools/lodestar/tl_frames.py` sorts the long
  frames against the others.
- **Who else draws on the card**: `tools/lodestar/gpu_watch.ps1`. With ray tracing the game alone keeps
  the card about 98 % busy; a second program at work on it (13 % of the card) took the card's time for a
  frame from 33 to 190 ms. A timing run counts only if nothing else drew.
- Not for timing: diagnostics runs that save frames. The capture makes every 8th frame about 95 ms long.

## What the runs showed

**1. The window stock decides the long frame of every second.** Every present's time, the last 60 s of
each run, in the order they were made:

| window stock | mean | median | p95 | p99 | longest | new memory waited for, a second |
| --- | --- | --- | --- | --- | --- | --- |
| off | 48.7 ms | 47.6 | 63.7 | 96.1 | 100 | 62 times, 36 ms |
| on | 37.6 | 36.7 | 54.6 | 73.0 | 87 | none said |
| on | 35.8 | 34.6 | 52.4 | 66.6 | 99 | none said |
| off | 41.9 | 41.2 | 58.3 | 82.3 | 87 | 43 times, 35 ms |

With the stock off the long frames come at a beat, 25 frames from one to the next, each 75 to 95 ms: once
a second about 50 windows of title memory are made new (6 MiB of memory shared with the card each, waited
for until resident: 36 ms of one frame). With the stock on, a window that went leaves its buffer for the
next one: the beat is gone and the mean frame is 6 to 11 ms shorter. What a new window costs moves with the
PC's state (on another day the same setting ran at 35 to 38 ms); the stock takes the cost away whatever
it is.

**2. In this room the card is the wall.** The timeline of 40 frames of a diagnostics run (its frames are
longer than the release build's), twice: "the card, per frame: 38.9 ms
running 16.4 submissions, 1.9 ms idle between them". The chain back through all frames is 29.6 ms of the
card for each frame of 41, then the title's own threads 2.4 to 4, a woken thread not yet running 1.5,
sleeps of the title's 0.6. So the frame rate here is the card's, the layer's submitting thread (30 ms a
frame) is just under it, and the title's own thread chain (25 to 42 ms in single frames, with up to 13 ms
in `VirtualProtect` and up to 20 ms of a woken thread waiting for a processor) is the third at the same
length. Three things of one length: whichever is late in a frame makes that frame long.

**3. Long and short frames come in pairs.** In every run a long frame is followed by a short one
(correlation -0.26 to -0.28 with the next frame), and a frame's length goes with the draws recorded
between its two presents (correlation 0.86: a long frame has about 9,000, the others 4,800). The title's
frame beginnings are even (5 s: 141 of 149 between 28 and 38 ms): the unevenness comes in between a
frame's beginning and its present. The meter times the present calls; what the screen shows is when the
card finishes them, and that has not been measured yet (the timeline has the card's times).

**4. A faint beat of 8 frames** (correlation +0.17 at 8, +0.13 at 16): something of the title's comes
every eighth frame.

## What follows

1. The window stock on. It is the largest single thing found.
2. The frame's floor in this room is the card's time for a frame (about 33 ms in a release run). Evenness past that is pacing (hold presents to a
   steady beat the card can keep) and the card's own load, not the submitting thread.
3. The woken-not-running delays (helper threads that spin, `VICTORY_PASSES_HOT`, thread priorities) and
   the title threads' `VirtualProtect` time are next, each with a pair of runs.
4. A mend is kept with a pair of runs in which the longest frame of a second comes down, not the mean
   alone, with every present's times beside it.
