#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Sizing study of the drawn read path (docs/drawn-periphery.md), on the PDK's models.

  readpath.py offset  [--corner C] [--seeds N] [--jobs J] [sizes...]   sense-amplifier offset
  readpath.py read    [--corner C] [--rows R] [--mux M] [--k K] [sizes...]  one read of one bit

`offset` bisects, for each mismatch seed, the bitline differential at which the latch
decides the other way; it prints the mean, sigma and 6-sigma of the offset. `read` simulates
one bit: `mux` columns of kit cells (the accessed cell drawn as the kit's netlist, the other
rows as lumped capacitance and one leaking device), PMOS precharge, PMOS read multiplexer,
the latch sense amplifier, and the replica: a reference column whose two bitlines are each
pulled by `k` drawn stacks of the cell's devices, read by a NAND that fires the sense enable
through a buffer. It prints the times and the differential at the sense enable.

Runs ngspice locally at nice 19; the PDK root comes from RUSTSRAM_PDK_ROOT.
"""

import argparse
import concurrent.futures as cf
import math
import os
import re
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(os.environ.get("RUSTSRAM_PDK_ROOT", ""))
CORNERS = {
    "slow": ("mos_ss", 1.08, 125.0),
    "typ": ("mos_tt", 1.20, 25.0),
    "fast": ("mos_ff", 1.32, -55.0),
    "sf": ("mos_sf", 1.20, 25.0),
    "fs": ("mos_fs", 1.20, 25.0),
}
OSDI = ["psp103.osdi", "psp103_nqs.osdi", "r3_cmc.osdi", "mosvar.osdi"]

# The kit's bitcell (tech/ihp-sg13g2.toml, without the marker resistors).
BITCELL = """
.subckt kitcell blt blc wl vdd vss
xmn0 nc nt vss vss sg13_lv_nmos w=0.3u l=0.13u
xmn1 nt nc vss vss sg13_lv_nmos w=0.3u l=0.13u
xmn3 nc wl blc vss sg13_lv_nmos w=0.3u l=0.13u
xmn2 blt wl nt vss sg13_lv_nmos w=0.3u l=0.13u
xmp1 nt nc vdd vdd sg13_lv_pmos w=0.15u l=0.13u
xmp0 nc nt vdd vdd sg13_lv_pmos w=0.15u l=0.13u
.ends
"""


def sizes(a):
    return dict(
        wn=a.wn, ln=a.ln, wp=a.wp, lp=a.lp, wi=a.wi, wt=a.wt,
        wpre=a.wpre, wmux=a.wmux, wdpre=a.wdpre,
    )


def sense_amp(s):
    """The latch sense amplifier with PMOS isolation, in the topology of the drawn cell
    `rs_sa`: each side's NMOS has its own enable device in series (one active strip), and
    the data lines are precharged through the bitlines (every read multiplexer is on while
    `pch_b` is low), not by devices of their own."""
    return f"""
