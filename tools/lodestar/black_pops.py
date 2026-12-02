"""Looks through the frames the layer saved in a diagnostics run for pixels that go black for one saved
frame and come back (a flicker to black). It finds camera cuts and figures passing the camera more than
flicker: look at sheets of the frames it names (frame_sheet.py) before believing it.

    python black_pops.py <tag> [<tag> ...]        (plain python: it needs PIL and numpy, which -I hides)

For each run's folder caps\\cap_<tag> (beside this file) the saved frames are taken in order (one of every 16 the game
drew). A pixel "pops" in a frame if it is dark there (luma under 24) while it was bright (over 70) in the
saved frame before AND in the one after, and those two are alike there (within 40): a cut of the camera
changes both neighbours, a flicker changes one frame. Prints the frames with the most such pixels, and how
many frames have more than 0.5 % of the picture popping.
"""
import os
import re
import sys

import numpy as np
from PIL import Image

sys.stdout.reconfigure(encoding="utf-8")
HERE = os.path.dirname(os.path.abspath(__file__))


def luma(path):
    image = Image.open(path).convert("L")
    return np.asarray(image, dtype=np.int16)


def look(tag):
    folder = os.path.join(HERE, "caps", "cap_" + tag)
    # (The layer saves other pictures beside the frames, frame-<n>-<i>-<what>.png: only frame-<n>.png are frames.)
    numbers = sorted(int(m.group(1)) for m in (re.fullmatch(r"frame-(\d+)\.png", name) for name in os.listdir(folder)) if m)
    frames = [(n, os.path.join(folder, f"frame-{n}.png")) for n in numbers]
    found = []
    before = now = None
    for i, (n, path) in enumerate(frames):
        try:
            after = luma(path)
        except Exception as error:  # a frame cut short when the run ended
            print(f"  {path}: {error}")
            continue
        if before is not None and now is not None and before.shape == now[1].shape == after.shape:
            number, picture = now
            pops = (picture < 24) & (before > 70) & (after > 70) & (np.abs(before - after) < 40)
            share = float(pops.mean())
            if share > 0:
                found.append((share, number))
        if now is not None:
            before = now[1]
        now = (n, after)
    found.sort(reverse=True)
    many = [f for f in found if f[0] > 0.005]
    print(f"{tag}: {len(frames)} frames saved; {len(many)} with more than 0.5 % of the picture going black for one saved frame")
    for share, number in found[:12]:
        print(f"  frame-{number}.png: {share * 100:.2f} %")


if not sys.argv[1:]:
    sys.exit(__doc__)
for tag in sys.argv[1:]:
    look(tag)
