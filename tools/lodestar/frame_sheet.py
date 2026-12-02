"""A contact sheet of frames the layer saved in a diagnostics run, to look at many at once:

    python frame_sheet.py <tag> <first> <last> [<every>] [<columns>] [<out.png>]     (plain python: PIL)

Takes the saved frames of caps\\cap_<tag> (beside this file) whose numbers lie in first..last, one of each <every>
(1: all), shrinks each to 426 x 240 with its number written on it, and lays them out in <columns> columns
(4). The sheet goes to <out.png> (default: caps\\sheet_<tag>_<first>_<last>.png), whose path is printed.
"""
import os
import re
import sys

from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
if len(sys.argv) < 4:
    sys.exit(__doc__)
tag, first, last = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
every = int(sys.argv[4]) if len(sys.argv) > 4 else 1
columns = int(sys.argv[5]) if len(sys.argv) > 5 else 4
out = sys.argv[6] if len(sys.argv) > 6 else os.path.join(HERE, "caps", f"sheet_{tag}_{first}_{last}.png")
folder = os.path.join(HERE, "caps", "cap_" + tag)
# (The layer saves other pictures beside the frames, frame-<n>-<i>-<what>.png: only frame-<n>.png are frames.)
numbers = sorted(int(m.group(1)) for m in (re.fullmatch(r"frame-(\d+)\.png", name) for name in os.listdir(folder)) if m)
numbers = [n for n in numbers if first <= n <= last][::every]
W, H = 426, 240
rows = (len(numbers) + columns - 1) // columns
sheet = Image.new("RGB", (W * columns, H * max(rows, 1)), (40, 40, 40))
draw = ImageDraw.Draw(sheet)
for i, n in enumerate(numbers):
    try:
        picture = Image.open(os.path.join(folder, f"frame-{n}.png")).convert("RGB").resize((W, H), Image.LANCZOS)
    except Exception as error:
        print(n, error)
        continue
    x, y = (i % columns) * W, (i // columns) * H
    sheet.paste(picture, (x, y))
    draw.rectangle([x, y, x + 62, y + 14], fill=(0, 0, 0))
    draw.text((x + 3, y + 1), str(n), fill=(255, 255, 0))
sheet.save(out)
print(out, len(numbers), "frames")