.subckt senseamp dl dlb sae pch_b q qb vdd vss
* isolation: dl/dlb pass to q/qb until the sense enable rises
xmi0 dl sae q vdd sg13_lv_pmos w={s['wi']}u l=0.13u
xmi1 dlb sae qb vdd sg13_lv_pmos w={s['wi']}u l=0.13u
* latch: PMOS and NMOS share their gates
xmn0 q qb t0 vss sg13_lv_nmos w={s['wn']}u l={s['ln']}u
xmn1 qb q t1 vss sg13_lv_nmos w={s['wn']}u l={s['ln']}u
xmp0 q qb vdd vdd sg13_lv_pmos w={s['wp']}u l={s['ln']}u
xmp1 qb q vdd vdd sg13_lv_pmos w={s['wp']}u l={s['ln']}u
* one enable per side, in series
xmt0 t0 sae vss vss sg13_lv_nmos w={s['wn']}u l=0.13u
xmt1 t1 sae vss vss sg13_lv_nmos w={s['wn']}u l=0.13u
.ends
"""


def header(corner, mismatch, title):
    sec, vdd, temp = CORNERS[corner]
    lib = ROOT / "libs.tech/ngspice/models/cornerMOSlv.lib"
    std = ROOT / "libs.ref/sg13g2_stdcell/spice/sg13g2_stdcell.spice"
    return (
        f"* {title}\n.lib {lib} {sec}{'_mismatch' if mismatch else ''}\n.include {std}\n"
        f".option temp={temp} tnom=27 klu reltol=1e-3 abstol=1e-12 vntol=1e-6 method=gear\n"
        f"vvdd vdd 0 {vdd}\nvvss vss 0 0\n",
        vdd,
    )


def control(meas, tstop, step="5p"):
    osdi = "\n".join(f"pre_osdi {ROOT / 'libs.tech/ngspice/osdi' / o}" for o in OSDI)
    return f".control\n{osdi}\ntran {step} {tstop}\n{meas}\n.endc\n.end\n"


def run(deck, seed=None):
    with tempfile.TemporaryDirectory() as d:
        if seed is not None:
            Path(d, ".spiceinit").write_text(f"set rndseed={seed}\n")
        Path(d, "t.sp").write_text(deck)
        out = subprocess.run(
            ["nice", "-n", "19", "ngspice", "-b", "t.sp"],
            cwd=d, capture_output=True, text=True, timeout=600,
        )
        return out.stdout + out.stderr


def value(text, name):
    m = re.search(rf"^{name}\s*=\s*([-+0-9.eE]+)", text, re.M)
    return float(m.group(1)) if m else None


# ---- offset --------------------------------------------------------------------------------

def offset_deck(a, corner, dv, mismatch=True):
    s = sizes(a)
    head, vdd = header(corner, mismatch, "sense amplifier offset")
    # dl/dlb start at the supply and fall in 0.4 ns to dv0 -/+ dv/2 below it
    # through a source resistance like a multiplexer's; the sense enable rises at 0.6 ns.
    dv0 = 0.05
    # dv is dl above dlb
    lo = vdd - dv0 + dv / 2
    lob = vdd - dv0 - dv / 2
    return head + sense_amp(s) + f"""
vpch pch_b 0 pwl(0 0 0.05n 0 0.1n {vdd})
vbl bl 0 pwl(0 {vdd} 0.2n {vdd} 0.6n {lo})
vblb blb 0 pwl(0 {vdd} 0.2n {vdd} 0.6n {lob})
rbl bl dl 2k
rblb blb dlb 2k
vsae sae 0 pwl(0 0 0.6n 0 0.65n {vdd})
xsa dl dlb sae pch_b q qb vdd vss senseamp
cq q 0 3f
cqb qb 0 3f
""" + control(f"meas tran vq find v(q) at=1.2n\nmeas tran vqb find v(qb) at=1.2n", "1.2n")


def offset_of(a, corner, seed):
    """The differential (dl above dlb, volts) at which this seed's latch changes its mind."""
    lo, hi = -0.2, 0.2

    def decides_q_high(dv):
        t = run(offset_deck(a, corner, dv), seed)
        q, qb = value(t, "vq"), value(t, "vqb")
        if q is None or qb is None:
            raise RuntimeError(t[-2000:])
        return q > qb

    if decides_q_high(lo) or not decides_q_high(hi):
        return None
    for _ in range(9):
        mid = (lo + hi) / 2
        if decides_q_high(mid):
            hi = mid
        else:
            lo = mid
    return (lo + hi) / 2


def cmd_offset(a):
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        offs = list(ex.map(lambda sd: offset_of(a, a.corner, sd), range(1, a.seeds + 1)))
    bad = sum(o is None for o in offs)
    vals = [o for o in offs if o is not None]
    mu, sd = statistics.mean(vals), statistics.pstdev(vals)
    print(f"offset {a.corner}: n={len(vals)} unresolved={bad} mean={mu*1e3:.1f} mV "
          f"sigma={sd*1e3:.1f} mV  |mean|+6sigma={(abs(mu)+6*sd)*1e3:.0f} mV  "
          f"max|.|={max(abs(v) for v in vals)*1e3:.0f} mV")


# ---- read ----------------------------------------------------------------------------------

