"""Daily comparison of the catalog with voidtools Everything on the Windows PC (`catalog.py compare-everything`).

An extra root with an "everything" key (e.g. "M:\\") is never walked: live changes come from winwatch, and Everything, which monitors
and rescans the drive itself, is the reference that repairs whatever the live stream missed. Its full list exports in seconds, and only
the differences are written, in short transactions, so the live watchers are not locked out.
"""
import re, shlex, subprocess, sys, time
import catalog

# Runs on the WSL box. The export file is UTF-8; es.exe's stdout uses the console code page and garbles names.
# Owner is an indexed property there (Everything 1.5); attributes are not (asking for them reads the disk), so folders and files are exported separately.
REMOTE = r"""
import os, subprocess, sys
es = os.path.expanduser("~/.local/share/es/bin/es.exe")
name = "catalog-es-%d.tsv" % os.getpid()
def win(cmd): return subprocess.run(cmd, cwd="/mnt/c", stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60).stdout.strip()
wtmp = win(["/mnt/c/Windows/System32/cmd.exe", "/c", "echo %TEMP%"])
tmp = win(["wslpath", "-u", wtmp])
out = os.path.join(tmp, name)
try:
    for kind in ("folder", "file"):
        subprocess.run([es, "-export-tsv", wtmp + "\\" + name, "-full-path-and-name", "-size", "-dm", "-owner", "-date-format", "2",
                        "-size-format", "1", sys.argv[1], kind + ":"], cwd="/mnt/c", stdin=subprocess.DEVNULL, check=True, timeout=300)
        sys.stdout.write("#" + kind + "\n"); sys.stdout.flush()
        with open(out, "rb") as f:
            next(f)
            for line in f: sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
        os.remove(out)
    print("#end")
finally:
    if os.path.exists(out): os.remove(out)
"""

def export(host, drive):
    """Rows (kind, path relative to the drive with /, size, mtime, owner without its domain). Raises unless the list arrived complete."""
    p = subprocess.Popen(["ssh", "-o", "ConnectTimeout=20", host, "nice", "-n", "19", "python3", "-c", shlex.quote(REMOTE), shlex.quote(drive)],
                         stdout=subprocess.PIPE)
    kind, done = None, False
    for raw in p.stdout:
        line = raw.decode("utf-8", "replace").rstrip("\r\n")
        if line.startswith("#"):
            done, kind = line == "#end", line[1:]
            continue
        f = line.split("\t")
        if len(f) != 4:
            continue
        path = f[0].strip('"')[len(drive):].replace("\\", "/").strip("/")
        if path:
            yield ("dir" if kind == "folder" else "file", path, None if kind == "folder" else int(f[1] or 0),
                   int(f[2]) // 10**7 - 11644473600 if f[2] else None, f[3].strip('"').rsplit("\\", 1)[-1])
    if p.wait() != 0 or not done:
        raise RuntimeError("Everything's list did not arrive complete")

def compare(db, r, rows, dry=False, force=False):
    root = r["root"].rstrip("/")
    sid = catalog.source_id(db, f"live:path:{root}", "live")
    db.execute("CREATE TABLE IF NOT EXISTS entry_attrs(entry_id INTEGER NOT NULL, type TEXT NOT NULL, value TEXT, PRIMARY KEY(entry_id, type)) WITHOUT ROWID")
    db.commit()
    t0 = time.time()
    known, extra = {}, []           # read BEFORE the export: a file the live watcher adds meanwhile is then never taken for a vanished one
    for path, size, mtime, eid in db.execute("SELECT e.path, e.size, e.mtime, e.id FROM entry_sources es JOIN entries e ON e.id=es.entry_id "
                                             "WHERE es.source_id=?", (sid,)):
        old = known.get(path)
        if old and (old[1] or 0) >= (mtime or 0):
            extra.append(eid)
            continue
        if old:
            extra.append(old[2])
        known[path] = (size, mtime, eid)
    owners = dict(db.execute("SELECT e.path, a.value FROM entry_sources es JOIN entries e ON e.id=es.entry_id JOIN entry_attrs a ON a.entry_id=e.id "
                             "AND a.type='owner' WHERE es.source_id=?", (sid,)))
    own = []
    n, before, add, gone, damaged = 0, len(known), [], [], []
    for kind, rel, size, mtime, *who in rows:
        n += 1
        path = root + "/" + rel
        if who and who[0] and owners.get(path) != who[0]:
            own.append((who[0], path))
        if "\ufffd" in path and path not in known:
            damaged.append((path, size, mtime, kind))
            continue
        old = known.pop(path, None)
        # a folder only has to exist: its date changes with every file in it and is not worth a row change
        if old and ((kind == "dir" and old[0] is None) or (old[0] == size and old[1] == mtime)):
            continue
        if old:
            gone.append(old[2])
        if who and who[0] and owners.get(path) == who[0]:
            own.append((who[0], path))      # a changed file gets a new row, which needs its owner again
        add.append((path, size, mtime, kind))
    # Everything exports a character that is not valid Unicode as U+FFFD, the walk and the watcher may have stored it differently:
    # such a name keeps the row it already has and is only added when there is none
    for row in damaged:
        pat = re.compile(".{1,3}".join(re.escape(x) for x in row[0].split("\ufffd")), re.S)
        hit = next((p for p in known if pat.fullmatch(p)), None)
        if hit is None:
            add.append(row)
        else:
            del known[hit]
    vanished = len(known)
    gone += [v[2] for v in known.values()] + extra
    print(f"everything {root}: {n} listed, {before} known, {len(add)} new or changed, {vanished} vanished, {len(extra)} duplicate rows, {len(own)} owners to set, "
          f"{time.time()-t0:.1f}s{' (dry run)' if dry else ''}", file=sys.stderr, flush=True)
    if not force and before > 1000 and vanished > before * 0.1:
        raise RuntimeError(f"{root}: {vanished} of {before} entries would disappear, nothing changed (drive offline or not indexed? use --force)")
    if dry:
        return
    store = catalog.SourceStore(db, sid)
    gone.sort()
    for i in range(0, len(gone), 5000):
        store.drop(gone[i:i + 5000])
        db.commit()
    for i in range(0, len(add), 5000):
        for row in add[i:i + 5000]:
            store.add(*row)
        db.commit()
    for i in range(0, len(own), 5000):
        db.executemany("INSERT OR REPLACE INTO entry_attrs SELECT id, 'owner', ? FROM entries WHERE path=?", own[i:i + 5000])
        db.commit()
        store.touched.update(p for _, p in own[i:i + 5000])
    db.execute("UPDATE sources SET taken=? WHERE id=?", (time.strftime("%Y-%m-%dT%H:%M:%S"), sid))
    db.commit()
    catalog.deliver(db, store.touched)

def run(db, dry=False, force=False):
    failed = False
    for r in catalog.C.get("extra_roots", []):
        if r.get("everything"):
            try:
                compare(db, r, export(r["ssh"], r["everything"]), dry, force)
            except Exception as x:
                failed = True
                print(f"everything {r['root']}: FAILED, kept old rows: {x}", file=sys.stderr, flush=True)
    if failed:
        sys.exit(1)
