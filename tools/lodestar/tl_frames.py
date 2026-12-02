"""What long frames are made of, from the timeline's text summary:

    python -I tl_frames.py <summary.txt> [<summary.txt> ...]

The diagnostics build's VICTORY_TIMELINE writes, for each frame it recorded, "frame of N ms ...: the chain it
came out of, by cause" and under it lines "<ms>  <cause>". This reads them, joins causes that differ only by
a thread's number, and prints: each frame's length with its largest causes; then, for the frames over 1.3
times the median against the others, the mean of every cause and what the long ones have more of.
"""
import re
import statistics
import sys

sys.stdout.reconfigure(encoding="utf-8")
HEAD = re.compile(r"^frame of ([\d.]+) ms")
ROW = re.compile(r"^\s+([\d.]+) ms\s+(.*)$")


def cause(text):
    text = text.strip()
    m = re.match(r'outside our spans on \d+ "([^"]+)"', text)
    if m:
        return "outside our spans on " + re.sub(r"-\d+$", "-N", m.group(1))
    if text.startswith("outside our spans on"):
        return "outside our spans on a thread of the title's"
    return re.sub(r"\b\d{3,}\b", "N", text)


def read(path):
    frames, now = [], None
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            head = HEAD.match(line)
            if head:
                now = (float(head.group(1)), {})
                frames.append(now)
                continue
            if not line.strip():
                # (A frame's rows end at the first empty line; other tables follow the last frame.)
                now = None
                continue
            row = ROW.match(line)
            if row and now is not None:
                name = cause(row.group(2))
                now[1][name] = now[1].get(name, 0.0) + float(row.group(1))
    return [f for f in frames if f[0] >= 2.0]


def look(path):
    frames = read(path)
    if not frames:
        print(path, ": no frames")
        return
    lengths = [f[0] for f in frames]
    median = statistics.median(lengths)
    print(f"{path}: {len(frames)} frames, median {median:.1f} ms, longest {max(lengths):.1f}, shortest {min(lengths):.1f}")
    for i, (length, causes) in enumerate(frames):
        top = sorted(causes.items(), key=lambda kv: -kv[1])[:5]
        mark = " LONG" if length > 1.3 * median else ""
        print(f"  {i:3d} {length:6.1f} ms{mark}: " + "; ".join(f"{ms:.1f} {name}" for name, ms in top))
    long = [f for f in frames if f[0] > 1.3 * median]
    rest = [f for f in frames if f[0] <= 1.3 * median]
    if not long or not rest:
        return
    names = set()
    for _, causes in frames:
        names.update(causes)
    mean = lambda group, name: sum(c.get(name, 0.0) for _, c in group) / len(group)
    rows = sorted(((mean(long, n) - mean(rest, n), mean(long, n), mean(rest, n), n) for n in names), reverse=True)
    print(f"  the {len(long)} long frames (mean {statistics.fmean(f[0] for f in long):.1f} ms) against the {len(rest)} others "
          f"(mean {statistics.fmean(f[0] for f in rest):.1f} ms): what the long ones have more of")
    for more, a, b, name in rows[:14]:
        if more > 0.15:
            print(f"    +{more:5.1f} ms  ({a:5.1f} against {b:5.1f})  {name}")
    for more, a, b, name in rows[-5:]:
        if more < -0.3:
            print(f"    {more:6.1f} ms  ({a:5.1f} against {b:5.1f})  {name}")


for path in sys.argv[1:]:
    look(path)
