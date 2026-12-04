#!/usr/bin/env python3
"""Run one ngspice deck on this host or on a remote host with free cores.

  dispatch.py <dir> [deck=tb.spice] [mem=16G] [timeout-s=14400]

Called by run_ngspice.sh when .work/remote/hosts.json exists; the arguments and the result (exit status, the line
"ngspice exit=..." on stdout, <deck>.log, <deck>.stdout, the time file and every file the deck writes in <dir>) are
those of a local run, so callers do not know where a deck ran.

hosts.json:
  {"local": {"max": 8},
   "hosts": {"worker0": {"max": 12, "cores": 16, "reserve": 2, "root": "/home/u/rustsram-remote"}, ...}}

A deck runs here while fewer than local.max simulators run on this host (every ngspice counts, the regression's
too). Otherwise on the first remote host with a free slot whose other users leave room: a host takes at most
min(max, cores - reserve - the cores its other users kept busy over the last two seconds) of our runs. The hosts
are shared: a remote run is at the lowest priority (nice 19), and a host whose other users get busy takes no new
run. Without room anywhere the deck waits, except a deck of the Rust tools (--shim): it may run here in one of
local.express slots of its own (hosts.json, default 0), which no other run takes.

A remote host holds a mirror of the files a deck reads under <root>/root/<absolute path here>: the PDK's model
files, which are put there once (the compiled device models of that host, built from the same sources), and the
netlists of the runs, which are sent when they are missing or differ. A file that names a path of this host is
sent with the path rewritten into the mirror. The remote side runs <root>/bin/run1.sh: ngspice 47 of <root>,
built from the same release as here, with the memory and time limit of a local run.

A remote run that ends without a result (the connection or the remote host failed, not the simulator) is run
again here: a failure of the infrastructure never becomes a failure of the design.
"""
import fcntl, json, math, os, re, shlex, signal, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, '..', '..', '..'))
WORK = os.path.join(REPO, '.work', 'remote')
CONF = os.environ.get('RUSTSRAM_DISPATCH_CONF') or os.path.join(WORK, 'hosts.json')
LOCAL = os.path.join(HERE, 'run_ngspice_local.sh')
PREFIXES = (b'/Volumes/', b'/Users/')
PDK_PREFIX = os.path.expanduser('~/pdks/')           # mirrored once per host, never sent with a run
INCLUDE = re.compile(r'^\s*(?:\.include|\.inc|\.lib|pre_osdi|osdi)\s+["\']?([^\s"\']+)', re.I)
SSH = ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=15', '-o', 'ServerAliveInterval=30',
       '-o', 'ServerAliveCountMax=4']
INFRA = 75                                           # exit status of a remote run that gave no result


def log(msg):
    sys.stderr.write('dispatch: %s\n' % msg)


def ssh(host, cmd, **kw):
    return subprocess.run(SSH + [host, cmd], capture_output=True, text=True, **kw)


def lock(path):
    fd = os.open(path, os.O_CREAT | os.O_RDWR, 0o644)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fd
    except OSError:
        os.close(fd)
        return None


def held(name, n):
    """Slots of `name` held by other runs."""
    count = 0
    for i in range(n):
        fd = lock(os.path.join(WORK, 'slots', '%s.%d' % (name, i)))
        if fd is None:
            count += 1
        else:
            os.close(fd)
    return count


def local_simulators():
    r = subprocess.run(['pgrep', '-x', 'ngspice'], capture_output=True, text=True)
    return len(r.stdout.split())


def others_busy(host, spec):
    """Cores the other users of `host` kept busy, measured at most once a minute (cached in .work/remote/state)."""
    path = os.path.join(WORK, 'state', host + '.json')
    try:
        st = json.load(open(path))
        if time.time() - st['t'] < 60:
            return st['busy']
    except (OSError, ValueError, KeyError):
        pass
    r = ssh(host, 'python3 %s/bin/others.py' % spec['root'], timeout=60)
    try:
        busy = float(r.stdout.strip())
    except ValueError:
        busy = None                                  # unreachable: no run goes there
    tmp = path + '.%d' % os.getpid()
    json.dump(dict(t=time.time(), busy=busy), open(tmp, 'w'))
    os.replace(tmp, path)
    return busy