def read_deck(a, corner, mismatch=False, data=0):
    s = sizes(a)
    head, vdd = header(corner, mismatch, "one read of one bit")
    rows, mux, k = a.rows, a.mux, a.k
    cbl = rows * 0.6e-15 + 10e-15
    cwl = (a.columns + 2) * 2.0e-15
    lines = [head, BITCELL, sense_amp(s)]
    # Timing: precharge off and column 0 selected at 0.2 ns; word-line drivers' inputs fall
    # at 0.3 ns.
    lines.append(f"vpch pch_b 0 pwl(0 0 0.2n 0 0.25n {vdd})")
    lines.append(f"vwlin wlin 0 pwl(0 {vdd} 0.3n {vdd} 0.35n 0)")
    lines.append(f"xwld wl wlin vdd vss sg13g2_inv_{a.wldrv}")
    lines.append(f"cwl wl 0 {cwl}")
    lines.append(f"xrwld rwl wlin vdd vss sg13g2_inv_{a.wldrv}")
    lines.append(f"crwl rwl 0 {cwl}")
    for c in range(mux):
        # every multiplexer is on during the precharge; the unselected ones turn off when
        # the access starts
        sel = "0" if c == 0 else f"pwl(0 0 0.2n 0 0.25n {vdd})"
        lines.append(f"vsel{c} rsel{c} 0 {sel}")
        for side in ("t", "c"):
            lines.append(f"cb{side}{c} b{side}{c} 0 {cbl}")
            # rows-1 unselected cells leak into the bitline (their storage at 0 on this side)
            lines.append(f"xlk{side}{c} b{side}{c} 0 0 0 sg13_lv_nmos w={0.3*(rows-1):.2f}u l=0.13u")
        lines.append(f"xcell{c} bt{c} bc{c} wl vdd vss kitcell")
        # precharge and equaliser
        lines.append(f"xp0{c} bt{c} pch_b vdd vdd sg13_lv_pmos w={s['wpre']}u l=0.13u")
        lines.append(f"xp1{c} bc{c} pch_b vdd vdd sg13_lv_pmos w={s['wpre']}u l=0.13u")
        lines.append(f"xp2{c} bt{c} pch_b bc{c} vdd sg13_lv_pmos w={s['wpre']}u l=0.13u")
        # read multiplexer
        lines.append(f"xm0{c} bt{c} rsel{c} dl vdd sg13_lv_pmos w={s['wmux']}u l=0.13u")
        lines.append(f"xm1{c} bc{c} rsel{c} dlb vdd sg13_lv_pmos w={s['wmux']}u l=0.13u")
    # the accessed cell of column 0 holds `data` (nt): 0 pulls bt0
    nt0 = 0 if data == 0 else vdd
    ics = [f"v(xcell0.nt)={nt0}", f"v(xcell0.nc)={vdd - nt0}"]
    for c in range(1, mux):
        ics += [f"v(xcell{c}.nt)={vdd}", f"v(xcell{c}.nc)=0"]
    # reference column: its own cell (holding 0 on the true side) and k stacks per bitline
    lines.append(f"crt rt 0 {cbl}\ncrc rc 0 {cbl}")
    lines.append(f"xrlkt rt 0 0 0 sg13_lv_nmos w={0.3*(rows-1):.2f}u l=0.13u")
    lines.append(f"xrlkc rc 0 0 0 sg13_lv_nmos w={0.3*(rows-1):.2f}u l=0.13u")
    lines.append("xrcell rt rc wl vdd vss kitcell")
    ics += ["v(xrcell.nt)=0", f"v(xrcell.nc)={vdd}"]
    for side in ("t", "c"):
        lines.append(f"xrp{side} r{side} pch_b vdd vdd sg13_lv_pmos w={s['wpre']}u l=0.13u")
        for j in range(k):
            lines.append(f"xra{side}{j} r{side} rwl rs{side}{j} vss sg13_lv_nmos w=0.3u l=0.13u")
            lines.append(f"xrd{side}{j} rs{side}{j} vdd vss vss sg13_lv_nmos w=0.3u l=0.13u")
    lines.append("xrnand refdone rt rc vdd vss sg13g2_nand2_1")
    lines.append(f"xsbuf sae refdone vdd vss sg13g2_buf_{a.saebuf}")
    lines.append(f"csae sae 0 {a.width * a.sae_load_f}")
    lines.append("xsa dl dlb sae pch_b q qb vdd vss senseamp")
    lines.append("xoq qo q vdd vss sg13g2_inv_1\nxoqb qbo qb vdd vss sg13g2_inv_1")
    lines.append(".ic " + " ".join(ics))
    half = vdd / 2
    meas = "\n".join([
        f"meas tran t_wl when v(wl)={half} rise=1",
        f"meas tran t_sae when v(sae)={half} rise=1",
        "meas tran dbl find v(bc0) when v(sae)=" + f"{half} rise=1",
        "meas tran dbt find v(bt0) when v(sae)=" + f"{half} rise=1",
        "meas tran ddl find v(dlb) when v(sae)=" + f"{half} rise=1",
        "meas tran ddt find v(dl) when v(sae)=" + f"{half} rise=1",
        f"meas tran t_q when v(qo)={half} rise=1",
        f"meas tran t_qb when v(qbo)={half} rise=1",
        "meas tran vq find v(q) at=3n",
        "meas tran vqb find v(qb) at=3n",
    ])
    return "\n".join(lines) + "\n" + control(meas, "3n")


