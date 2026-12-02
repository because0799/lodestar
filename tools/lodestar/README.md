# Measuring tools

Small programs the figures in [LODESTAR.md](../../LODESTAR.md) and [docs/lodestar](../../docs/lodestar) were
read with. They need Python 3 (`frame_sheet.py` and `black_pops.py` also Pillow and NumPy) and Windows.
Each looks for its input beside itself: logs in `logs\`, saved frames in `caps\cap_<name>\`. Copy the
tools next to those folders, or the folders next to the tools.

| Tool | What it reads | What it says |
| --- | --- | --- |
| `frame_series.py <name> [from s] [to s]` | `logs\frames_<name>.csv`, written by a run with `VICTORY_BENCH_CSV=<file>` | of the last 60 s unless told: percentiles of the frame times, how the long frames are spread, whether a long frame is paid back by the next, whether they come at a beat |
| `frame_series.py --log <name>` | `logs\log_<name>.log` of a diagnostics run | the same from the log's "each (0.1 ms)" lines |
| `tl_frames.py <summary.txt>` | the text summary the diagnostics build writes with `VICTORY_TIMELINE=<s>+<s>,<frames>,<file>` | each frame's length with its largest causes, and what the long frames have more of |
| `frame_sheet.py <name> <first> <last> [every] [columns] [out.png]` | frames saved with `VICTORY_CAPTURE=<folder>` (diagnostics) | a contact sheet of them, numbered, into `caps\sheet_<name>_<first>_<last>.png` unless told |
| `black_pops.py <name>` | the same frames | frames in which pixels go black for one saved frame; it finds camera cuts too |
| `gpu_watch.ps1 <name> [seconds]` | Windows' GPU counters | who else draws on the card while a run is measured, into `logs\gpu_<name>.csv`; it makes `.gpu_watch_on` beside itself and ends when that file is removed |
| `mem_watch.py <name> <seconds>` | Windows' memory counters | available RAM, commit, faults and the game's working set every 2 s, into `logs\mem_<name>.csv` |
| `symrva.py <exe> <rva> ...` | the program's PDB | names for the code addresses the diagnostics print as `+0x<rva>` |

A timing run counts only if nothing else drew on the card: with ray tracing the game alone keeps it about
98 % busy.
