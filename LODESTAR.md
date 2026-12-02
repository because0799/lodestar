# Lodestar

A fork of [VIctory on NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) taken at its commit
`41adb551` (2026-11-29): the layer that translates a recompiled Xbox Series title's Direct3D 12.X to
Direct3D 12 on a PC. Everything in [README.md](README.md) still applies: how to run it, your own dump of
the title, the settings, the troubleshooting. Nothing of the title is in this repository, and nothing of it
ever will be ([docs/asset-policy.md](docs/asset-policy.md)).

The name: the console has 16 GB of memory for the CPU and the GPU together, and that figure is the star
this fork steers by. The work here is about **memory** and **steady frames** on a PC with a 16 GB card.

Measured on one PC: GeForce RTX 5080 (16 GB), Ryzen 7 9800X3D, 64 GB of RAM, Windows 11; the title rendered
at 1920x1080 with its own ray tracing on, no DLSS, no frame generation. A figure is given only where a run
showed it, and what is not known is said so.

## What this fork changes

All of it is on by default but the last line. A line with a switch names the one that takes it away again
(an environment variable, or a line `NAME=value` in `victory-settings.txt`); the others have none.

| Change | Switch | What a run showed |
| --- | --- | --- |
| The sweep that looked for idle textures stalled a frame every second and a half; it now asks a part of the list each time, the room kept for render targets settles, and the card's rule lets idle mapped copies go again | | the frame of 110-140 ms every 1.5 s is gone |
| Command allocators are shared between host command lists (`host/allocs.rs`) | `VICTORY_ALLOCATOR_SHARE=0` | 112 allocators for 2,100 lists: 1.3-1.6 GB less RAM, the frame 1.2-2.4 ms shorter |
| A ray-tracing arena (title memory read by address) is its host copy's CPU side: held once in RAM, not twice | `VICTORY_ARENA_OWN=0` | 1.8 GB less RAM (29.2 to 27.4 GB held), the frame's time the same |
| The CPU sides of windows of title memory that go are kept for the next windows of their size | `VICTORY_WINDOW_STOCK=0` | a frame of 75-95 ms once a second is gone, the mean frame 6-11 ms shorter |
| Lists' step vectors are lent from a common stock | | the layer's own heap stopped growing (2.5 to 1.8 GB; 1.5 GB after the later changes) |
| Staging for one upload comes from blocks of its own; the card buffers of placed constants from the lists' stock | | staging blocks 960 to 384 MB; new memory waited for 31,000 to 13,000 times a run |
| Texture reads of more than 4 MiB borrow a buffer | `VICTORY_READ_STOCK=0` | about 0.2 GB of heap |
| Objects let go are released by a thread of their own (the idea of [foxhound](https://github.com/readmet3xt-lab/foxhound)) | `VICTORY_BURY_ASIDE=0` | two million releases a second off the thread that lands flights |
| Dynamic view slots that a list gives back are made null | `VICTORY_NULL_RELEASED=0` | a slot no longer names memory that was given back |
| Texture copies, read-backs and resolves name a texture's levels as the host copy holds them; a copy the host would refuse is left out and written to the log | | mended by reading the code; not shown to be what ended runs with "a host command list did not close" (see the open problems) |
| A host command list that does not close says what the title's calls recorded into it | | the log names the kinds of commands and the last 24 with their numbers |
| The fault report of a lost device works in the release build (off unless asked for) | `VICTORY_D3D12_DRED=faults` turns it on | |

Ported from an earlier fork of ours onto this base: the ray-tracing page budget and its recycling
(`VICTORY_RT_FAULT_MB`, `VICTORY_BVH_FAULTS`), note areas per structure-builder program, the miss log
(`VICTORY_BVH_MISSES`), the followed builder programs (`VICTORY_BVH_FOLLOW`); the ambient light's hold and
alpha (`VICTORY_AMBIENT_HOLD`, `VICTORY_AMBIENT_ALPHA`); the submitting thread's priority and the locks'
spin (`VICTORY_SUBMIT_PRIORITY`, `VICTORY_LOCK_SPIN_US`); breadcrumbs of our own that name the command a
lost device stood in (`VICTORY_CRUMBS`); saved frames without op lists (`VICTORY_CAPTURE_OPS=0`).

## Where the memory is

First room of the title with ray tracing, after the changes above:

| | GB |
| --- | --- |
| **RAM the game holds** (its working set) | **27.4** |
| the title's own pools and page pool | 9.7 |
| windows of title memory, the CPU's side | 5.1 |
| heap segments that are not ours (the driver, the runtime) | 3.1 |
| the driver's shader cache file in RAM | 2.2 |
| ray-tracing arenas | 1.7 |
| our heap | 1.5 |
| title buffers, the CPU's side | 1.3 |
| **The card** | **12.9** |

Before this fork's work the same room held about 30 GB of RAM (29.8 to 30.7 in single runs). The console's
16 GB is far: more than half of what is left is the title's own memory and the card's copy of it. The
account, the rule the manager follows and what was tried and put aside are in
[docs/lodestar/memory.md](docs/lodestar/memory.md).

## Frames

In that room the card is the wall: in the diagnostics build's timeline it works 38 of every 41 ms (that
build's frames are longer than the release build's), so the frame rate there is the card's, and
whatever else draws on the card (another 3D program, a browser playing video) makes the frames longer and
uneven. A typical frame is 34 to 37 ms; one frame in eight is over 43 ms, and long and short frames come in
pairs. What was measured, with what, and what is not known yet:
[docs/lodestar/even-frames.md](docs/lodestar/even-frames.md).

## Open problems

- **A lost device, in 5 of 74 three-minute runs on one day and 1 of 39 on the two days after.** The card stands in
  an indirect dispatch of the title's meshlet-culling compute program and does not come back (0x887A0006);
  the fault report shows no page fault. The cause is not known.
- **A character's head with wrong texels, in about one run of six of the opening cutscene.** The title
  copies block-compressed texels from texture to texture on the card and then places texture views inside
  the memory those copies wrote; such a view is filled from title memory, where the copy never wrote.
  Upstream handles a view of the same address and shape; a view at another offset is only reported.
- **"A host command list did not close"** in the opening cutscene, four runs in one day. It has not come
  back since, but the paths mended for it were found by reading and no run has yet shown them taken: which
  change made the difference is not known. The next occurrence says what the list held.

Details: [docs/lodestar/open-problems.md](docs/lodestar/open-problems.md).

## Building and testing

As upstream: Rust from `rust-toolchain.toml`, on Windows with the MSVC tools.

```
cargo build --release -p victory
cargo test --release -p victory-gpu --lib
```

The program this builds is `target\release\victory.exe`; run it as upstream's README says (its release
download and its `git clone` line fetch upstream's program, not this one).

What does not pass, and whose it is. This fork leaves the files whose checks fail as upstream has them,
and at the base commit some of upstream's own checks fail. Checked on the PC above (the build, the release
tests of `victory-gpu` and the policy from a fresh clone of this repository; the workspace tests and
clippy in the working tree it was made from):

