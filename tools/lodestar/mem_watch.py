r"""Samples Windows' memory counters beside bench runs, every 2 s, into logs\mem_<name>.csv: to tell a run that
is slow because the PC pages or zeroes memory from one that is slow by itself (2026-12-01: one first-room run
of the re-based build copied title memory at half its rate with its helper threads 73 % in the kernel).

    python -I mem_watch.py <name> <seconds>

Columns: time; RAM available MB; commit left MB; system-wide per second: page faults, transition faults,
demand-zero faults, pages read from disk; and of the largest victory.exe: private MB, working set MB, page
faults per second. (typeperf's counter names are localised on a non-English Windows, so the numbers are read from
NtQuerySystemInformation and GetProcessMemoryInfo directly.)
"""
import csv
import ctypes
import ctypes.wintypes as wt
import io
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ntdll = ctypes.WinDLL("ntdll")
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)


class MemoryStatus(ctypes.Structure):
    _fields_ = [
        ("length", ctypes.c_ulong), ("load", ctypes.c_ulong),
        ("total_phys", ctypes.c_ulonglong), ("avail_phys", ctypes.c_ulonglong),
        ("total_page", ctypes.c_ulonglong), ("avail_page", ctypes.c_ulonglong),
        ("total_virtual", ctypes.c_ulonglong), ("avail_virtual", ctypes.c_ulonglong),
        ("avail_extended", ctypes.c_ulonglong),
    ]


class Counters(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD), ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


kernel32.OpenProcess.restype = wt.HANDLE
kernel32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
psapi.GetProcessMemoryInfo.argtypes = [wt.HANDLE, ctypes.POINTER(Counters), wt.DWORD]


def system():
    """(page faults, transition faults, demand-zero faults, pages read) since the system started."""
    buf = (ctypes.c_ubyte * 1024)()
    got = ctypes.c_ulong(0)
    # SystemPerformanceInformation = 2: after four 64-bit counters and three 32-bit ones come AvailablePages,
    # CommittedPages, CommitLimit, PeakCommitment, PageFaultCount, CopyOnWriteCount, TransitionCount,
    # CacheTransitionCount, DemandZeroCount, PageReadCount (32-bit each, from byte 44).
    if ntdll.NtQuerySystemInformation(2, buf, len(buf), ctypes.byref(got)) != 0:
        return (0, 0, 0, 0)
    word = lambda at: int.from_bytes(bytes(buf[at:at + 4]), "little")
    return (word(60), word(68), word(76), word(80))


def games():
    out = subprocess.run(["tasklist", "/fi", "imagename eq victory.exe", "/fo", "csv", "/nh"], capture_output=True, text=True).stdout
    return [int(row[1]) for row in csv.reader(io.StringIO(out)) if len(row) > 1 and row[1].isdigit()]


def process(pid):
    """(private MB, working set MB, page faults since its start) of a process, or None."""
    handle = kernel32.OpenProcess(0x1000 | 0x0010, False, pid)  # QUERY_LIMITED_INFORMATION | VM_READ
    if not handle:
        return None
    try:
        c = Counters()
        c.cb = ctypes.sizeof(Counters)
        if not psapi.GetProcessMemoryInfo(handle, ctypes.byref(c), c.cb):
            return None
        return (c.PrivateUsage >> 20, c.WorkingSetSize >> 20, c.PageFaultCount)
    finally:
        kernel32.CloseHandle(handle)


def main(name, seconds):
    path = os.path.join(HERE, "logs", f"mem_{name}.csv")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    began = time.time()
    before, was = system(), {}
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write("time,avail_mb,commit_left_mb,faults_s,transition_s,demand_zero_s,pages_read_s,game_private_mb,game_ws_mb,game_faults_s\n")
        while time.time() - began < seconds:
            time.sleep(2.0)
            s = MemoryStatus()
            s.length = ctypes.sizeof(MemoryStatus)
            kernel32.GlobalMemoryStatusEx(ctypes.byref(s))
            now = system()
            rate = [((b - a) & 0xFFFFFFFF) // 2 for a, b in zip(before, now)]
            before = now
            best = None
            for pid in games():
                p = process(pid)
                if p and (best is None or p[0] > best[1][0]):
                    best = (pid, p)
            game = ("", "", "")
            if best:
                pid, (private, ws, faults) = best
                game = (private, ws, ((faults - was.get(pid, faults)) & 0xFFFFFFFF) // 2)
                was = {pid: faults}
            f.write(f"{time.strftime('%H:%M:%S')},{s.avail_phys >> 20},{s.avail_page >> 20},{rate[0]},{rate[1]},{rate[2]},{rate[3]},{game[0]},{game[1]},{game[2]}\n")
            f.flush()


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    main(sys.argv[1], float(sys.argv[2]))
