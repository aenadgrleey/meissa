#!/usr/bin/env python3
"""Drives the Rust and Kotlin clients through the latency and offline tests.

usage: scripts/measure.py [--pings 30] [--gap-ms 500] [--offline-n 200] [--reset]
Needs the backend running and config/dev.env loaded in the environment.
"""
import argparse, os, queue, statistics, subprocess, sys, threading, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CMDS = {
    "rust": [f"{ROOT}/target/debug/meissa-sync-rust-client"],
    "kotlin": [f"{ROOT}/kotlin-client/build/install/kotlin-client/bin/kotlin-client"],
}


class Client:
    def __init__(self, kind, name):
        self.kind, self.name = kind, name
        db = f"{ROOT}/data/{kind}.db"
        self.p = subprocess.Popen(CMDS[kind] + ["--name", name, "--db", db], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.lines = queue.Queue()
        self.lat = []          # ms, rows written by the other client
        self.ids = set()
        self.log = open(f"{ROOT}/data/{kind}.log", "w")
        threading.Thread(target=self._read, daemon=True).start()
        self.wait("READY", 60)

    def _read(self):
        for line in self.p.stdout:
            line = line.rstrip("\n")
            self.log.write(line + "\n"); self.log.flush()
            parts = line.split(" ")
            if parts[0] == "LAT":
                self.lat.append(float(parts[2]))
            elif parts[0] == "ROW":
                self.ids.add(parts[1])
            self.lines.put(line)

    def send(self, cmd):
        self.p.stdin.write(cmd + "\n"); self.p.stdin.flush()

    def wait(self, prefix, timeout):
        end = time.time() + timeout
        while time.time() < end:
            try:
                l = self.lines.get(timeout=0.2)
            except queue.Empty:
                continue
            if l.startswith(prefix):
                return l
        raise TimeoutError(f"{self.name}: no {prefix} within {timeout}s")

    def count(self):
        while not self.lines.empty():
            self.lines.get()
        self.send("count")
        _, n, d = self.wait("COUNT", 30).split()
        return int(n), int(d)

    def wait_count(self, want, timeout=180):
        end = time.time() + timeout
        while time.time() < end:
            n, d = self.count()
            if n == want:
                return n, d
            time.sleep(0.5)
        return self.count()

    def close(self):
        try:
            self.send("quit"); self.p.wait(10)
        except Exception:
            self.p.kill()


def pct(xs, p):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(round(p / 100 * (len(xs) - 1))))]


def stats(xs):
    return f"n={len(xs)} p50={pct(xs,50):.0f}ms p95={pct(xs,95):.0f}ms max={max(xs):.0f}ms min={min(xs):.0f}ms mean={statistics.mean(xs):.0f}ms"


def latency(src, dst, n, gap):
    dst.lat.clear()
    src.send(f"ping {n} {gap}")
    src.wait("DONE", n * gap / 1000 + 60)
    deadline = time.time() + 30
    while len(dst.lat) < n and time.time() < deadline:
        time.sleep(0.2)
    print(f"latency {src.kind} -> {dst.kind}: {stats(dst.lat)}")
    return list(dst.lat)


def offline(a, b, n):
    """b goes offline, a and b each write n records, b reconnects, both must end at the same total."""
    base, _ = a.wait_count(a.count()[0])
    b.send("offline"); time.sleep(1)
    a.send(f"burst {n} off-a"); b.send(f"burst {n} off-b")
    time.sleep(2)
    assert b.count()[0] >= base + n, "b should hold its own offline writes"
    t0 = time.time()
    b.send("online")
    want = base + 2 * n
    ra = a.wait_count(want); rb = b.wait_count(want)
    print(f"offline test (offline={b.kind}, writer={a.kind}): base={base} want={want} "
          f"{a.kind}={ra} {b.kind}={rb} converged in {time.time()-t0:.1f}s "
          f"same_ids={a.ids == b.ids} ids={len(a.ids)}")
    ok = ra == (want, want) and rb == (want, want) and a.ids == b.ids
    return ok


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pings", type=int, default=30)
    ap.add_argument("--gap-ms", type=int, default=500)
    ap.add_argument("--offline-n", type=int, default=200)
    ap.add_argument("--skip-offline", action="store_true")
    ap.add_argument("--reset", action="store_true", help="truncate the table and wipe local databases first")
    args = ap.parse_args()
    os.makedirs(f"{ROOT}/data", exist_ok=True)
    if args.reset:
        subprocess.run(["supabase", "db", "query", "--remote", "--yes", "truncate public.exp_sync_records restart identity"],
                       cwd=f"{ROOT}/../../server", check=True, stdout=subprocess.DEVNULL)
        for f in os.listdir(f"{ROOT}/data"):
            if f.endswith((".db", ".db-wal", ".db-shm")):
                os.remove(f"{ROOT}/data/{f}")
    r, k = Client("rust", "R"), Client("kotlin", "K")
    time.sleep(5)  # initial sync
    ok = True
    try:
        latency(r, k, args.pings, args.gap_ms)
        latency(k, r, args.pings, args.gap_ms)
        if not args.skip_offline:
            ok &= offline(r, k, args.offline_n)   # kotlin offline, rust online
            ok &= offline(k, r, args.offline_n)   # rust offline, kotlin online
        print("RESULT", "PASS" if ok else "FAIL")
    finally:
        r.close(); k.close()
    sys.exit(0 if ok else 1)


main()
