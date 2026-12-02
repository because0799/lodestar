"""How even the frames of a run were, from every present's time:

    python -I frame_series.py <tag> [<from s> [<to s>]]     reads logs\\frames_<tag>.csv (VICTORY_BENCH_CSV)
    python -I frame_series.py --log <tag>                  reads the diagnostics log's lines "each (0.1 ms)"

The CSV has frame,elapsed_ms,frame_ms,draws for every present. Of the frames from <from s> to <to s> of
the file's clock (default: the last 60 s) it prints: the mean, median, 95th and 99th percentile and the
longest; how the long frames (over 1.4 times the median) are spread (the frames between two of them);
whether a long frame is paid back by a short one (the frame after it, and the sum of the two against two
medians: a late present with the work done on time, or more work); whether long frames come at a beat
(counts of the gaps between them); and the series itself around the first long ones.
"""
import os
import re
import statistics
import sys

sys.stdout.reconfigure(encoding="utf-8")
HERE = os.path.dirname(os.path.abspath(__file__))


def from_csv(tag, start, end):
    rows = []
    with open(os.path.join(HERE, "logs", f"frames_{tag}.csv"), encoding="utf-8") as f:
        next(f, None)
        for line in f:
            parts = line.strip().split(",")
            if len(parts) >= 4:
                rows.append((float(parts[1]), float(parts[2]), int(parts[3])))
    if not rows:
        return [], []
    last = rows[-1][0] / 1000
    start = last - 60 if start is None else start
    end = last if end is None else end
    kept = [r for r in rows if start <= r[0] / 1000 <= end]
    print(f"{tag}: {len(rows)} presents in {last:.0f} s; looking at {len(kept)} from {start:.0f} to {end:.0f} s")
    return [r[1] for r in kept], [r[2] for r in kept]


def from_log(tag):
    series = []
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    with open(os.path.join(HERE, "logs", f"log_{tag}.log"), encoding="utf-8", errors="replace") as f:
        for line in f:
            at = line.find("each (0.1 ms): ")
            if at >= 0:
                series.append([int(v) / 10 for v in ansi.sub("", line[at + 15:]).split() if v.isdigit()])
    kept = [t for part in series[-12:] for t in part]
    print(f"{tag}: {sum(len(p) for p in series)} presents in the log's lines; looking at the last {len(kept)}")
    return kept, [0] * len(kept)


def look(times, draws):
    if len(times) < 20:
        print("  too few frames")
        return
    ordered = sorted(times)
    at = lambda q: ordered[round((len(ordered) - 1) * q)]
    median = at(0.5)
    print(f"  mean {statistics.fmean(times):.1f} ms, median {median:.1f}, p95 {at(0.95):.1f}, p99 {at(0.99):.1f}, longest {ordered[-1]:.1f}; "
          f"shortest {ordered[0]:.1f}, p5 {at(0.05):.1f}; standard deviation {statistics.pstdev(times):.1f}")
    for bound in (1.25, 1.4, 1.75, 2.5):
        n = sum(1 for t in times if t > bound * median)
        print(f"  over {bound} medians ({bound * median:.0f} ms): {n} frames, {100 * n / len(times):.1f} %")
    long = [i for i, t in enumerate(times) if t > 1.4 * median]
    if len(long) >= 2:
        gaps = [b - a for a, b in zip(long, long[1:])]
        counts = {}
        for g in gaps:
            counts[g] = counts.get(g, 0) + 1
        most = sorted(counts.items(), key=lambda kv: -kv[1])[:10]
        print(f"  frames from one long frame to the next: median {statistics.median(gaps)}, "
              + ", ".join(f"{g} frames x{n}" for g, n in most))
    # Is a long frame paid back by the next one?
    after = [times[i + 1] for i in long if i + 1 < len(times)]
    pairs = [times[i] + times[i + 1] for i in long if i + 1 < len(times)]
    if after:
        short = sum(1 for t in after if t < 0.8 * median)
        print(f"  the frame after a long one: median {statistics.median(after):.1f} ms ({short} of {len(after)} under 0.8 medians); "
              f"a long frame and the next together: median {statistics.median(pairs):.1f} ms against two medians of {2 * median:.1f}")
    # The work itself: draws of long frames against the rest (0 when the log gave none).
    if any(draws):
        lo = [draws[i] for i in long]
        rest = [d for i, d in enumerate(draws) if i not in set(long)]
        if lo and rest:
            print(f"  draws in a long frame: median {statistics.median(lo):.0f}; in the others: {statistics.median(rest):.0f}")
    # Lag correlation: do lengths repeat at a beat?
    mean = statistics.fmean(times)
    var = sum((t - mean) ** 2 for t in times) or 1.0
    lags = []
    for lag in range(1, 65):
        c = sum((times[i] - mean) * (times[i + lag] - mean) for i in range(len(times) - lag)) / var
        lags.append((c, lag))
    print("  correlation of a frame's length with the one <lag> frames later: "
          + ", ".join(f"{lag}: {c:+.2f}" for c, lag in lags[:6])
          + "; the strongest: " + ", ".join(f"{lag}: {c:+.2f}" for c, lag in sorted(lags, key=lambda x: -abs(x[0]))[:5]))
    for i in long[:3]:
        a, b = max(0, i - 8), min(len(times), i + 9)
        print(f"  around frame {i}: " + " ".join(("[%.0f]" if j == i else "%.0f") % times[j] for j in range(a, b)))


args = sys.argv[1:]
if not args:
    sys.exit(__doc__)
if args[0] == "--log":
    for tag in args[1:]:
        look(*from_log(tag))
else:
    tag = args[0]
    start = float(args[1]) if len(args) > 1 else None
    end = float(args[2]) if len(args) > 2 else None
    look(*from_csv(tag, start, end))