- `cargo test --release -p victory-gpu --lib`, the crate this fork changes: all pass but one, which fails
  upstream too (`shader_cache::tests::every_switch_of_the_translator_is_in_the_key`: a switch the
  translator no longer reads is still on its list). Four more can fail when the whole suite runs and pass
  alone: two that time threads (`host::card_steps::tests::places_written_after_sending_are_learned`,
  `watch::tests::a_late_fault_leaves_the_guard_taken_since`) and two that set the same environment
  variables of the one test process (`host::menu::tests::a_change_is_saved_at_once_however_the_game_was_started`,
  `host::menu::tests::gray_shadow_lift_is_live_and_saved_as_a_percentage`).
- `cargo test --workspace`: besides those, three tests of `victory-formats` fail
  (`bcpack::tests::oracle_parity_*`: upstream's commit `f9de61c5` changed how the decoder reads BC7
  dictionary indices, and the reference decoder the tests compare with still reads them the old way), and
  on this PC eight of `victory-shader` fail in their runs on Windows' software adapter (WARP of Windows 11
  build 28000; four of them differ from the reference by one unit in the last place of a float), and
  xtask's `policy::tests::repository_passes_policy`, for the file named under `cargo xtask policy` below.
  This fork changes none of those crates.
- `cargo clippy --workspace --all-targets`: 35 notes on upstream's lines (40 with `--all-features`), none
  on a line this fork wrote; with `-D warnings`, as upstream's CI runs it, it fails.
- `cargo xtask policy`: one file of upstream's is over the limit for hex literals in a row
  (`crates/victory-loader/src/heap_sites/frame_users.rs`, a generated table of offsets and digests).

So upstream's CI workflow is kept with its steps as they are but is started by hand (the Actions tab): on
every push it would mark every commit failed for reasons that are upstream's to settle.

## Tools

[tools/lodestar](tools/lodestar) holds the small programs the measurements were read with: every frame's
time from a run (`frame_series.py`), what the frames of a timeline are made of (`tl_frames.py`), contact
sheets of saved frames (`frame_sheet.py`), who else draws on the card (`gpu_watch.ps1`), the memory
counters beside a run (`mem_watch.py`), names for code addresses (`symrva.py`).

## Credits and licence

This is upstream's work with ours on top: [VIctory on NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA)
and the projects it names in its README. The release thread is foxhound's idea, written anew from its
description. GPL-3.0-or-later, as upstream: see [LICENSE](LICENSE).
