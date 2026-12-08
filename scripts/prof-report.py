#!/usr/bin/env python3
"""Summarize an A64RV_PROF profile: prof-report.py <profile file> <a64rv ELF> [top]

Host PCs are mapped to the translator's functions through the ELF symbol table."""
import bisect, re, struct, sys
from collections import Counter


def elf_symbols(path):
    d = open(path, "rb").read()
    shoff, = struct.unpack_from("<Q", d, 0x28)
    shentsize, shnum, = struct.unpack_from("<HH", d, 0x3A)
    secs = [struct.unpack_from("<IIQQQQIIQQ", d, shoff + k * shentsize) for k in range(shnum)]
    syms = []
    for s in secs:
        if s[1] != 2:  # SHT_SYMTAB
            continue
        strtab = secs[s[6]]
        for k in range(s[5] // 24):
            name, info, other, shndx, value, size = struct.unpack_from("<IBBHQQ", d, s[4] + k * 24)
            if info & 0xF != 2 or value == 0:  # STT_FUNC
                continue
            o = strtab[4] + name
            nm = d[o:d.index(b"\0", o)].decode()
            syms.append((value, size, demangle(nm)))
    syms.sort()
    return syms


def demangle(n):
    if n.startswith("_R"):  # Rust v0 mangling, roughly: the identifiers in order
        s, out, k = re.sub(r"Cs[0-9A-Za-z]*_", "", n[2:]), [], 0
        while k < len(s):
            m = re.match(r"(\d+)_?", s[k:])
            if m and k + m.end() + int(m.group(1)) <= len(s) and int(m.group(1)) > 0:
                out.append(s[k + m.end():k + m.end() + int(m.group(1))])
                k += m.end() + int(m.group(1))
            else:
                k += 1
        return "::".join(out) or n
    m = re.match(r"_ZN(.*)E$", n)
    if not m:
        return n
    s, parts = m.group(1), []
    while s and s[0].isdigit():
        k = re.match(r"\d+", s).group(0)
        l = int(k)
        parts.append(s[len(k):len(k) + l])
        s = s[len(k) + l:]
    if parts and re.match(r"h[0-9a-f]{16}$", parts[-1]):
        parts.pop()
    return "::".join(parts).replace("$LT$", "<").replace("$GT$", ">").replace("$u20$", " ").replace("..", "::")


def main():
    prof, elf = sys.argv[1], sys.argv[2]
    top = int(sys.argv[3]) if len(sys.argv) > 3 else 25
    syms = elf_symbols(elf)
    addrs = [s[0] for s in syms]

    def sym(pc):
        k = bisect.bisect_right(addrs, pc) - 1
        if k >= 0 and pc < syms[k][0] + max(syms[k][1], 1):
            return syms[k][2]
        return "?%x" % pc

    T = None
    hostf, hc, hcg, blocks, guest, callers = Counter(), Counter(), Counter(), [], [], Counter()
    for line in open(prof):
        f = line.split()
        if f[0] == "T":
            T = list(map(int, f[1:]))
        elif f[0] == "H":
            hostf[sym(int(f[1], 16))] += int(f[2])
        elif f[0] == "HC":
            hc[sym(int(f[1], 16))] += int(f[3])
            hcg[(f[2], sym(int(f[1], 16)))] += int(f[3])
        elif f[0] == "HR":
            callers[(sym(int(f[1], 16)), sym(int(f[2], 16)))] += int(f[3])
        elif f[0] == "B":
            blocks.append((int(f[4]), f[1], f[2], f[3]))
        elif f[0] == "G":
            guest.append((int(f[3]), f[1], f[2]))
    n = max(T[0], 1)
    pct = lambda c: "%5.1f%%" % (100.0 * c / n)
    print("samples %d (one per timer tick of CPU time): translated code %s, translator %s, other %s" % (T[0], pct(T[1]), pct(T[2]), pct(T[3])))
    print("\ntranslator functions:")
    for f, c in hostf.most_common(top):
        print("  %s  %6d  %s" % (pct(c), c, f[:110]))
    print("\n  by caller (return address register; meaningful in leaf functions):")
    for (f, r), c in callers.most_common(top):
        print("  %s  %6d  %s  <-  %s" % (pct(c), c, f[:60], r[:60]))
    print("\n  of which called from translated code (helpers):")
    for f, c in hc.most_common(10):
        print("  %s  %6d  %s" % (pct(c), c, f[:110]))
    print("\n  helper calls by guest instruction:")
    for (g, f), c in hcg.most_common(top):
        print("  %s  %6d  %s  %s" % (pct(c), c, g, f[:80]))
    print("\nblocks:")
    for c, pc, mod, ni in sorted(blocks, reverse=True)[:top]:
        print("  %s  %6d  %s %s (%s insns)" % (pct(c), c, pc, mod, ni))
    print("\nguest instructions:")
    for c, pc, mod in sorted(guest, reverse=True)[:top]:
        print("  %s  %6d  %s %s" % (pct(c), c, pc, mod))


main()
