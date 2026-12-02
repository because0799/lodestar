# Memory: where it is, the rule, what was done and what is left

The console gives the title 16 GB for the CPU and the GPU together. On a PC with a card of its own every
byte the card reads exists at least twice (the title's memory and the card's), and the layer added copies
of its own between the two. This note is the account of one scene and the order of work.

PC: GeForce RTX 5080 (16 GB), Ryzen 7 9800X3D, 64 GB of RAM. Scene: the title's first room with its ray
tracing on, 1920x1080, three minutes.

## What is measured, and how

- **RAM the game holds** is the process's working set (the PC's free RAM falls by as much). Not its
  private bytes: Windows counts the card's memory, as the driver maps it into the process, among them
  (about 13.7 GB of write-combined regions that are not in RAM).
- **The card** is "the card's own in use" as the system counts it for the process.
- Tools: `tools/lodestar/mem_watch.py` (the system's counters beside a run), the diagnostics build's
  lines "memory, host objects in the book by kind" and "memory in blocks of 64 MiB by pool",
  `VICTORY_HEAP_SITES=1` (whose the layer's heap blocks are), "new memory waited for ..., by where they are
  asked for", `tools/lodestar/symrva.py` (names code addresses).

## Where it was (before the work of this fork)

One run taken apart, at 29.8 GB of RAM; runs of that state held 29.8 to 30.7 GB.

| | GB | Whose | Can it go |
| --- | --- | --- | --- |
| **RAM** | **29.8** | | |
| the title's pools | about 4 | the title | no |
| the title's page pool (textures, meshes as the title holds them) | 5.7 | the title | only out of RAM (cold pages), not out of commit |
| windows of title memory, the CPU's side (868 of 6 MiB) | 5.1 | second copy | yes: one copy in card memory the CPU maps; finer windows |
| heap segments | 4.7 | the layer 1.8, the driver and the runtime 2.9 | partly: fewer host objects |
| ray-tracing arenas: title-side pages 1.7, the CPU's side 1.8 | 3.5 | title / second copy | the CPU's side: yes |
| the driver's shader cache file in RAM | 2.2 | the driver | not ours |
| title buffers, the CPU's side | 1.3 | second copy | yes: as the windows |
| staging of textures, send buffers, list scratch, audio, smaller | about 3 | caches | partly |
| **The card** | **13.7** | | |
| texture blocks (3.5 of which 1.6 free in holes) | 3.5 | | the holes: yes |
| render targets | 2.1 | | no |
| windows 2.4, arenas 1.8, title buffers 1.3 | 5.5 | third / second copies | the windows: finer; arenas: only what is read |
| the rest and the driver's | 2.6 | | not named yet |

## The rule

Every byte the card reads lives once outside the title's own memory: on the card. A CPU's side of it is a
loan for the time of a fill, not a second home. What the layer keeps besides is bounded stock (lists,
scratch, staging) that goes back when the burst that needed it is over. Nothing is sized by how much RAM
the PC has free: what other programs hold must not change how the game runs.

## Done

| What | Gain |
| --- | --- |
| The room kept for render targets settles; the card's rule lets idle mapped copies go again; the look for textures to let go asks a part of them; slot eviction waits after an empty pass | the frame of 110-140 ms every 1.5 s is gone; 1 GB of idle texture copies go after a cutscene |
| Lists' step vectors on loan from a common stock | the layer's heap 2.5 to 1.8 GB and flat (step vectors alone grew to 1.9 GB in 2.5 minutes at a street) |
| Staging buffers for one upload in blocks of their own | staging blocks 960 to 384 MB |
| The card buffers of placed constants from the lists' stock | new memory waited for 31,000 to 13,000 times a run (10.4 to 4.7 s) |
| Command allocators shared between host lists (`host/allocs.rs`; `VICTORY_ALLOCATOR_SHARE=0`) | 112 allocators for 2,100 lists: 1.3 to 1.6 GB of RAM with ray tracing (0.55 without), the frame 1.2 to 2.4 ms shorter; measured three times |
| Dynamic view slots made null when their lists give them back (`VICTORY_NULL_RELEASED=0`) | no cost that shows; a slot given back no longer names memory given back |
| Texture reads of more than 4 MiB borrow a buffer (`VICTORY_READ_STOCK=0`) | each thread kept one of 16 to 48 MB: about 0.2 GB of heap |
| Retired objects released by a thread of their own (`VICTORY_BURY_ASIDE=0`) | two million releases a second off the thread that lands flights |
| The CPU sides of windows that went kept for the next windows (`VICTORY_WINDOW_STOCK`, 48 buffers; 0: none) | a third fewer window buffers made on the recording threads; see `even-frames.md` for what it does to the frames |
| A ray-tracing arena is its copy's CPU side (`VICTORY_ARENA_OWN=0`: twice, as before) | 28 arenas of 64 MiB: 1.8 GB of RAM (29.18 to 27.37 GB held in two pairs of runs; memory shared with the card 9.89 to 8.00 GB), the frame's time the same |

How the arena cut works: an arena is memory of the layer's that holds, for each 64 KiB page of title
memory a ray-tracing shader reads by address, the page as it was last taken. Its host copy had a CPU side
of the same 64 MiB, which the refresh compared with the arena word by word to find the dwords the arena's
keeper had just found. Now the copy borrows the arena as its CPU side, no refresh copies or asks anything
for it, and the keeper notes the dwords for the card as it puts them in (`memory.rs` `arena_own`,
`shadow.rs` `by_address(.., own)`, `Shadow::put_own`).

After all of it the same room holds about **27.4 GB of RAM and 12.9 GB of the card**.

## Tried and put aside

- `VICTORY_WINDOW_GROW=1` (windows no longer than asked): 0.8 GB less RAM, 0.9 GB less of the card, the
  picture right; one run lost the device, five later ones did not. Off.
- `VICTORY_SHARED_POOL_MOST_MB=8` (the 6 MiB windows as pieces of 64 MiB blocks): 3 GB MORE RAM. Off.
- Windows in card memory the CPU maps (`VICTORY_WINDOWS_BAR_MB=4096`): 2.2 GB less RAM, but 14 of 45 seconds
  with a frame over 100 ms (each window a new allocation of card memory, waited for), and the card is full.
- The CPU sides as plain memory (`VICTORY_CARD_CPU_HEAP=1`): it moves 4.65 GB from memory shared with the
  card to private bytes and the RAM held rises by 0.55 GB. Nothing is saved.
- The title's memory in place (no copy at all): the card reads and writes the PC's memory far too slowly
  (5 frames a second). Not a way on a card of its own.

## What is left, by size

| GB | What | Way |
| --- | --- | --- |
| 9.7 | the title's own pools and page pool | not ours (only out of RAM, with a read watch: research) |
| 5.1 | windows' CPU sides | for windows that have a card side and that shaders only read, the CPU side is a stop on the way: send from title memory itself |
| 3.1 | heap segments not ours (driver, runtime) | fewer host objects |
| 2.2 | the driver's shader cache file in RAM | not ours |
| 1.7 | ray-tracing arenas | |
| 1.5 | our heap | translated shader bytes 141 MB and pipelines' creation streams 86 MB could go once a pipeline is made; decompression scratch 78 MB |
| 1.3 | title buffers' CPU sides | as the windows |