def cmd_read(a):
    for corner in a.corners.split(","):
        t = run(read_deck(a, corner))
        v = {n: value(t, n) for n in ["t_wl", "t_sae", "dbl", "dbt", "ddl", "ddt", "t_q", "t_qb", "vq", "vqb"]}
        if v["t_sae"] is None:
            print(corner, "no sense enable", t[-1500:])
            continue
        dv_bl = v["dbl"] - v["dbt"]
        dv_dl = v["ddl"] - v["ddt"]
        ok = v["vq"] < v["vqb"]  # data 0: bt falls, so q (from dl) must go low
        tout = min(x for x in (v["t_q"], v["t_qb"]) if x is not None) if (v["t_q"] or v["t_qb"]) else None
        print(f"{corner:5s} rows={a.rows} k={a.k}: wl {v['t_wl']*1e9:.3f} ns, sae {v['t_sae']*1e9:.3f} ns "
              f"(+{(v['t_sae']-v['t_wl'])*1e12:.0f} ps), bitline dV {dv_bl*1e3:.0f} mV, "
              f"data line dV {dv_dl*1e3:.0f} mV, output {tout*1e9 if tout else float('nan'):.3f} ns, "
              f"{'correct' if ok else 'WRONG'}")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("mode", choices=["offset", "read"])
    p.add_argument("--corner", default="typ")
    p.add_argument("--corners", default="slow,typ,fast,sf,fs")
    p.add_argument("--seeds", type=int, default=100)
    p.add_argument("--jobs", type=int, default=3)
    p.add_argument("--rows", type=int, default=256)
    p.add_argument("--columns", type=int, default=32)
    p.add_argument("--mux", type=int, default=4)
    p.add_argument("--width", type=int, default=8)
    p.add_argument("--k", type=int, default=3)
    p.add_argument("--wldrv", default="8")
    p.add_argument("--saebuf", default="4")
    p.add_argument("--sae-load-f", type=float, default=3e-15)
    p.add_argument("--wn", type=float, default=0.76)
    p.add_argument("--ln", type=float, default=0.3)
    p.add_argument("--wp", type=float, default=0.6)
    p.add_argument("--lp", type=float, default=0.13)
    p.add_argument("--wi", type=float, default=0.6)
    p.add_argument("--wt", type=float, default=1.0)
    p.add_argument("--wpre", type=float, default=0.5)
    p.add_argument("--wmux", type=float, default=0.5)
    p.add_argument("--wdpre", type=float, default=0.5)
    a = p.parse_args()
    if not ROOT.is_dir():
        sys.exit("set RUSTSRAM_PDK_ROOT")
    {"offset": cmd_offset, "read": cmd_read}[a.mode](a)


if __name__ == "__main__":
    main()