def acquire(conf, express=0):
    """(host or 'local', slot fd). Waits until a host has room. `express` more local slots, used only when no host
    has room, are for the Rust tools' decks (see shim)."""
    os.makedirs(os.path.join(WORK, 'slots'), exist_ok=True)
    os.makedirs(os.path.join(WORK, 'state'), exist_ok=True)
    waited = False
    while True:
        guard = lock(os.path.join(WORK, 'slots', 'choose'))
        if guard is None:
            time.sleep(1)
            continue
        try:
            lmax = conf.get('local', {}).get('max', 8)
            if local_simulators() < lmax:
                for i in range(lmax):
                    fd = lock(os.path.join(WORK, 'slots', 'local.%d' % i))
                    if fd is not None:
                        # Held by the local run this process becomes (exec), until it ends.
                        os.set_inheritable(fd, True)
                        return 'local', fd
            for host, spec in conf.get('hosts', {}).items():
                if spec.get('disabled'):
                    continue
                busy = others_busy(host, spec)
                if busy is None:
                    continue
                room = min(spec['max'], spec['cores'] - spec.get('reserve', 2) - math.ceil(busy))
                if held(host, spec['max']) >= room:
                    continue
                for i in range(spec['max']):
                    fd = lock(os.path.join(WORK, 'slots', '%s.%d' % (host, i)))
                    if fd is not None:
                        return host, fd
            # Slots of their own (express.<i>), so a campaign never takes them and a change of local.max does
            # not move them; their number alone bounds them. The count of every simulator here, theirs
            # included, keeps a campaign's next run waiting while they are in use.
            for i in range(express):
                fd = lock(os.path.join(WORK, 'slots', 'express.%d' % i))
                if fd is not None:
                    os.set_inheritable(fd, True)
                    return 'local', fd
        finally:
            os.close(guard)
        if not waited:
            log('no host has room; waiting')
            waited = True
        time.sleep(20)


def inputs(deck):
    """Files the deck reads, outside the PDK: the deck and what it includes, transitively."""
    seen, todo = [], [deck]
    while todo:
        f = todo.pop()
        if f in seen:
            continue
        seen.append(f)
        if f.endswith('.osdi'):
            continue
        with open(f, errors='replace') as fh:
            for line in fh:
                m = INCLUDE.match(line)
                if not m:
                    continue
                p = m.group(1)
                if not os.path.isabs(p):
                    p = os.path.join(os.path.dirname(f), p)
                p = os.path.normpath(p)
                if p.startswith(PDK_PREFIX) or not os.path.exists(p):
                    continue
                todo.append(p)
    return seen


def stage(paths, root):
    """Copies of `paths` under .work/remote/stage/<absolute path>, with this host's paths moved into the mirror."""
    out = []
    mirror = (root + '/root').encode()
    for p in paths:
        s = os.path.join(WORK, 'stage') + p
        if not os.path.exists(s) or os.path.getmtime(s) < os.path.getmtime(p) or p.endswith('.spice') and \
                os.path.dirname(p) == os.path.dirname(paths[0]):
            os.makedirs(os.path.dirname(s), exist_ok=True)
            tmp = s + '.%d' % os.getpid()
            with open(p, 'rb') as src, open(tmp, 'wb') as dst:
                for line in src:
                    # An included file is staged at its normalised path, so the deck must name it so: a path
                    # through `..` resolves only if the directory before it exists, and the mirror holds only
                    # the files a run reads (the characterisation's decks named crates/rustsram-char/../../).
                    m = INCLUDE.match(line.decode('utf-8', 'replace'))
                    if m and os.path.isabs(m.group(1)) and '/../' in m.group(1):
                        raw = m.group(1).encode()
                        line = line.replace(raw, os.path.normpath(m.group(1)).encode(), 1)
                    for pre in PREFIXES:
                        if pre in line:
                            line = line.replace(pre, mirror + pre)
                    dst.write(line)
            st = os.stat(p)
            os.utime(tmp, (st.st_atime, st.st_mtime))
            os.replace(tmp, s)
        out.append(p.lstrip('/'))
    return out


