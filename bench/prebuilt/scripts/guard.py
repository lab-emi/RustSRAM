#!/usr/bin/env python3
"""Run a command under a wall-clock limit and a memory limit and record its time and peak memory.

usage: guard.py <mem, e.g. 16G> <timeout seconds> <time file> <command...>

A portable stand-in for `/usr/bin/time -v -o <file> systemd-run --scope -p MemoryMax=<mem> timeout <s> <cmd>` on hosts
without systemd and GNU time (macOS).  The command runs in its own process group; the resident memory of the group is
sampled with ps every two seconds and the group is ended when it passes the limit or the time limit.  The time file
carries the two lines the result scripts read, in the format of GNU time:
    Elapsed (wall clock) time (h:mm:ss or m:ss): 1:23.45
    Maximum resident set size (kbytes): 123456
Exit status: that of the command; 124 after the time limit, 137 after the memory limit.
"""
import os, resource, signal, subprocess, sys, time

UNIT = {'K': 1, 'M': 1024, 'G': 1024 * 1024}


def group_rss_kib(pgid):
    try:
        out = subprocess.run(['ps', '-axo', 'pgid=,rss='], capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    total = 0
    for line in out.splitlines():
        f = line.split()
        if len(f) == 2 and f[0] == str(pgid):
            total += int(f[1])
    return total


def stop(p):
    for sig, wait in ((signal.SIGTERM, 10), (signal.SIGKILL, 5)):
        try:
            os.killpg(p.pid, sig)
        except ProcessLookupError:
            return
        try:
            p.wait(timeout=wait)
            return
        except subprocess.TimeoutExpired:
            pass


def main():
    if len(sys.argv) < 5:
        sys.exit(__doc__)
    mem, limit_s, tf, cmd = sys.argv[1], float(sys.argv[2]), sys.argv[3], sys.argv[4:]
    limit_kib = int(float(mem[:-1]) * UNIT[mem[-1].upper()]) if mem[-1].upper() in UNIT else int(mem) // 1024
    start = time.time()
    p = subprocess.Popen(cmd, start_new_session=True)
    peak, rc, next_sample = 0, None, 0.5
    while True:
        try:
            rc = p.wait(timeout=0.2)
            break
        except subprocess.TimeoutExpired:
            pass
        el = time.time() - start
        if el > limit_s:
            stop(p)
            rc = 124
            break
        if el >= next_sample:
            next_sample = el + min(2.0, el)
            rss = group_rss_kib(p.pid)
            if rss is not None:
                peak = max(peak, rss)
                if rss > limit_kib:
                    stop(p)
                    rc = 137
                    break
    el = time.time() - start
    ru = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    ru_kib = ru // 1024 if sys.platform == 'darwin' else ru        # bytes on macOS, kibibytes on Linux
    with open(tf, 'w') as f:
        f.write('\tCommand being timed: "%s"\n' % ' '.join(cmd))
        f.write('\tElapsed (wall clock) time (h:mm:ss or m:ss): %d:%05.2f\n' % (int(el // 60), el % 60))
        f.write('\tMaximum resident set size (kbytes): %d\n' % max(peak, ru_kib))
        f.write('\tExit status: %d\n' % rc)
    sys.exit(rc if rc >= 0 else 128 - rc)


main()
