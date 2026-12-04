#!/usr/bin/env python3
"""Names of the nets of the top circuit that a KLayout LVS run could not match.

  lvsdb_nets.py <lvs.lvsdb> <top cell>

Prints unmatched layout nets, unmatched reference nets and mismatched pairs, with a summary by
name pattern (digits replaced by #). Read-only; a way to see what an LVS mismatch is about."""
import collections
import re
import sys

lines = open(sys.argv[1]).read().split("\n")
top = sys.argv[2].lower()
h = next(i for i, l in enumerate(lines) if l.startswith("H("))
z = next(i for i, l in enumerate(lines) if l.startswith("Z("))


def nets(start, end):
    names, inside = {}, False
    for l in lines[start:end]:
        if l.startswith(" X("):
            inside = l.split()[0][2:].lower() == top
            continue
        if inside:
            m = re.match(r"\s+N\((\d+)(?: I\(([^)]*)\))?", l)
            if m:
                names[int(m.group(1))] = m.group(2) or "$" + m.group(1)
    return names


lay, ref = nets(0, h), nets(h, z)
cur, only_lay, only_ref, pairs = None, [], [], []
for l in lines[z:]:
    t = l.strip()
    if l.startswith(" X("):
        cur = t.split()[0][2:].lower()
        continue
    if cur != top:
        continue
    m = re.match(r"N\((\S+) (\S+) (\S+)\)", t)
    if not m or m.group(3) == "1":
        continue
    a, b = m.group(1), m.group(2)
    if b == "()":
        only_lay.append(lay.get(int(a), a))
    elif a == "()":
        only_ref.append(ref.get(int(b), b))
    else:
        pairs.append((lay.get(int(a), a), ref.get(int(b), b)))


def summary(names):
    c = collections.Counter(re.sub(r"\d+", "#", n) for n in names)
    return ", ".join("%s x%d" % kv for kv in sorted(c.items(), key=lambda kv: -kv[1])[:20])


print("%d layout nets, %d reference nets in %s" % (len(lay), len(ref), top))
print("unmatched layout nets (%d): %s" % (len(only_lay), summary(only_lay)))
print("unmatched reference nets (%d): %s" % (len(only_ref), summary(only_ref)))
print("mismatched pairs (%d): %s" % (len(pairs), "; ".join("%s / %s" % p for p in pairs[:12])))
for name in sorted(only_ref)[:16]:
    print("  reference only:", name)
for name in sorted(only_lay)[:16]:
    print("  layout only:", name)
