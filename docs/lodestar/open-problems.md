# Open problems

What is known of each, and what is not. Runs are of the title's opening cutscene and first room with ray
tracing on the PC named in [memory.md](memory.md).

## A lost device in the meshlet-culling compute program

In 5 of 74 three-minute release runs on one day and 1 of 39 on the two days after: the card stands in an indirect dispatch of one of the title's two meshlet-culling
compute programs (the one for skinned meshes or the other) and the device is removed (0x887A0006). With
`VICTORY_CRUMBS=1` the log names the list, the operation and the pipeline.

- The fault report (`VICTORY_D3D12_DRED=faults`, which works in the release build) showed no page fault in
  the one loss it was on for: the card did not read memory that was gone; the dispatch did not come back.
  The culling programs take loop bounds and view-heap indices from data (instance records).
- A dynamic view slot that a list gave back used to keep its descriptor for up to half a minute while the
  memory it named was released; a trial that leaves such slots pointing at released memory
  (`VICTORY_TRIAL_DANGLE=1`, never for play) lost the device in the same program once in six runs. Slots
  given back are made null now. The loss did not go away with it.
- Two settings each lost the device in one run and not in five later ones: `VICTORY_WINDOW_GROW=1`,
  `VICTORY_SHARED_POOL_MOST_MB=8`. Not understood; both are off.
- It needs no reuse of window memory: the last loss was with the window stock off.

Not known: what the program reads that makes it run without end.

## A character's head with wrong texels

In about one run of six of the opening cutscene a character's face and neck are white with pale stripes
for a whole shot while the arms are right; at other times skin flickers to black for a moment.

What the logs and the saved op lists show: the title copies block-compressed texels from texture to
texture on the card all the time (it moves textures and puts them together there), and then places texture
views inside the memory those copies wrote. The layer fills a placed view from title memory, and a copy
made on the card never wrote there. Upstream handles a view at the same address and of the same shape (it
reads the host's copy) and one at the same address and of the same block size (it is seeded from it); a
view at another offset inside that memory is only reported: `texture.rs` `placed_in_host_written`, the log
line "a placed texture view lies in the memory of a texture the host copied into: it is filled from title
memory, which the copy never reached". Those lines come in the seconds the flicker is seen.

The way that would mend the class: make the title's memory hold what the card's copy wrote. Where both
textures are the title's and of one layout, the bytes of the level can be copied in title memory too; where
the source is a target the card rendered, a read back and the tiling of `texback.rs` (it is there for
textures shaders write that the title reads). Not done.

`tools/lodestar/frame_sheet.py` lays saved frames out as a sheet; a detector that looks for pixels going
black for one frame (`black_pops.py`) finds camera cuts and figures passing the camera, not this.

## "A host command list did not close"

Four runs in one day ended at one instant of the opening cutscene (the title's clock at 87 s), in a list of
the title's with copies and no draw. The host says of a refused command only that the list holds one, when
the list is closed.

Mended by reading the code: texture copies, copies into views placed over a copy's destination,
read-backs and resolves passed the title's subresource numbers to host copies that hold fewer levels
(`list.rs` `host_sub`, `copy_levels_held`); guards leave out what the host would refuse and log it
(`copy_refusal`, `texture.rs` `copy_fits`). **Not confirmed as the cause**: the counters of those paths
(`list.rs` `copies_line`) stayed at zero through every pass of the cutscene that counted them, and no guard
has fired. The failure has not come back in about 30 passes of the cutscene, which at the rate seen before
(four in about 25) would be unlikely by chance: something changed. Which change did it is not known.

From now on such a list says what the title's calls recorded into it (`host.rs` `HostList::did`): the
kinds, and the last 24 with their numbers. Read that line first.

## Frames that are uneven

[even-frames.md](even-frames.md).
