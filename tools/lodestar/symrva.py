r"""Names code addresses of a program by its PDB, through Windows' own dbghelp.dll (nothing to install).

    python -I symrva.py <exe> <rva hex> [<rva hex> ...]      rva: the address less the program's base in memory
    python -I symrva.py <exe> --name <symbol name>           the reverse, to try it out
    python -I symrva.py <exe> --text <file>                  names every "+0x<rva>" in a text and prints the text

The PDB is looked for beside the exe. For the lines of the layer's diagnostics that print return addresses as
"+0x<rva>" (2026-12-01: where our heap's blocks of 64 KiB to 1 MiB are made).
"""
import ctypes
import ctypes.wintypes as wt
import os
import re
import sys

dbghelp = ctypes.WinDLL("dbghelp", use_last_error=True)
BASE = 0x1_4000_0000


class SymbolInfo(ctypes.Structure):
    _fields_ = [
        ("SizeOfStruct", wt.ULONG), ("TypeIndex", wt.ULONG), ("Reserved", ctypes.c_ulonglong * 2),
        ("Index", wt.ULONG), ("Size", wt.ULONG), ("ModBase", ctypes.c_ulonglong), ("Flags", wt.ULONG),
        ("Value", ctypes.c_ulonglong), ("Address", ctypes.c_ulonglong), ("Register", wt.ULONG),
        ("Scope", wt.ULONG), ("Tag", wt.ULONG), ("NameLen", wt.ULONG), ("MaxNameLen", wt.ULONG),
        ("Name", ctypes.c_wchar * 1024),
    ]


class Line(ctypes.Structure):
    _fields_ = [
        ("SizeOfStruct", wt.DWORD), ("Key", ctypes.c_void_p), ("LineNumber", wt.DWORD),
        ("FileName", ctypes.c_wchar_p), ("Address", ctypes.c_ulonglong),
    ]


dbghelp.SymInitializeW.argtypes = [wt.HANDLE, wt.LPCWSTR, wt.BOOL]
dbghelp.SymSetOptions.argtypes = [wt.DWORD]
dbghelp.SymLoadModuleExW.restype = ctypes.c_ulonglong
dbghelp.SymLoadModuleExW.argtypes = [wt.HANDLE, wt.HANDLE, wt.LPCWSTR, wt.LPCWSTR, ctypes.c_ulonglong, wt.DWORD, ctypes.c_void_p, wt.DWORD]
dbghelp.SymFromAddrW.argtypes = [wt.HANDLE, ctypes.c_ulonglong, ctypes.POINTER(ctypes.c_ulonglong), ctypes.POINTER(SymbolInfo)]
dbghelp.SymFromNameW.argtypes = [wt.HANDLE, wt.LPCWSTR, ctypes.POINTER(SymbolInfo)]
dbghelp.SymGetLineFromAddrW64.argtypes = [wt.HANDLE, ctypes.c_ulonglong, ctypes.POINTER(wt.DWORD), ctypes.POINTER(Line)]

HANDLE = wt.HANDLE(0x5157)  # any value: symbols are loaded by path, no process is read


def load(exe):
    # SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS off | SYMOPT_LOAD_LINES
    dbghelp.SymSetOptions(0x2 | 0x10)
    if not dbghelp.SymInitializeW(HANDLE, os.path.dirname(os.path.abspath(exe)), False):
        raise OSError(f"SymInitialize failed: {ctypes.get_last_error()}")
    base = dbghelp.SymLoadModuleExW(HANDLE, None, os.path.abspath(exe), None, BASE, os.path.getsize(exe), None, 0)
    if not base:
        raise OSError(f"SymLoadModuleEx failed: {ctypes.get_last_error()}")
    return base


def name(base, rva):
    info = SymbolInfo()
    info.SizeOfStruct = 88  # sizeof(SYMBOL_INFOW) with its one-character name
    info.MaxNameLen = 1023
    off = ctypes.c_ulonglong(0)
    if not dbghelp.SymFromAddrW(HANDLE, base + rva, ctypes.byref(off), ctypes.byref(info)):
        return f"+{rva:#x}"
    text = f"{info.Name}+{off.value:#x}"
    line, disp = Line(), wt.DWORD(0)
    line.SizeOfStruct = ctypes.sizeof(Line)
    if dbghelp.SymGetLineFromAddrW64(HANDLE, base + rva, ctypes.byref(disp), ctypes.byref(line)) and line.FileName:
        text += f" ({line.FileName.replace(chr(92), '/').split('/crates/')[-1]}:{line.LineNumber})"
    return text


def main(argv):
    exe, rest = argv[0], argv[1:]
    base = load(exe)
    if rest and rest[0] == "--name":
        info = SymbolInfo()
        info.SizeOfStruct = 88  # sizeof(SYMBOL_INFOW) with its one-character name
        info.MaxNameLen = 1023
        if not dbghelp.SymFromNameW(HANDLE, rest[1], ctypes.byref(info)):
            print(f"not found: {rest[1]} (error {ctypes.get_last_error()})")
            return 1
        rva = info.Address - base
        print(f"{rest[1]} is at +{rva:#x}; back: {name(base, rva)}")
        return 0
    if rest and rest[0] == "--text":
        with open(rest[1], encoding="utf-8", errors="replace") as f:
            text = f.read()
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        print(re.sub(r"\+0x([0-9a-f]+)", lambda m: name(base, int(m.group(1), 16)), text))
        return 0
    for r in rest:
        print(f"+{int(r, 16):#x}  {name(base, int(r, 16))}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
