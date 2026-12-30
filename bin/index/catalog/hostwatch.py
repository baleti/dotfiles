#!/usr/bin/env python3
"""Live updates for the catalog's NFS roots (extra_roots, e.g. host1's backups).

Kernel file notifications do not cross NFS, so the watching happens on the machine that owns the disk:
fanwatch-helper + fanwatch/stream.py run on host1 and this process reads their change stream over ssh, using
a restricted key (forced command, only accepted from this machine's WireGuard address, see ~/.ssh/config
"Host host1-wg"). Each change is already resolved on host1 (size, date, kind), so nothing here touches the
NFS mount. Changes are applied to the catalog database and pushed to the running search server, like watcher.py.

While host1 does not answer on its LAN address the watcher is idle: one connection test a minute, no ssh, no walk.
A gap or an overflow marker means changes may have been missed: a full `build-extra` walk is started (at most once
an hour), but only once host1 really sends data again. The monthly catalog-extra timer does the same as a safety net.
"""
import json, os, select, socket, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import catalog
from catalog import C

HOST = os.environ.get("FANWATCH_SSH_HOST", "host1-wg")

def log(*a):
    print(*a, file=sys.stderr, flush=True)

class RemoteSync(catalog.SourceStore):
    def put(self, path, size, mtime, kind, owner=None):
        keep, gone = False, []
        for eid, sz, mt in self.db.execute(
                "SELECT e.id, e.size, e.mtime FROM entries e WHERE e.path=? AND EXISTS "
                "(SELECT 1 FROM entry_sources es WHERE es.entry_id=e.id AND es.source_id=?)", (path, self.sid)).fetchall():
            if sz == size and mt == mtime:
                keep = True
            else:
                gone.append(eid)
        self.drop(gone)
        if not keep:
            self.add(path, size, mtime, kind)
        if owner:       # file owner sent by the Windows watcher: stored like the document-system owner so //owner finds server files
            self.db.execute("INSERT OR REPLACE INTO entry_attrs SELECT id, 'owner', ? FROM entries WHERE path=? AND size IS ? AND mtime IS ?",
                            (owner, path, size, mtime))
        self.touched.add(path)

    def delete(self, path):
        self.drop([r[0] for r in self.db.execute(
            "SELECT e.id FROM entries e WHERE e.path=? AND EXISTS (SELECT 1 FROM entry_sources es "
            "WHERE es.entry_id=e.id AND es.source_id=?)", (path, self.sid))])
        self.touched.add(path)

    def delprefix(self, path):
        self.drop([r[0] for r in self.db.execute(
            "SELECT e.id FROM entries e WHERE (e.path=? OR (e.path>=? AND e.path<?)) AND EXISTS "
            "(SELECT 1 FROM entry_sources es WHERE es.entry_id=e.id AND es.source_id=?)",
            (path, path + "/", path + "0", self.sid))])
        self.touched.add(path)

def _dirsync(self, path, names):
    """The folder now holds exactly `names`: drop every direct child of it (and its subtree) that is not listed."""
    keep = set(names)
    n = self.db.execute("SELECT COUNT(*) FROM (SELECT 1 FROM entries e WHERE e.path>=? AND e.path<? LIMIT 20001)", (path + "/", path + "0")).fetchone()[0]
    if n > 20000:           # huge subtree: not worth a scan per event; the rare full walk covers it
        return
    rows = self.db.execute(
        "SELECT DISTINCT e.path FROM entries e WHERE e.path>=? AND e.path<? AND EXISTS "
        "(SELECT 1 FROM entry_sources es WHERE es.entry_id=e.id AND es.source_id=?)",
        (path + "/", path + "0", self.sid)).fetchall()
    gone = set()
    for (p,) in rows:
        child = p[len(path) + 1:].split("/", 1)[0]
        if child not in keep:
            gone.add(path + "/" + child)
    for g in gone:
        self.delprefix(g)