def send(host, root, rels, rdir):
    """Sends the staged files the mirror lacks or holds in another size or time; clears the run directory."""
    q = ' '.join(shlex.quote(r) for r in rels)
    r = ssh(host, 'rm -rf %s && mkdir -p %s && cd %s/root && for f in %s; do stat -c "%%n %%s %%Y" "$f" 2>/dev/null; done; true'
            % (shlex.quote(rdir), shlex.quote(rdir), root, q), timeout=120)
    if r.returncode != 0:
        return False
    have = {}
    for line in r.stdout.splitlines():
        name, size, mtime = line.rsplit(' ', 2)
        have[name] = (int(size), int(mtime))
    base = os.path.join(WORK, 'stage')
    need = []
    for rel in rels:
        st = os.stat(os.path.join(base, rel))
        if have.get(rel) != (st.st_size, int(st.st_mtime)):
            need.append(rel)
    if not need:
        return True
    tar = subprocess.Popen(['tar', '--no-xattrs', '--no-mac-metadata', '-C', base, '-cf', '-'] + need,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    put = subprocess.run(SSH + [host, 'tar -C %s/root -xf - 2>/dev/null' % root], stdin=tar.stdout,
                         capture_output=True)
    tar.wait()
    return tar.returncode == 0 and put.returncode == 0


def remote(host, spec, d, deck, mem, to, tf, logname=None, outname=None):
    root = spec['root']
    rdir = root + '/root' + d
    files = inputs(os.path.join(d, deck))
    rels = stage(files, root)
    if not send(host, root, rels, rdir):
        log('%s: sending the inputs failed' % host)
        return INFRA
    start = 'setsid nohup bash %s/bin/run1.sh %s %s %s %s %s %s %s > /dev/null 2>&1 < /dev/null &' % (
        root, shlex.quote(rdir), shlex.quote(deck), mem, to, shlex.quote(os.path.basename(tf)),
        shlex.quote(logname or deck[:-len('.spice')] + '.log'), shlex.quote(outname or deck[:-len('.spice')] + '.stdout'))
    if ssh(host, start, timeout=60).returncode != 0:
        log('%s: the run did not start' % host)
        return INFRA

    def stop(signum, frame):
        ssh(host, 'kill -TERM -- -$(cat %s/.pid) 2>/dev/null' % shlex.quote(rdir), timeout=60)
        sys.exit(128 + signum)

    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(s, stop)
    # Wait for the end; a lost connection is retried, a run that vanished without its status is no result.
    wait = ('cd %s || exit 3; sleep 2; while [ ! -f .done ]; do kill -0 $(cat .pid 2>/dev/null) 2>/dev/null || '
            '{ sleep 3; [ -f .done ] || { echo lost; exit 3; }; }; sleep 5; done; cat .done') % shlex.quote(rdir)
    rc = None
    for attempt in range(40):
        r = subprocess.run(SSH + [host, wait], capture_output=True, text=True)
        if r.returncode == 0 and r.stdout.strip().isdigit():
            rc = int(r.stdout.strip())
            break
        if r.returncode == 3:
            log('%s: the run ended without a status' % host)
            return INFRA
        time.sleep(30)
    if rc is None:
        log('%s: no answer about the run' % host)
        return INFRA
    # Fetch what the run wrote; the inputs stay as they are here.
    sent = set(os.path.basename(f) for f in files if os.path.dirname(f) == d)
    excl = ' '.join('--exclude=%s' % shlex.quote(n) for n in sorted(sent | {'.pid', '.done'}))
    get = subprocess.Popen(SSH + [host, 'tar -C %s %s -cf - .' % (shlex.quote(rdir), excl)], stdout=subprocess.PIPE)
    untar = subprocess.run(['tar', '-C', d, '-xf', '-'], stdin=get.stdout, capture_output=True)
    get.wait()
    if get.returncode != 0 or untar.returncode != 0:
        log('%s: fetching the results failed' % host)
        return INFRA
    ssh(host, 'rm -rf %s' % shlex.quote(rdir), timeout=120)
    return rc


def real_ngspice():
    shim = os.path.join(REPO, '.work', 'shim')
    for p in os.environ.get('PATH', '').split(os.pathsep):
        exe = os.path.join(p, 'ngspice')
        if os.path.realpath(p) != os.path.realpath(shim) and os.access(exe, os.X_OK):
            return exe
    sys.exit('dispatch: no ngspice on PATH besides the shim')


def shim(args):
    """`ngspice -b <deck>` of the Rust tools (.work/shim/ngspice): the deck in the working directory runs here or
    on a remote host, and what ngspice printed goes to stdout, as for a local run. Any other call is ngspice's."""
    exe = real_ngspice()
    if len(args) != 2 or args[0] != '-b' or not os.path.exists(args[1]):
        os.execv(exe, [exe] + args)
    d, deck = os.getcwd(), args[1]
    conf = json.load(open(CONF))
    # The tools limit a deck's wall clock, and the wait for a host counts in it: with every slot held by
    # multi-hour scoreboard runs, a characterisation deck could time out waiting for a slot.
    # Their decks may take the express slots.
    host, fd = acquire(conf, conf.get('local', {}).get('express', 0))
    if host != 'local':
        rc = remote(host, conf['hosts'][host], d, deck, '16G', '172800', '.shim.time', '.shim.log', '.shim.stdout')
        if rc != INFRA:
            for name in ('.shim.log', '.shim.stdout'):
                try:
                    sys.stdout.write(open(os.path.join(d, name), errors='replace').read())
                except OSError:
                    pass
            sys.stdout.write('dispatch: ran on %s\n' % host)
            for name in ('.shim.log', '.shim.stdout', '.shim.time'):
                try:
                    os.remove(os.path.join(d, name))
                except OSError:
                    pass
            sys.stdout.flush()
            sys.exit(rc)
        log('running %s here instead' % d)
        os.close(fd)
    os.execv(exe, [exe] + args)


def main():
    a = sys.argv[1:]
    if a and a[0] == '--shim':
        shim(a[1:])
    d = os.path.realpath(a[0])
    deck = a[1] if len(a) > 1 else 'tb.spice'
    mem = a[2] if len(a) > 2 else '16G'
    to = a[3] if len(a) > 3 else '14400'
    tf = 'ngspice.time' if deck == 'tb.spice' else deck[:-len('.spice')] + '.time'
    conf = json.load(open(CONF))
    host, fd = acquire(conf)
    if host != 'local':
        spec = conf['hosts'][host]
        t0 = time.time()
        rc = remote(host, spec, d, deck, mem, to, tf)
        if rc != INFRA:
            times = ''
            try:
                times = ';'.join(' '.join(l.split()) for l in open(os.path.join(d, tf))
                                 if 'Elapsed' in l or 'Maximum resident' in l)
            except OSError:
                pass
            open(os.path.join(d, 'host.txt'), 'w').write('%s %.0f s\n' % (host, time.time() - t0))
            print('ngspice exit=%d %s; host=%s' % (rc, times, host), flush=True)
            sys.exit(rc)
        log('running %s here instead' % d)
        os.close(fd)
        host, fd = 'local', None
    os.execv(LOCAL, [LOCAL, d, deck, mem, to])


if __name__ == '__main__':
    main()