RemoteSync.dirsync = _dirsync

class HostWatch:
    def __init__(self):
        self.db = catalog.connect()
        self.roots = []          # (remote root, local root, RemoteSync)
        for r in C.get("extra_roots", []):
            root, rroot = r["root"].rstrip("/"), r["remote_root"].rstrip("/")
            sid = catalog.source_id(self.db, f"live:path:{root}", "live")
            self.roots.append((rroot, root, RemoteSync(self.db, sid)))
        self.db.commit()
        self.last_rescan = 0.0
        self.applied = 0
        self.offline = self.gap = False
        cfg = subprocess.run(["ssh", "-G", HOST], capture_output=True, text=True).stdout.splitlines()
        self.addr = next((l.split()[1] for l in cfg if l.startswith("hostname ")), HOST)

    def reachable(self):
        try:
            socket.create_connection((self.addr, 22), timeout=4).close()
            return True
        except OSError:
            return False

    def route(self, rpath):
        for rroot, root, store in self.roots:
            if rpath == rroot or rpath.startswith(rroot + "/"):
                return root + rpath[len(rroot):], store
        return None, None

    def rescan(self, why):
        if time.time() - self.last_rescan > 3600:
            self.last_rescan = time.time()
            log(f"{why}: starting a full walk of the NFS roots")
            subprocess.run(["systemctl", "--user", "start", "--no-block", "catalog-extra.service"])

    def apply(self, ops):
        touched = set()
        try:
            for op in ops:
                path, store = self.route(op["p"])
                if store is None:
                    continue
                kind = op["op"]
                if kind == "put":
                    store.put(path, op["s"], op["m"], op["k"], op.get("o"))
                elif kind == "del":
                    store.delete(path)
                elif kind == "delprefix":
                    store.delprefix(path)
                elif kind == "dirsync":
                    store.dirsync(path, op.get("n") or [])
            self.db.commit()
        except Exception:
            self.db.rollback()
            raise
        finally:
            for _, _, store in self.roots:
                touched |= store.touched
                store.touched = set()
        catalog.deliver(self.db, touched)
        self.applied += len(touched)

    def session(self, first):
        if not self.reachable():
            if not self.offline:
                log("host1 does not answer on the LAN: stopped until it does")
            self.offline = self.gap = True
            time.sleep(50)
            return
        self.offline = False
        self.gap = self.gap or not first
        p = subprocess.Popen(["ssh", "-T", "-o", "ConnectTimeout=10", HOST], stdout=subprocess.PIPE, bufsize=0)
        log("connecting to", HOST, "" if first else "(reconnect)")
        buf, pending, last_flush, last_seen = b"", [], time.time(), time.time()
        while True:
            ready = select.select([p.stdout], [], [], 0.5)[0]
            now = time.time()
            if ready:
                chunk = os.read(p.stdout.fileno(), 1 << 16)
                if not chunk:
                    break
                buf += chunk
                *lines, buf = buf.split(b"\n")
                for line in lines:
                    try:
                        o = json.loads(line)
                    except ValueError:
                        continue
                    last_seen = now
                    if self.gap and now - self.last_rescan > 3600:      # data is flowing: now the missed changes can be fetched
                        self.gap = False
                        self.rescan("reconnected after a gap")
                    if o.get("overflow"):
                        self.rescan("host1 reported lost events")
                    elif "op" in o:
                        pending.append(o)
            if now - last_seen > 120:
                log("no data (not even heartbeats) for 120 s, reconnecting")
                break
            if pending and (now - last_flush >= 0.5 or len(pending) > 5000):
                self.apply(pending)
                pending, last_flush = [], now
        if pending:
            self.apply(pending)
        p.kill()
        p.wait()

    def run(self):
        first = True
        while True:
            try:
                self.session(first)
            except Exception as e:
                log("session failed:", repr(e))
            first = False
            time.sleep(10)

if __name__ == "__main__":
    HostWatch().run()
