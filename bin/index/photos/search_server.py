#!/usr/bin/env python3
"""Long-running photo search server for the `images` picker.

Keeps the CLIP text model, the face/CLIP indexes and the registered people in
memory, so each keystroke costs milliseconds instead of a 25 s cold start.
Listens on the host/port in the config (localhost only).

  GET /query?q=...&top=N   -> {"count", "results": [{remote, score, size, mtime, thumb, ready}], "errors"}
                              empty q = browse (newest photos first)
  GET /thumb?remote=...    -> queues a thumbnail (if missing); {"ready", "thumb"}
  GET /people              -> {"people": [registered names]} (for completion)
"""
import base64, bisect, concurrent.futures, collections, hashlib, hmac, json, os, queue, random, re, secrets, subprocess, sys, threading, time, urllib.parse, urllib.request, urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import config  # noqa: E402
import localcfg  # noqa: E402
import search  # noqa: E402  (query engine)
import cv2, numpy as np  # noqa: E402
# file-name search: the in-memory name table lives in the catalog package
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "catalog"))
import filesearch  # noqa: E402
import index_dirs  # noqa: E402
import gron_rvt  # noqa: E402  (Revit /fts matches as gron lines)  (directories chosen in the picker's Settings > Indexing)
from filesearch import path_matches  # noqa: E402

IMAGE_EXT = (".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".tif", ".tiff", ".heic")

# ---- file-type icons for non-image results (theme icons, rasterised once and cached) ----
import mimetypes, importlib.util
ICON_RESOLVER = os.environ.get("ICON_RESOLVER", os.path.expanduser("~/.config/quickshell/scripts/resolve-icons.py"))
ICON_DIR = os.path.join(config.DATA_DIR, "icons")
EXT_ICON = {"log": "text-x-log", "py": "text-x-python", "json": "application-json", "md": "text-markdown",
            "pdf": "application-pdf", "org": "text-x-generic", "lua": "text-x-lua", "rs": "text-rust",
            "sh": "application-x-shellscript", "zsh": "application-x-shellscript", "qml": "text-x-qml",
            "js": "text-x-javascript", "ts": "text-x-typescript", "html": "text-html", "css": "text-css",
            "xml": "text-xml", "yaml": "text-x-yaml", "yml": "text-x-yaml", "toml": "text-x-toml"}
_icon_state = {"resolve": None, "cache": {}}

def _icon_resolver():
    if _icon_state["resolve"] is None:
        spec = importlib.util.spec_from_file_location("resolve_icons", ICON_RESOLVER)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        idx, pix = mod.build_index()
        _icon_state["resolve"] = lambda name: mod.resolve(name, idx, pix)
    return _icon_state["resolve"]

def _icon_name(path):
    # named files never need a stat: on the FUSE mounts each one costs a network round trip
    ext = path.rsplit(".", 1)[-1].lower() if "." in path.rsplit("/", 1)[-1] else ""
    if ext in EXT_ICON:
        return EXT_ICON[ext]
    if not ext and os.path.isdir(path):
        return "inode-directory"
    mime = mimetypes.guess_type(path)[0] or ""
    return mime.replace("/", "-") if mime else "text-x-generic"

def icon_for(path):
    """Cached PNG path for a file's type icon ('' when no icon could be found)."""
    name = _icon_name(path)
    if name in _icon_state["cache"]:
        return _icon_state["cache"][name]
    # 256 px so the icons stay sharp when the picker is zoomed in
    out = os.path.join(ICON_DIR, name + "-256.png")
    if not os.path.exists(out):
        svg = _icon_resolver()(name) or _icon_resolver()("text-x-generic")
        if svg and svg.endswith(".svg"):
            os.makedirs(ICON_DIR, exist_ok=True)
            subprocess.run(["rsvg-convert", "-w", "256", "-h", "256", svg, "-o", out], capture_output=True)
    _icon_state["cache"][name] = out if os.path.exists(out) else ""
    return _icon_state["cache"][name]
NAMES = (filesearch.DedupNameTable if os.environ.get("NAMES_DEDUP") == "1" else filesearch.NameTable)(os.path.expanduser(config.CFG["catalog"]["db"]))
NAMES.pin = True        # the main name table stays resident; the backup and live-overlay tables do not
NAMES.compact = os.environ.get("NAMES_COMPACT") == "1"   # memory-mapped snapshot instead of Python lists (see catalog/filesearch.py)

# Recoll/Xapian content indexes (each one is a Recoll config directory) searched by /fts
FTS_CONFIGURED = [os.path.expanduser(p) for p in config.CFG.get("fts", {}).get("indexes", [])]

def fts_indexes():
    """The Recoll indexes /fts searches: the configured collections, plus "user-dirs" (the directories chosen in the
    picker's Settings > Indexing) once it has been built."""
    out = list(FTS_CONFIGURED)
    if index_dirs.fts_dirs() and index_dirs.fts_types()["bm25"] and os.path.isdir(os.path.join(index_dirs.FTS_INDEX, "xapiandb")) and index_dirs.FTS_INDEX not in out:
        out.append(index_dirs.FTS_INDEX)
    return out
_fts_cache = {}
_fts_lock = threading.Lock()

def fts_name(conf):
    """An index's name is its folder: ~/.cache/indexes/part3-books/recoll -> part3-books."""
    return os.path.basename(os.path.dirname(conf.rstrip("/")))

def is_subsequence(frag, name):
    it = iter(name)
    return all(c in it for c in frag)

FTS_CAP = 1000000          # per index; Recoll's slice is cheap, and a lower cap silently truncates counts

class FtsError(Exception):
    pass

class FtsCancelled(Exception):
    pass

_dir_names = {}          # conf -> (xapiandb stamp, [(lowercased folder name, folder name)]) read from the index's own folder terms
_dir_names_lock = threading.Lock()
PUSH_MAX_DIRS = 400      # a word that is part of more folder names than this is not worth narrowing by

def _index_dir_names(conf):
    """Every folder name Recoll has indexed (its XP terms: one per path component), as (lowercase, exact) pairs.
    Read with xapian-delve (~1.5 s for the 39 GB index) and kept until the index changes."""
    db = os.path.join(conf, "xapiandb")
    try:
        stamp = os.stat(db).st_mtime_ns
    except OSError:
        return None
    with _dir_names_lock:
        hit = _dir_names.get(conf)
        if hit and hit[0] == stamp:
            return hit[1]
    try:
        out = subprocess.run(["xapian-delve", "-1", "-A", "XP", db], capture_output=True, text=True, timeout=120, errors="replace").stdout
    except (OSError, subprocess.SubprocessError):
        return None
    names = [(n.lower(), n) for n in (l[2:] for l in out.splitlines()[1:] if l.startswith("XP")) if n]
    with _dir_names_lock:
        _dir_names[conf] = (stamp, names)
    return names

def push_words(before):
    """Plain words of the name filter written before /fts that must occur in a file's full path (the same ones make_prefilter
    applies, minus anything but letters and digits)."""
    from filesearch import split_mime_all, split_tags, split_neg_terms
    if not before.strip():
        return ()
    _, _, rest = split_mime_all(before)
    _, rest = split_path_tags(rest)
    _, rest = split_tags(rest)
    pos, _ = split_neg_terms(rest)
    return tuple(dict.fromkeys(w for w in pos if re.fullmatch(r"[a-z0-9]{3,}", w)))

def narrowed_query(conf, terms, words):
    """The Recoll query `terms` restricted, for each word, to files whose path holds it: a folder name containing the word
    (dir:) or a file name containing it (filename:*word*). A superset of the files the path filter keeps; the filter
    still runs afterwards, so this only saves Recoll from fetching hundreds of thousands of records nobody wants.
    None when no word could be narrowed (too many folders hold it, or the folder list is unavailable)."""
    names = _index_dir_names(conf) if words else None
    if not names:
        return None
    clauses = []
    for w in words:
        dirs = [n for low, n in names if w in low]
        if len(dirs) > PUSH_MAX_DIRS or any('"' in d or "\\" in d for d in dirs):
            continue
        clauses.append("(" + " OR ".join([f'dir:"{d}"' for d in dirs] + [f"filename:*{w}*"]) + ")")
    return f"({terms}) " + " ".join(clauses) if clauses else None

def _recoll_index(conf, terms, cap, cancel=None, words=()):
    # "--": a query that starts with -term must not be read as a recollq option; -F gives base64 fields on one line.
    # Output goes to a temp file and the process is polled, so a request the client has already typed past (cancel() true)
    # kills it instead of letting every keystroke's 14 recollq runs pile up.
    narrowed = narrowed_query(conf, terms, words)
    if narrowed:
        try:
            return _recoll_run(conf, narrowed, cap, cancel, tolerant=True)
        except FtsError:
            pass                    # Recoll refused the narrowed form (e.g. too many file names match a word): ask the plain way
    return _recoll_run(conf, terms, cap, cancel)

def _recoll_run(conf, terms, cap, cancel=None, tolerant=False):
    import tempfile
    with tempfile.TemporaryFile("w+") as out, tempfile.TemporaryFile("w+") as err:
        proc = subprocess.Popen(["recollq", "-c", conf, "-n", f"0-{cap}", "-F", "url fbytes mtime", "--", terms], stdout=out, stderr=err)
        while True:
            try:
                proc.wait(timeout=0.05)
                break
            except subprocess.TimeoutExpired:
                if cancel and cancel():
                    proc.kill(); proc.wait()
                    raise FtsCancelled()
        out.seek(0); err.seek(0)
        stdout, stderr = out.read(), err.read()
    class r:            # what the parsing below reads
        pass
    r.stdout, r.stderr = stdout, stderr
    bad = [l for l in (r.stdout + r.stderr).splitlines() if "interpretation failed" in l or "syntax error" in l
           or (tolerant and ("Query setup failed" in l or "toNativeQuery" in l))]
    if bad:
        raise FtsError("Recoll could not read the search words (" + bad[0].split("failed:")[-1].strip() + ")")
    rows = []
    for line in r.stdout.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        try:
            url, size, mtime = (base64.b64decode(p).decode("utf-8", "replace") for p in parts)
        except ValueError:
            continue
        if url.startswith("file://"):
            rows.append((config.to_local(url[len("file://"):]),          # Recoll writes plain paths into file:// urls, not percent-encoded ones
                         int(size) if size.isdigit() else None, int(mtime) if mtime.isdigit() and int(mtime) > 0 else None))
    return rows

def fts_matches(terms, confs, cap=FTS_CAP, cancel=None, words=()):
    """Paths whose contents match a Recoll query, from the given content indexes, with sizes and mtimes, in relevance order.
    Raises FtsError when Recoll cannot parse the words."""
    def stamp(c):       # a rebuilt index (the user-dirs one, from Settings > Indexing) must not be answered from the cache
        try:
            return os.stat(os.path.join(c, "xapiandb")).st_mtime_ns
        except OSError:
            return 0
    key = (terms, tuple(confs), tuple(stamp(c) for c in confs), cap, words)
    with _fts_lock:
        if key in _fts_cache:
            return _fts_cache[key]
    from concurrent.futures import ThreadPoolExecutor
    with ThreadPoolExecutor(max_workers=min(16, max(1, len(confs)))) as ex:
        per_index = list(ex.map(lambda c: _recoll_index(c, terms, cap, cancel, words), confs))      # index order kept: it is the relevance tie-break
    rows, seen = [], set()
    for found in per_index:
        for path, size, mtime in found:
            if path not in seen:
                seen.add(path)
                rows.append({"remote": path, "size": size, "mtime": mtime})
    with _fts_lock:
        _fts_cache.clear()
        _fts_cache[key] = rows
    return rows

PATH_TAG = re.compile(r'(?<!!)//path\s+(?!!)((?:"[^"]*"|[^\s"])+)')  # negated forms stay for split_tags

def split_path_tags(text):
    """'//path gdrive/"part 3" rest' -> (['gdrive/"part 3"'], 'rest'). Quotes keep spaces inside a segment."""
    values = [m.group(1) for m in PATH_TAG.finditer(text)]
    return values, PATH_TAG.sub(" ", text).strip()

FTS_TOKEN = re.compile(r"^/(?:fts|full-text-search)(?:/([\w.-]+))?$")
CHROMA_TOKEN = re.compile(r"^/(?:chroma|semantic)(?:/([\w.-]+))?$")

def content_verb(q):
    """Finds the first /fts or /chroma verb anywhere in a query: (kind, words before it, index, words after it) or None.
    Everything before the verb is the ordinary name/path filter (default function); the verb then searches the
    contents of exactly the files that filter lets through. A //tag owns the token after it, so `//path /fts` is no verb."""
    toks = filesearch.tokens(q)
    i = 0
    while i < len(toks):
        t = toks[i]
        if t.startswith("//") or t.startswith("!//"):
            i += 2
            continue
        for kind, rx in (("fts", FTS_TOKEN), ("chroma", CHROMA_TOKEN)):
            m = rx.match(t)
            if m:
                return kind, " ".join(toks[:i]), m.group(1), " ".join(toks[i + 1:])
        i += 1
    return None

def make_prefilter(before, whole):
    """A predicate (path, size, mtime) -> bool for the name filter written before a content verb, or None if there is
    none: words must occur in the full path (case-insensitive), !words must not, plus //name //path //size //dm //mime //ext
    and their negations, exactly as in name search."""
    from filesearch import split_mime_all, split_tags, split_neg_terms, matches_mime, _size_ok, _date_ok, path_matches, name_has
    if not before.strip():
        return None
    wanted, not_wanted, rest = split_mime_all(before)
    paths, rest = split_path_tags(rest)
    tags, rest = split_tags(rest)
    pos, neg = split_neg_terms(rest)
    hidden = filesearch.hidden_folders(whole)
    def ok(path, size, mtime):
        low = path.lower()
        base = low.rsplit("/", 1)[-1]
        if any(not name_has(low, t) for t in pos) or any(name_has(low, t) for t in neg):
            return False
        if (wanted and not matches_mime(path, wanted)) or (not_wanted and matches_mime(path, not_wanted)):
            return False
        if any(path.startswith(f) for f in hidden):
            return False
        if not all(path_matches(path, v) for v in paths) or any(path_matches(path, v) for v in tags["!path"]):
            return False
        if not all(name_has(base, t) for t in tags["name"]) or any(name_has(base, t) for t in tags["!name"]):
            return False
        if tags["size"] or tags["!size"]:
            if not all(_size_ok(size, c) for c in tags["size"]) or any(_size_ok(size, c) for c in tags["!size"]):
                return False
        if tags["dm"] or tags["!dm"]:
            if mtime is None:
                mtime = name_attrs(path)[1]
            if not all(_date_ok(mtime, c) for c in tags["dm"]) or any(_date_ok(mtime, c) for c in tags["!dm"]):
                return False
        return True
    return ok

def fts_pick_indexes(via, terms):
    """Which content indexes a /fts query searches: `/fts/<index> terms` names one (a unique prefix of the
    index folder name is enough); a leading bare word that is exactly an index name also selects it.
    Returns (confs, terms, error)."""
    indexes = fts_indexes()
    names = {fts_name(c): c for c in indexes}
    if not via:
        first, _, rest = terms.strip().partition(" ")
        if first in names:
            return [names[first]], rest, None
        return indexes, terms, None
    hit = [n for n in names if n == via] or [n for n in names if n.startswith(via)]
    if len(hit) != 1:
        return [], terms, f"no content index named '{via}'" if not hit else f"'{via}' matches several indexes: {', '.join(hit)}"
    return [names[hit[0]]], terms, None

PAGES_SORT_CAP = 5000          # /s/pages orders at most this many matches (those first by the other keys)

def apply_sort(rows, sort, desc):
    """Orders result rows by a comma list of name, path, size, date, ext, depth, pages (ties fall back to path order).
    `sort` None keeps the engine's own order (relevance for /fts). `pages` counts the pages of local PDFs (cached,
    counted in parallel, up to ~20 s for a cold cache); rows with no page count (not a PDF) come last in both directions."""
    if not sort:
        return rows
    keyfn = {"name": lambda r: r["remote"].rsplit("/", 1)[-1].lower(),
             "path": lambda r: r["remote"].lower(),
             "size": lambda r: r["size"] or 0,
             "date": lambda r: r["mtime"] or 0,
             "ext": lambda r: (r["remote"].rsplit("/", 1)[-1].rpartition(".")[2].lower() if "." in r["remote"].rsplit("/", 1)[-1] else ""),
             "depth": lambda r: r["remote"].count("/"),
             "pages": lambda r: r.get("pages") or 0}
    names = [k for k in sort.split(",") if k in keyfn]
    if not names:
        return rows
    keys = [keyfn[k] for k in names]
    order = lambda rs, ks: sorted(rs, key=lambda r: (tuple(k(r) for k in ks), r["remote"].lower()), reverse=desc)
    if "pages" not in names:
        return order(rows, keys)
    add_pages(rows, wait=90)
    has = [r for r in rows if r.get("pages")]
    none = [r for r in rows if not r.get("pages")]
    return order(has, keys) + order(none, [keyfn[k] for k in names if k != "pages"])

def recoll_terms(text):
    """The words after a content verb as a Recoll query: `!word` (this DSL's negation) becomes Recoll's `-word`."""
    out = []
    for t in filesearch.tokens(text):
        out.append("-" + t[1:] if t.startswith("!") and len(t) > 1 else t)
    return " ".join(out)

def fts_query(text, sort, desc, offset, limit, via=None, before="", explicit=False, skip_ext=(), cancel=None):
    """/fts <recoll terms> [//mime kind] [//name x] [//path x] [//size >5M] [//dm 2024]: only content-indexed files can match.
    Searches every content index; //path narrows by folder. Relevance order unless a sort is explicit."""
    from filesearch import split_mime_all, split_tags, matches_mime, _size_ok, _date_ok, path_matches, hidden_folders, name_has
    wanted, not_wanted, rest = split_mime_all(text)
    paths, rest = split_path_tags(rest)
    tags, terms = split_tags(rest)
    if content_verb(terms):
        return [], 0, "only one /fts or /chroma per query", None
    terms = recoll_terms(terms)
    confs, terms, err = fts_pick_indexes(via, terms)
    if err:
        return [], 0, err, None
    if not terms.strip():
        return [], 0, "/fts needs some words to look for inside files", None
    hidden = hidden_folders(text)
    prefilter = make_prefilter(before, before + " " + text)
    if not any(not t.startswith("-") for t in filesearch.tokens(terms)):
        return [], 0, "/fts needs at least one word that must occur (a search of only -words would list every other file)", None
    try:
        pool = fts_matches(terms.strip(), confs, cancel=cancel, words=push_words(before))
    except FtsError as e:
        return [], 0, str(e), None
    except FtsCancelled:
        return [], 0, None, None
    if prefilter:
        pool = [r for r in pool if prefilter(r["remote"], r["size"], r["mtime"])]
    if skip_ext:
        pool = [r for r in pool if filesearch.kind_of(r["remote"]) not in skip_ext]
    def name(r): return r["remote"].rsplit("/", 1)[-1].lower()
    rows = [r for r in pool if (not wanted or matches_mime(r["remote"], wanted))
            and not (not_wanted and matches_mime(r["remote"], not_wanted))
            and not any(path_matches(r["remote"], v) for v in tags["!path"])
            and not any(name_has(name(r), t) for t in tags["!name"])
            and not any(_size_ok(r["size"], c) for c in tags["!size"])
            and not any(_date_ok(r["mtime"], c) for c in tags["!dm"])
            and not any(r["remote"].startswith(f) for f in hidden)
            and all(path_matches(r["remote"], v) for v in paths)
            and all(name_has(name(r), t) for t in tags["name"])
            and all(_size_ok(r["size"], c) for c in tags["size"])
            and all(_date_ok(r["mtime"], c) for c in tags["dm"])]
    rows = apply_sort(rows, sort if explicit else None, desc)
    from collections import Counter
    kinds = Counter(filesearch.kind_of(r["remote"]) or "no ext" for r in rows).most_common(5)
    stats = {"size": sum(r["size"] or 0 for r in rows), "kinds": [[k, n] for k, n in kinds]}
    return [dict(r) for r in rows[offset: offset + limit]], len(rows), None, stats     # copies: the caller edits them, the cache must not change

# ---- /chroma: semantic search over the Chroma text indexes, done by a separate on-demand worker (chroma_worker.py) -
CHROMA_URL = "http://127.0.0.1:8766"
CHROMA_RE = re.compile(r"^/(?:chroma|semantic)(?:/([\w.-]+))?(?:\s+|$)(.*)$", re.S)
_chroma_up = [0]               # bumps when the worker becomes reachable, so an idle panel re-runs its query
_chroma_starting = threading.Event()
_chroma_urls = collections.OrderedDict()      # local path -> the url stored in Chroma (for the snippets lookup)

def _chroma_wait_ready():
    try:
        for _ in range(90):
            time.sleep(2)
            try:
                urllib.request.urlopen(CHROMA_URL + "/ping", timeout=3).read()
                _chroma_up[0] += 1
                return
            except OSError:
                pass
    finally:
        _chroma_starting.clear()

def chroma_call(path, params, timeout=180):
    """(json, None) from the worker, or (None, message) while it is starting; the first call starts it."""
    try:
        with urllib.request.urlopen(CHROMA_URL + path + "?" + urllib.parse.urlencode(params), timeout=timeout) as r:
            return json.load(r), None
    except (urllib.error.URLError, ConnectionError, TimeoutError, OSError):
        if not _chroma_starting.is_set():
            _chroma_starting.set()
            subprocess.run(["systemctl", "--user", "start", "--no-block", "chroma-search.service"], capture_output=True)
            threading.Thread(target=_chroma_wait_ready, daemon=True).start()
        return None, "semantic search is starting (about 30 s the first time): the panel refreshes when it is ready"

def name_attrs(path):
    """(size, mtime) of a path from the in-memory file-name table, or (None, None)."""
    import bisect
    t = NAMES
    with t.lock:
        i = bisect.bisect_left(t.paths, path)
        if i < len(t.paths) and t.paths[i] == path:
            return t.sizes[i], t.mtimes[i]
    return None, None

def chroma_words(text):
    """Split a /chroma query body into (mime wanted, not wanted, path tags, tags, the words to embed)."""
    from filesearch import split_mime_all, split_tags
    wanted, not_wanted, rest = split_mime_all(text)
    paths, rest = split_path_tags(rest)
    tags, words = split_tags(rest)
    words = " ".join(t for t in filesearch.tokens(words) if not t.startswith("!")).replace('"', "")
    return wanted, not_wanted, paths, tags, words.strip()

CHROMA_MAX_N = 16000        # chunks per index; Chroma's SQLite backend fails above ~32k, and 20k already takes ~10 s

def chroma_query(text, sort, desc, offset, limit, via=None, before="", explicit=False, skip_ext=()):
    """/chroma <what it is about> [//mime kind] [//name x] [//path x] [//size >5M]: documents whose text is closest in
    meaning to the words (MiniLM embeddings over the content indexes), best first, one row per file with the score.
    The pool is the nearest chunks of every index, so the total is what the closest chunks cover, not every file."""
    from filesearch import matches_mime, _size_ok, _date_ok, path_matches, hidden_folders, name_has
    wanted, not_wanted, paths, tags, words = chroma_words(text)
    if content_verb(words):
        return [], 0, "only one /fts or /chroma per query", None
    if not words:
        return [], 0, "/chroma needs some words to look for inside files", None
    prefilter = make_prefilter(before, before + " " + text)
    hidden = hidden_folders(text)
    def passes(path):
        size, mtime = name_attrs(path)
        if skip_ext and filesearch.kind_of(path) in skip_ext:
            return None
        if prefilter and not prefilter(path, size, mtime):
            return None
        if (wanted and not matches_mime(path, wanted)) or (not_wanted and matches_mime(path, not_wanted)):
            return None
        base = path.rsplit("/", 1)[-1].lower()
        if (any(path_matches(path, v) for v in tags["!path"]) or any(name_has(base, t) for t in tags["!name"])
                or any(_size_ok(size, c) for c in tags["!size"]) or any(path.startswith(f) for f in hidden)
                or not all(path_matches(path, v) for v in paths) or not all(name_has(base, t) for t in tags["name"])
                or not all(_size_ok(size, c) for c in tags["size"])
                or any(_date_ok(mtime, c) for c in tags["!dm"]) or not all(_date_ok(mtime, c) for c in tags["dm"])):
            return None
        return size, mtime
    def path_of(h):
        url = h["url"]
        return config.to_local(urllib.parse.unquote(url[len("file://"):])) if url.startswith("file://") else url
    filtered = bool(prefilter or wanted or not_wanted or paths or any(tags.values()))
    n = max(2000 if filtered else 400, 8 * (offset + limit))
    while True:
        res, err = chroma_call("/search", {"q": words, "via": via or "", "n": n})
        if res is None:
            return [], 0, err, None
        if res["errors"]:
            return [], 0, "; ".join(res["errors"]), None
        if not filtered or n >= CHROMA_MAX_N or sum(1 for h in res["hits"] if passes(path_of(h))) >= 20:
            break
        n = CHROMA_MAX_N            # few survivors of the filters: look much deeper (about 8 s) before giving up
    best = {}
    for h in res["hits"]:
        path = path_of(h)
        if path not in best or h["score"] > best[path]["score"]:
            best[path] = h
            _chroma_urls[path] = h["url"]
            _chroma_urls.move_to_end(path)
    while len(_chroma_urls) > 20000:
        _chroma_urls.popitem(last=False)
    rows = []
    for path, h in best.items():
        ok = passes(path)
        if ok:
            rows.append({"remote": path, "size": ok[0], "mtime": ok[1], "score": h["score"]})
    rows.sort(key=lambda r: -r["score"])
    rows = apply_sort(rows, sort if explicit else None, desc)
    kinds = collections.Counter(filesearch.kind_of(r["remote"]) or "no ext" for r in rows).most_common(5)
    stats = {"size": sum(r["size"] or 0 for r in rows), "kinds": [[k, n] for k, n in kinds]}
    return rows[offset: offset + limit], len(rows), None, stats

def chroma_snippets(remote, text):
    """The chunks of one file closest to the query: [{"page": None, "text": ..., "ranges": []}]."""
    cv = content_verb(text)
    if not cv or cv[0] != "chroma":
        return [], "not a /chroma query"
    _, _, _, _, words = chroma_words(cv[3])
    if not words:
        return [], None
    url = _chroma_urls.get(remote) or ("file://" + remote)
    res, err = chroma_call("/doc", {"url": url, "q": words, "via": cv[2] or "", "n": 3}, timeout=60)
    if res is None:
        return [], err
    return [{"page": None, "text": h["text"], "ranges": []} for h in res["hits"]], ("; ".join(res["errors"]) or None)

_snip_dbs = {}
_snip_lock = threading.Lock()

class _Mark:
    """Recoll highlight methods: control characters around each match, turned into ranges below."""
    def startMatch(self, i): return "\x01"
    def endMatch(self): return "\x02"

def fts_snippets(remote, text):
    """Recoll's own snippets for one file under a /fts query (its default context and occurrence limits):
    [{"page": n|None, "text": plain text, "ranges": [[start, end], ...]}]."""
    import html
    from recoll import recoll
    from filesearch import split_mime, split_tags
    cv = content_verb(text)
    if not cv or cv[0] != "fts":
        return [], "not a /fts query"
    _, rest = split_mime(cv[3])
    _, rest = split_path_tags(rest)
    _, terms = split_tags(rest)
    confs, terms, err = fts_pick_indexes(cv[2], terms.strip())
    terms = terms.strip()
    if err or not terms:
        return [], err
    if remote.lower().endswith(gron_rvt.REVIT_EXT):
        # Revit matches are shown as gron lines (json.levels[3].name = "Level 1";): where in the model, and what it says
        snips = gron_rvt.gron_snippets(gron_rvt.revit_text(remote), terms)
        if snips:
            return snips, None
    with _snip_lock:
      for attempt in (0, 1):
        for conf in confs:
            if attempt:
                _snip_dbs.pop(conf, None)   # a reindex since the connection was opened: it does not see the new documents
            if conf not in _snip_dbs:
                _snip_dbs[conf] = recoll.connect(confdir=conf)
            q = _snip_dbs[conf].query()
            q.execute(terms)
            for _ in range(5000):
                doc = q.fetchone()
                if doc is None:
                    break
                if urllib.parse.unquote(doc.url[len("file://"):]) not in (config.to_index(remote), remote):   # remote itself: indexes built on this host over the NFS mount
                    continue
                out = []
                for page, _term, snip in q.getsnippets(doc, methods=_Mark()):
                    snip = html.unescape(snip) if "&" in snip else snip
                    plain, ranges, start = [], [], None
                    for ch in snip:
                        if ch == "\x01":
                            start = sum(len(p.encode()) for p in plain)
                        elif ch == "\x02":
                            if start is not None:
                                ranges.append([start, sum(len(p.encode()) for p in plain)])
                            start = None
                        else:
                            plain.append(ch)
                    out.append({"page": page if page and page > 0 else None, "text": "".join(plain), "ranges": ranges})
                return out, None
    return [], None

THUMBS = os.path.join(config.DATA_DIR, "thumbs")

META = {}
_meta_loaded = [False]
_meta_lock = threading.Lock()

def _meta_load():
    """Sizes/dates of the photo lists, read on first use and dropped again when idle (see _idle_unloader)."""
    with _meta_lock:
        if _meta_loaded[0]:
            return
        for _stem, _folder in config.SOURCES.items():
            _p = os.path.join(config.DATA_DIR, "lists", _stem + ".json")
            if not os.path.exists(_p): continue
            for _e in json.load(open(_p, encoding="utf-8")):
                META[f"{config.REMOTE}{_folder}/{_e['Path']}"] = (_e.get("Size"), _e.get("ModTime"))
        _meta_loaded[0] = True
    _use["t"] = time.time()

def with_meta(r):
    if not _meta_loaded[0]:
        _meta_load()
    size, mtime = META.get(r["remote"], (None, None))
    r["size"], r["mtime"] = size, mtime
    return r
PORT = config.SERVER_PORT
_use = {"t": 0.0}                    # last time anything but the name table was needed
IDLE_UNLOAD_S = float(os.environ.get("IDLE_UNLOAD_S", "600"))
_q_lock = threading.Lock()          # one query at a time (onnx session is not re-entrant)
_pending = queue.LifoQueue()   # newest request first: what is on screen now beats what was scrolled past
_queued = set()
_queued_lock = threading.Lock()

_pages_cache = {}                    # (path, size, mtime) -> page count, or 0 when pdfinfo could not tell
_pages_pool = concurrent.futures.ThreadPoolExecutor(max_workers=6)
_PAGES_FILE = os.path.join(config.DATA_DIR, "pages-cache.json")
_pages_dirty = threading.Event()

def _pages_load():
    """Page counts survive restarts: a cold count of a big folder (pdfinfo over a FUSE mount) takes minutes."""
    try:
        for k, v in json.load(open(_PAGES_FILE)).items():
            path, size, mt = k.split("\t")
            _pages_cache[(path, int(size) if size != "None" else None, int(mt) if mt.lstrip("-").isdigit() else mt)] = v
    except (OSError, ValueError):
        pass

def _pages_saver():
    while True:
        _pages_dirty.wait()
        time.sleep(15)                   # batch bursts of new counts into one write
        _pages_dirty.clear()
        try:
            tmp = _PAGES_FILE + ".tmp"
            json.dump({f"{p}\t{s}\t{m}": v for (p, s, m), v in list(_pages_cache.items())}, open(tmp, "w"))
            os.replace(tmp, _PAGES_FILE)
        except OSError as e:
            print("pages cache save failed:", e, flush=True)

_pages_load()
threading.Thread(target=_pages_saver, daemon=True).start()

filesearch.ATTR_DB = os.path.expanduser(config.CFG["catalog"]["db"])    # //owner, //status ... read entry_attrs
filesearch.PAGES_FN = lambda p, size, mtime: _pages_cache.get((p, size, mtime)) or None   # //pages: counted PDFs only

_attr_facets = {"stamp": None, "value": [], "built": 0.0}
_attr_busy = threading.Lock()
ATTR_FACETS_EVERY = 600
def attr_facets():
    """Document attributes stored in the catalog (entry_attrs): [[type, files, [common values]]], most used first.
    Values are listed only for attributes with a few distinct ones (status, project, organisation ...)."""
    import sqlite3
    db = filesearch.ATTR_DB
    try:
        st = os.stat(db).st_mtime
    except OSError:
        return []
    if _attr_facets["stamp"] == st:
        return _attr_facets["value"]
    if _attr_facets["stamp"] is not None:
        # the database changes all the time and the summary takes seconds: answer with the last one, refresh behind it
        if time.time() - _attr_facets["built"] > ATTR_FACETS_EVERY and _attr_busy.acquire(blocking=False):
            def job():
                try:
                    _attr_facets_build(db, st)
                finally:
                    _attr_busy.release()
            threading.Thread(target=job, daemon=True).start()
        return _attr_facets["value"]
    return _attr_facets_build(db, st)

def _attr_facets_build(db, st):
    import sqlite3
    out = []
    try:
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        for typ, n, dist in con.execute("SELECT type, count(*), count(DISTINCT value) FROM entry_attrs GROUP BY type ORDER BY 2 DESC"):
            vals = []
            if dist <= 60:
                vals = [v for (v,) in con.execute("SELECT value FROM entry_attrs WHERE type=? AND value<>'' GROUP BY value ORDER BY count(*) DESC LIMIT 60", (typ,))]
            out.append([typ, n, vals])
        con.close()
    except sqlite3.Error:
        out = []
    _attr_facets.update(stamp=st, value=out, built=time.time())
    return out

def _count_pages(path):
    try:
        out = subprocess.run(["pdfinfo", path], capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.SubprocessError) as e:
        print("pdfinfo failed:", path, e, flush=True)
        return 0
    m = re.search(r"^Pages:\s+(\d+)", out, re.M)
    return int(m.group(1)) if m else 0

SLOW_REQ_MS = float(os.environ.get("SLOW_REQ_MS", "150"))      # any request slower than this is logged with its URL
PAGES_WAIT = float(os.environ.get("PAGES_WAIT", "0.2"))      # how long a query response waits for uncached page counts

def add_pages(results, wait=None, cache_only=False, stale=None):
    """Sets r["pages"] (page count of local PDFs). Counts not ready within `wait` seconds keep counting in the background
    and show up on the next query. A response nobody waits for any more (`stale`) starts no new counts, so typing fast
    does not queue pdfinfo runs (each may take seconds on a Drive or NFS file) behind the one that is on screen."""
    if wait is None:
        wait = PAGES_WAIT
    if stale is not None and stale():
        cache_only = True
    pending = []
    for r in results:
        path = r["remote"]
        if not (path.startswith("/") and path.lower().endswith(".pdf")):
            continue
        mt = r.get("mtime")
        if isinstance(mt, str):                 # the picker form (ISO text) and the catalog form (epoch) share one cache key
            try: mt = int(time.mktime(time.strptime(mt, "%Y-%m-%dT%H:%M:%S")))
            except ValueError: pass
        key = (path, r.get("size"), mt)
        if key in _pages_cache:
            r["pages"] = _pages_cache[key] or None
            continue
        if cache_only:                          # a metadata window never starts counting; the visible pages do that
            continue
        def job(path=path, key=key):
            _pages_cache[key] = _count_pages(path)
            _pages_dirty.set()
            return key
        pending.append((r, key, _pages_pool.submit(job)))
    if pending:
        concurrent.futures.wait([f for _, _, f in pending], timeout=wait)
        for r, key, _ in pending:
            r["pages"] = _pages_cache.get(key) or None

def thumb_path(remote):
    return os.path.join(THUMBS, hashlib.sha1(remote.encode()).hexdigest()[:16] + ".jpg")

FACECROPS = os.path.join(config.DATA_DIR, "facecrops")
HQ_DIR = os.path.join(config.DATA_DIR, "thumbs-hq")
HQ_WANT_TTL = 6.0          # a render is only worth doing while the picker still asks for it
HQ_MAX_WANTED = 64
_hq_want = collections.OrderedDict()   # remote -> last time the picker asked (newest last)
_hq_failed = set()
_hq_lock = threading.Lock()

def hq_path(remote):
    return os.path.join(HQ_DIR, hashlib.sha1(remote.encode()).hexdigest()[:16] + ".jpg")

def _hq_still_wanted(remote):
    with _hq_lock:
        t = _hq_want.get(remote)
    return t is not None and time.time() - t < HQ_WANT_TTL

def hq_worker():
    """One background render at a time, newest request first. A render is killed as soon as the picker stops asking."""
    while True:
        remote = None
        with _hq_lock:
            for r, t in reversed(_hq_want.items()):
                if time.time() - t < HQ_WANT_TTL and r not in _hq_failed and not os.path.exists(hq_path(r)):
                    remote = r
                    break
        if remote is None:
            time.sleep(0.2)
            continue
        dst = hq_path(remote)
        os.makedirs(HQ_DIR, exist_ok=True)
        proc = subprocess.Popen(["nice", "-n", "15", "pdftoppm", "-jpeg", "-jpegopt", "quality=90", "-f", "1", "-l", "1",
                                 "-scale-to", "1000", "-singlefile", remote, dst[:-len(".jpg")]],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        aborted = False
        while proc.poll() is None:
            if not _hq_still_wanted(remote):
                proc.kill(); proc.wait(); aborted = True
                break
            time.sleep(0.1)
        if not aborted and proc.returncode != 0:
            with _hq_lock:
                _hq_failed.add(remote)
        if aborted and os.path.exists(dst):
            os.remove(dst)

def display_folder(d):
    """Mount path -> the short form people type: gdrive/..., ~/..."""
    mount = os.path.expanduser(config.CFG["mount_root"])
    if d.startswith(mount + "/"):
        return "gdrive/" + d[len(mount) + 1:]
    home = os.path.expanduser("~")
    return "~/" + d[len(home) + 1:] if d.startswith(home + "/") else d

_paths_cache = {"frag": None, "rows": []}      # the last //path fragment and its folder list (the picker pages through it)

def path_candidates(frag, offset, top):
    """Folders matching a //path fragment, in order: (total, page)."""
    if _paths_cache["frag"] != frag:
        rows = [display_folder(d) for d in NAMES.dirs if path_matches(display_folder(d), frag)]
        _paths_cache["frag"], _paths_cache["rows"] = frag, rows
    rows = _paths_cache["rows"]
    return len(rows), rows[offset: offset + top]

FACE_POOL = []
_face_pool_lock = threading.Lock()

def face_crop_path(face):
    """Path of a face's cached crop if it exists, else ''."""
    dst = os.path.join(FACECROPS, hashlib.sha1(face["id"].encode()).hexdigest()[:16] + ".jpg")
    return dst if os.path.exists(dst) else ""

def warm_face_pool(n=400):
    """Cut crops for a fixed sample of faces in the background, so the face pane is instant."""
    rows = search.face_pane(n, seed=7)
    for r in rows:
        if face_crop(r):
            with _face_pool_lock:
                FACE_POOL.append(r)
    print(f"face pool ready: {len(FACE_POOL)} crops", file=sys.stderr, flush=True)

def face_crop(face):
    """A square crop around one detected face, 160 px, cached; '' when the photo cannot be read."""
    dst = os.path.join(FACECROPS, hashlib.sha1(face["id"].encode()).hexdigest()[:16] + ".jpg")
    if os.path.exists(dst):
        return dst
    remote = face["remote"]
    if remote.startswith(config.CFG["rclone_remote"]):
        remote = os.path.join(os.path.expanduser(config.CFG["mount_root"]), remote[len(config.CFG["rclone_remote"]):])
    if not remote.startswith("/"):
        return ""
    img = cv2.imread(remote)
    if img is None:
        return ""
    h, w = img.shape[:2]
    x1, y1, x2, y2 = face["bbox"]
    side = max(x2 - x1, y2 - y1) * 1.6
    cx, cy = (x1 + x2) / 2, (y1 + y2) / 2
    a, b = int(max(0, cx - side / 2)), int(max(0, cy - side / 2))
    crop = img[b:min(h, int(cy + side / 2)), a:min(w, int(cx + side / 2))]
    if crop.size == 0:
        return ""
    os.makedirs(FACECROPS, exist_ok=True)
    cv2.imwrite(dst, cv2.resize(crop, (160, 160), interpolation=cv2.INTER_AREA), [cv2.IMWRITE_JPEG_QUALITY, 85])
    return dst

def make_pdf_thumb(remote, dst):
    """First page of a PDF as a 256 px JPEG (poppler's pdftoppm; -singlefile writes <base>.jpg)."""
    os.makedirs(THUMBS, exist_ok=True)
    base = dst[:-len(".jpg")]
    subprocess.run(["pdftoppm", "-jpeg", "-jpegopt", "quality=85", "-f", "1", "-l", "1",
                    "-scale-to", "256", "-singlefile", remote, base],
                   capture_output=True, timeout=120)

# Revit files: the preview Revit saved in the file, else (families) a render from rvt-ballet / rvt-sheets (rfathumb/rfathumb.py)
REVIT_EXT = (".rfa", ".rvt", ".rte", ".rft")
RFATHUMB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "rfathumb", "rfathumb.py")
RFATHUMB_PY = os.path.expanduser(os.environ.get("RFATHUMB_PY", "~/.local/share/rfathumb/venv/bin/python"))
_revit_slots = threading.BoundedSemaphore(2)          # a family render converts the file (CPU + ~200 MB): at most two at a time

def make_revit_thumb(remote, dst):
    path = remote if remote.startswith("/") else None
    if path is None and remote.startswith(config.REMOTE):
        cand = os.path.join(os.path.expanduser(config.CFG["mount_root"]), remote[len(config.REMOTE):])
        path = cand if os.path.exists(cand) else None
    ok = False
    if path:
        os.makedirs(THUMBS, exist_ok=True)
        with _revit_slots:
            try:
                r = subprocess.run(["nice", "-n", "15", RFATHUMB_PY if os.path.exists(RFATHUMB_PY) else sys.executable, RFATHUMB, path, dst, "256"],
                                   capture_output=True, text=True, timeout=420)
                ok = r.returncode == 0 and os.path.exists(dst)
                if not ok and r.returncode not in (0, 2): print("rfathumb failed", remote, r.stderr[-400:], file=sys.stderr, flush=True)
            except subprocess.TimeoutExpired:
                print("rfathumb timeout", remote, file=sys.stderr, flush=True)
    if not ok:                                  # nothing drawable: the type icon, so the page stops waiting for this file
        icon = icon_for(remote)
        if icon:
            img = cv2.imread(icon, cv2.IMREAD_UNCHANGED)
            if img is not None:
                if img.ndim == 3 and img.shape[2] == 4:
                    a = img[:, :, 3:4].astype(np.float32) / 255.0
                    img = (img[:, :, :3] * a + 255 * (1 - a)).astype(np.uint8)
                os.makedirs(THUMBS, exist_ok=True); cv2.imwrite(dst, img, [cv2.IMWRITE_JPEG_QUALITY, 85])

def make_thumb(remote):
    dst = thumb_path(remote)
    if os.path.exists(dst): return
    if remote.lower().endswith(".pdf") and remote.startswith("/"):
        make_pdf_thumb(remote, dst)
        return
    if remote.lower().endswith(REVIT_EXT):
        make_revit_thumb(remote, dst)
        return
    if remote.startswith("/"):                 # local file from the file-name index
        data = open(remote, "rb").read()
    else:
        # through the rclone mount when it has the file (its cache makes this much quicker than a fresh
        # `rclone cat`, which costs several seconds of start-up per file); rclone cat is the fallback
        data = b""
        if remote.startswith(config.REMOTE):
            try:
                data = open(os.path.join(os.path.expanduser(config.CFG["mount_root"]), remote[len(config.REMOTE):]), "rb").read()
            except OSError:
                data = b""
        if not data:
            data = subprocess.run(["rclone", "cat", remote], capture_output=True).stdout
    img = cv2.imdecode(np.frombuffer(data, np.uint8), cv2.IMREAD_COLOR)
    if img is None: return
    os.makedirs(THUMBS, exist_ok=True)
    h, w = img.shape[:2]; s = 256 / max(h, w)
    img = cv2.resize(img, (max(1, round(w * s)), max(1, round(h * s))), interpolation=cv2.INTER_AREA)
    cv2.imwrite(dst, img, [cv2.IMWRITE_JPEG_QUALITY, 85])

def thumb_worker():
    # thumbnails are background work: a low priority for this thread (and for the pdftoppm it starts) keeps
    # the interactive queries from competing with them for the CPU
    try: os.setpriority(os.PRIO_PROCESS, threading.get_native_id(), 15)
    except OSError: pass
    while True:
        remote, tag = _pending.get()
        try:
            if tag is not None and tag[1] < _latest_seq.get(tag[0], 0):
                continue                          # asked for by a query that has been typed past: not needed any more
            make_thumb(remote)
        except Exception as e: print("thumb failed", remote, e, file=sys.stderr, flush=True)
        finally:
            with _queued_lock: _queued.discard(remote)

def enqueue(remote, tag=None):
    if os.path.exists(thumb_path(remote)): return True
    with _queued_lock:
        if remote not in _queued:
            _queued.add(remote); _pending.put((remote, tag))
    return False

# ---- view settings: defaults in the picker's settings file, overridden per query by verbs ------------------
SETTINGS_PATH = os.path.expanduser("~/.config/indexes/picker-settings.json")
SETTINGS_DEFAULT = {"show_backup_restic": False, "show_backup_btrfs": False,
                    "show_fts_rvt": True, "show_fts_dwg": True, "default_exclude": ".dat, .rws, //mime directory, /dotfiles"}
# file formats a content search (/fts, /chroma) can leave out: Revit (project, family, template, family template) and
# AutoCAD drawings. Both have their own Recoll index (revit, dwg; see index_cad.py).
FTS_FORMATS = {"show_fts_rvt": {"rvt", "rfa", "rte", "rft"}, "show_fts_dwg": {"dwg", "dxf", "dwt"}}
_settings = {"mtime": None, "value": dict(SETTINGS_DEFAULT)}
VIEW_VERBS = {
    "/show-backup": (("show_backup_restic", "show_backup_btrfs"), True),
    "/hide-backup": (("show_backup_restic", "show_backup_btrfs"), False),
    "/show-backup-restic": (("show_backup_restic",), True), "/hide-backup-restic": (("show_backup_restic",), False),
    "/show-backup-btrfs": (("show_backup_btrfs",), True), "/hide-backup-btrfs": (("show_backup_btrfs",), False),
    "/show-fts-rvt": (("show_fts_rvt",), True), "/hide-fts-rvt": (("show_fts_rvt",), False),
    "/show-fts-dwg": (("show_fts_dwg",), True), "/hide-fts-dwg": (("show_fts_dwg",), False),
}

def picker_settings():
    """The settings file (re-read when it changes), over the defaults; a missing or broken file means defaults."""
    try:
        m = os.path.getmtime(SETTINGS_PATH)
    except OSError:
        m = None
    if m != _settings["mtime"]:
        value = dict(SETTINGS_DEFAULT)
        try:
            value.update({k: (str(v) if k == "default_exclude" else bool(v))
                          for k, v in json.load(open(SETTINGS_PATH)).items() if k in SETTINGS_DEFAULT})
        except (OSError, ValueError):
            pass
        _settings.update(mtime=m, value=value)
    return dict(_settings["value"])

# /dotfiles is the path filter "has a dot component" (`/.`); !/dotfiles leaves such paths out
DOTFILES_TERMS = {"/dotfiles": "/.", "!/dotfiles": "!/."}

# ---- column verbs: /at /add-type, /rt /remove-type, /ft /filter-type (query-dsl.md "filter-type, add-type, remove-type") ----
COL_VERBS = {"/at": "at", "/add-type": "at", "/rt": "rt", "/remove-type": "rt", "/ft": "ft", "/filter-type": "ft"}
_COL_GLUED = re.compile(r"^/(at|add-type|rt|remove-type|ft|filter-type)/(.+)$", re.I)
BUILTIN_COLS = ["name", "path", "size", "pages", "date"]          # the columns every client shows by default

def take_column_ops(toks):
    """(tokens without the column verbs, [(op, keys)]). `/at keys` takes the next token as its keys when that token is a plain
    keys token (not quoted, not negated, not starting with /); a closed verb with no keys token is inert. The glued form
    /at/keys is the legacy spelling."""
    kept, ops, i = [], [], 0
    while i < len(toks):
        t = toks[i]
        m = _COL_GLUED.match(t)
        if m:
            ops.append((COL_VERBS["/" + m.group(1).lower()], m.group(2))); i += 1; continue
        if t[:1] == "!" and t[1:].lower() in COL_VERBS:          # negation only means something on a row filter: consumes its keys, changes nothing
            nxt = toks[i + 1] if i + 1 < len(toks) else ""
            i += 2 if nxt and nxt[0] not in '"!/' else 1
            continue
        op = COL_VERBS.get(t.lower())
        if op:
            nxt = toks[i + 1] if i + 1 < len(toks) else ""
            if nxt and nxt[0] not in '"!/':
                ops.append((op, nxt)); i += 2
            else:
                i += 1                                        # inert: takes nothing
            continue
        kept.append(t); i += 1
    return kept, ops

def column_vocabulary():
    seen, out = set(), []
    for n in BUILTIN_COLS + [a[0] for a in attr_facets()]:
        if n not in seen:
            seen.add(n); out.append(n)
    return out

BUILTIN_COL_INFO = {"name": "file name", "path": "folder path", "size": "file size", "pages": "PDF page count", "date": "date modified"}

def column_info():
    """{column: short description} for the /at /rt /ft completion: built-ins described, attributes with file count and sample values."""
    info = dict(BUILTIN_COL_INFO)
    for typ, n, vals in attr_facets():
        if typ in info:
            continue
        info[typ] = f"{n:,} files" + (" · " + ", ".join(vals[:3]) if vals else "")
    if "owner" in info:
        info["owner"] = "file owner (NTFS account) or document-system owner · " + info["owner"]
    return info

def resolve_columns(ops):
    """Ordered column names: the defaults, then the ops left to right. Keys are a comma list; each is a case-insensitive
    substring (union). /at appends the matches not yet shown, /rt removes them, /ft keeps only them."""
    cur = list(BUILTIN_COLS)
    if not ops:
        return cur
    vocab = column_vocabulary()
    for op, keys in ops:
        ks = [k.strip().lower() for k in keys.split(",") if k.strip()]
        if not ks:
            continue
        def hit(n): return any(k in n.lower() for k in ks)
        if op == "at":
            exact = [n for n in vocab if n.lower() in ks]
            for n in exact + [n for n in vocab if hit(n) and n not in exact]:
                if n not in cur:
                    cur.append(n)
        elif op == "rt":
            cur = [n for n in cur if not hit(n)]
        else:
            cur = [n for n in cur if hit(n)]
    return cur

def attach_attrs(results, columns):
    """results[i]["attrs"] = {column: value} for the document-attribute columns shown, read from the catalog by path."""
    extra = [c for c in columns if c not in BUILTIN_COLS]
    if not extra or not results:
        return
    import sqlite3
    try:
        con = sqlite3.connect(f"file:{filesearch.ATTR_DB}?mode=ro", uri=True)
    except sqlite3.Error:
        return
    try:
        paths = list({r["remote"] for r in results})
        want = {c.lower(): c for c in extra}
        by_path = {}
        for i in range(0, len(paths), 400):
            part = paths[i:i + 400]
            q = ",".join("?" * len(part))
            for pth, typ, val in con.execute(
                    f"SELECT e.path, a.type, a.value FROM entries e JOIN entry_attrs a ON a.entry_id=e.id "
                    f"WHERE e.path IN ({q}) AND a.type IN ({','.join('?' * len(extra))})", part + extra):
                by_path.setdefault(pth, {}).setdefault(typ, val)
        for r in results:
            r["attrs"] = by_path.get(r["remote"], {})
    except sqlite3.Error:
        pass
    finally:
        con.close()

def view_options(q):
    """(query without the view verbs, effective view options). Verbs apply left to right, so a later one wins;
    /show-backup and /hide-backup set both backup kinds, the specific ones set just one."""
    opts = picker_settings()
    opts["explicit"] = set()                  # the settings a verb in this very query set (never stored)
    toks, opts["col_ops"] = take_column_ops([DOTFILES_TERMS.get(t.lower(), t) for t in filesearch.tokens(q)])
    if opts["col_ops"]:
        q = " ".join(toks)
    if not any(t.lower() in VIEW_VERBS for t in toks):
        return " ".join(toks) if (opts["col_ops"] or any(t != u for t, u in zip(toks, filesearch.tokens(q)))) else q, opts
    kept = []
    for t in toks:
        v = VIEW_VERBS.get(t.lower())
        if v is None:
            kept.append(t)
        else:
            for name in v[0]:
                opts[name] = v[1]
                opts["explicit"].add(name)
    return " ".join(kept), opts

# ---- backups: tables of their own (restic, btrfs snapshots), loaded in the background the first time a query asks --
BACKUPS = {
    "restic": {"table": filesearch.ResticTable(os.path.join(os.path.dirname(NAMES.db_path), "catalog-restic.db")),
               "loading": threading.Event(), "setup": "restic_store.py migrate", "name": "restic backups"},
    "btrfs": {"table": filesearch.BtrfsTable(os.path.join(os.path.dirname(NAMES.db_path), "catalog-btrfs.db")),
              "loading": threading.Event(), "setup": "btrfs_store.py build", "name": "btrfs snapshots"},
}

for _b in BACKUPS.values():
    _b["table"].compact = NAMES.compact       # the backup tables are mapped from snapshots too

def _backup_load(b):
    try:
        b["table"].load()
    except Exception as e:
        print(f"{b['name']} table load failed:", repr(e), file=sys.stderr, flush=True)
    finally:
        b["loading"].clear()

def backup_table(kind):
    """(table or None, status message or None). Starts a background (re)load when there is no table yet or the store
    changed; the answer meanwhile comes without those rows and says so."""
    b = BACKUPS[kind]
    t = b["table"]
    if not os.path.exists(t.db_path):
        return None, f"no {b['name']} index yet (run: {b['setup']})"
    stale = (not t.paths) or t._stale_marker() > t.loaded_mtime
    if stale and not b["loading"].is_set():
        b["loading"].set()
        threading.Thread(target=_backup_load, args=(b,), daemon=True).start()
    if not t.paths:
        return None, f"{b['name']} are loading (first use, about 10 s): the panel refreshes when they are ready"
    return t, None

# ---- a picker types faster than queries finish: remember the newest request of each client and drop older ones ----
_latest_seq = {}
_latest_lock = threading.Lock()

def note_request(cid, seq):
    """Register a request; returns a function telling whether a newer one from the same client has arrived."""
    if not cid or not seq:
        return None
    with _latest_lock:
        if seq > _latest_seq.get(cid, 0):
            _latest_seq[cid] = seq
        if len(_latest_seq) > 64:
            for k in list(_latest_seq)[:32]:
                _latest_seq.pop(k, None)
    return lambda: seq < _latest_seq.get(cid, 0)

def delta_token():
    """Shared secret for POST /delta (the live file-change feed); created on first use, readable only by the user."""
    path = NAMES.db_path + ".delta-token"
    try:
        return open(path).read().strip()
    except OSError:
        tok = secrets.token_hex(24)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(tok)
        return tok

DELTA_TOKEN = None

def thumb_fields(r, nothumb, tag):
    if nothumb:
        r["thumb"], r["ready"] = "", True
    elif r["remote"].lower().endswith(IMAGE_EXT) or r["remote"].lower().endswith(".pdf") or r["remote"].lower().endswith(REVIT_EXT):
        r["thumb"] = thumb_path(r["remote"])
        r["ready"] = enqueue(r["remote"], tag)
    else:
        r["thumb"] = icon_for(r["remote"])
        r["ready"] = bool(r["thumb"])

def file_reply(q, view, sort, desc, offset, top, explicit, nothumb=False, tag=None, stale=None, keep=True):
    """The /query answer for a file-name or content search (everything but the photo verbs)."""
    rest = q[len("//file"):].strip() if q.startswith("//file") else q
    cv = content_verb(rest)                 # /fts or /chroma, with the name filter written before it
    # default exclude: comma separated: extensions (`.dat`) or `//mime kind` terms left out of every search, as typed `!//ext .dat`
    for x in re.split(r"[,\n]+", view.get("default_exclude") or ""):
        x = " ".join(x.split())
        if x.lower() == "/dotfiles":
            if "/." in filesearch.tokens(rest) + (filesearch.tokens(cv[1]) if cv else []):
                continue                    # the query asks for dotfiles itself: no default hiding
            x = "/."
        elif re.fullmatch(r"[\w+-]+|\.[\w+-]+", x) or re.fullmatch(r"//ext \.?[\w+-]+", x):
            x = "//ext ." + x.split()[-1].lstrip(".")
        elif not re.fullmatch(r"//mime [\w.+-]+", x):
            continue
        if cv:
            cv = (cv[0], (f"!{x} " + cv[1]).strip(), cv[2], cv[3])
        else:
            rest = (f"!{x} " + rest).strip()
    # always hidden, in every mod+1 search app (they all query this server): Windows' Thumbs.db files,
    # unless the query itself names them
    if "thumbs.db" not in (rest + " " + (cv[1] if cv else "")).lower():
        if cv:
            cv = (cv[0], ("!//name Thumbs.db " + cv[1]).strip(), cv[2], cv[3])
        else:
            rest = ("!//name Thumbs.db " + rest).strip()
    errors = []
    skip_ext = set()                         # formats the view settings leave out of content searches
    for flag, exts in FTS_FORMATS.items():
        if not view[flag]:
            skip_ext |= exts
    if cv:
        try:
            if cv[0] == "fts":
                results, count, err, stats = fts_query(cv[3], sort, desc, offset, top, cv[2], cv[1], explicit or sort != "date", skip_ext, stale)
            else:
                results, count, err, stats = chroma_query(cv[3], sort, desc, offset, top, cv[2], cv[1], explicit or sort != "date", skip_ext)
        except Exception as e:      # a bad query must come back as an error line, not a dropped connection
            import traceback; traceback.print_exc()
            results, count, err, stats = [], 0, f"/{cv[0]} failed: {e}", None
        errors = [err] if err else []
    else:
        extras = []
        for kind in ("restic", "btrfs"):
            if view[f"show_backup_{kind}"]:
                t, note = backup_table(kind)
                if note:
                    errors.append(note)
                extras.append(t)
        if "pages" in sort.split(","):
            # page counts exist only after the match list is known: take the first PAGES_SORT_CAP matches
            # (ordered by the other keys), count, sort, then cut the requested window
            other = ",".join(k for k in sort.split(",") if k != "pages") or "date"
            allrows, count, stats = NAMES.query(rest, other, desc, 0, PAGES_SORT_CAP, extras=extras, cancel=stale, keep=keep)
            results = apply_sort(allrows, sort, desc)[offset:offset + top]
        else:
            results, count, stats = NAMES.query(rest, sort, desc, offset, top, extras=extras, cancel=stale, keep=keep)
    for r in results:
        r.setdefault("score", None)
        wp = localcfg.to_windows(r["remote"])
        if wp: r["winpath"] = wp
        thumb_fields(r, nothumb, tag)
        # the catalog stores epoch seconds; the picker expects the same ISO text photos use
        if isinstance(r.get("mtime"), int):
            r["mtime"] = None if r["mtime"] < 172800 or r["mtime"] in (filesearch.UNKNOWN_MTIME, 123456789) else time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(r["mtime"]))
    add_pages(results, cache_only=nothumb, stale=stale)
    columns = resolve_columns(view["col_ops"])
    attach_attrs(results, columns)
    return {"count": count, "results": results, "errors": errors, "stats": stats, "columns": columns}

# ---- the opening view (empty query, first page) of the search apps, computed ahead of time --------------------------
# Opening a picker must show results at once, so the answer is not computed on request: a background thread keeps it up
# to date as the catalog changes (the same live feed that keeps the name table current), and /query hands it out.
READY_EVERY = float(os.environ.get("READY_EVERY", "10"))    # recompute at most this often while files keep changing
READY_VIEWS = 4                                              # distinct (settings, sort, page size) combinations kept
_ready = collections.OrderedDict()                           # key -> {"args", "ver", "reply"}
_ready_lock = threading.Lock()

def _ready_build(key, args):
    ver = NAMES._ver
    view, sort, desc, top = args
    reply = file_reply("", dict(view), sort, desc, 0, top, False, keep=False)
    if not reply["errors"]:                                  # e.g. a backup table still loading: not worth keeping
        with _ready_lock:
            _ready[key] = {"args": args, "ver": ver, "reply": reply}
            while len(_ready) > READY_VIEWS:
                _ready.popitem(last=False)
    return reply

def ready_reply(view, sort, desc, top, tag=None):
    """A window's first request gets the kept answer at once; a later one (its live refresh) a current one."""
    key = json.dumps([view, sort, desc, top], sort_keys=True, default=str)
    with _ready_lock:
        hit = _ready.get(key)
        if hit:
            _ready.move_to_end(key)
    if not hit or (tag and tag[1] > 1 and hit["ver"] != NAMES._ver):
        return _ready_build(key, (dict(view), sort, desc, top))
    results = [dict(r) for r in hit["reply"]["results"]]
    for r in results:
        thumb_fields(r, False, tag)                          # which thumbnails exist is looked up now
    return {**hit["reply"], "results": results}

def ready_warmer():
    try:                                                     # the desktop picker's first request, before anyone asks
        ready_reply(view_options("")[1], "date", True, 200)
        attr_facets()
    except Exception as e:
        print("opening view failed:", repr(e), file=sys.stderr, flush=True)
    while True:
        time.sleep(READY_EVERY)
        with _ready_lock:
            todo = [(k, v["args"]) for k, v in _ready.items() if v["ver"] != NAMES._ver]
        for key, args in todo:
            try:
                _ready_build(key, args)
            except Exception as e:
                print("opening view refresh failed:", repr(e), file=sys.stderr, flush=True)

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        u = urlparse(self.path)
        if u.path == "/mtimes":
            # the dates modified of folders (catalog entries of their own): {"paths": [...]} -> {path: ISO text | null}
            try:
                n = int(self.headers.get("Content-Length", "0"))
                paths = json.loads(self.rfile.read(min(n, 8 * 1024 * 1024)))["paths"]
                assert isinstance(paths, list)
            except Exception as e:
                return self._json(400, {"error": f"bad request: {e}"})
            out = {}
            with NAMES.lock:
                table, mts = NAMES.paths, NAMES.mtimes
                for p in paths:
                    if not isinstance(p, str):
                        continue
                    i = bisect.bisect_left(table, p)
                    mt = mts[i] if i < len(table) and table[i] == p else None
                    out[p] = (None if mt is None or mt < 172800 or mt in (filesearch.UNKNOWN_MTIME, 123456789)
                              else time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(mt)))
            return self._json(200, out)
        if u.path != "/delta":
            return self._json(404, {"error": "not found"})
        if not hmac.compare_digest(self.headers.get("X-Delta-Token", ""), DELTA_TOKEN or ""):
            return self._json(403, {"error": "forbidden"})
        try:
            n = int(self.headers.get("Content-Length", "0"))
            if n > 64 * 1024 * 1024:
                return self._json(413, {"error": "too large"})
            ops = json.loads(self.rfile.read(n))["ops"]
            assert isinstance(ops, list) and all(
                isinstance(o, list) and o and o[0] in ("put", "del", "delprefix") and isinstance(o[1], str)
                and (o[0] != "put" or len(o) == 4) for o in ops)
        except Exception as e:
            return self._json(400, {"error": f"bad request: {e}"})
        NAMES.apply_ops(ops)
        self._json(200, {"applied": len(ops)})
    def _json(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        t0 = time.perf_counter()
        try:
            return self._do_GET()
        finally:
            ms = 1000 * (time.perf_counter() - t0)
            if ms > SLOW_REQ_MS:
                print(f"slow request {ms:.0f} ms: {self.path[:160]}", file=sys.stderr, flush=True)

    def _do_GET(self):
        u = urlparse(self.path); qs = parse_qs(u.query)
        if u.path == "/query":
            q, view = view_options(localcfg.from_windows_text((qs.get("q", [""])[0]).strip()))
            cid, seqv = qs.get("cid", [""])[0], int(qs.get("seq", ["0"])[0] or 0)
            tag = (cid, seqv) if cid and seqv else None
            stale = note_request(cid, seqv)
            if stale is not None and stale():
                return self._json(200, {"count": 0, "results": [], "errors": [], "stats": {}, "stale": True})
            top = int(qs.get("top", ["60"])[0])
            offset = int(qs.get("offset", ["0"])[0])
            # default: file-name search over everything the catalog knows; /clip and /face
            # switch to photo search; the explicit //file prefix is still accepted
            photo_mode = re.search(r"(?:^|\s)/(?:clip|face)(?:\s|$)", q) is not None
            if photo_mode and content_verb(q):
                return self._json(200, {"count": 0, "results": [], "errors": ["/clip and /face search photos; they cannot be combined with /fts or /chroma"], "stats": {}})
            if not photo_mode:
                sort = qs.get("sort", ["date"])[0]
                desc = qs.get("desc", ["1"])[0] == "1"
                nothumb = qs.get("nothumb", ["0"])[0] == "1"      # metadata-only window (the picker's /group): no thumbnails queued
                explicit = qs.get("explicit", ["0"])[0] == "1"
                if not q and offset == 0 and not nothumb:         # the opening view of every search app: kept computed
                    return self._json(200, ready_reply(view, sort, desc, top, tag))
                return self._json(200, file_reply(q, view, sort, desc, offset, top, explicit, nothumb, tag, stale))
            try:
                with _q_lock:
                    if not q:
                        results, count, errors = search.browse(offset + top), None, []
                    else:
                        results, count, errors = search.run_query(q, offset + top, clip_n=10**9)
                    results = results[offset:]
            except ValueError as e:
                return self._json(200, {"count": 0, "results": [], "errors": [str(e)]})
            except Exception as e:
                return self._json(500, {"error": str(e)})
            for r in results:
                with_meta(r)
                r["thumb"] = thumb_path(r["remote"])
                r["ready"] = enqueue(r["remote"], tag)
            return self._json(200, {"count": count if count is not None else len(results),
                                    "results": results, "errors": errors})
        if u.path == "/index-dirs":
            # Settings > Indexing: the effective directory lists (the config's local roots when none are chosen yet) and the
            # progress of the last apply_index_dirs.py run
            try:
                st = json.load(open(index_dirs.STATUS))
            except (OSError, ValueError):
                st = {"state": "idle", "message": ""}
            import index_info
            return self._json(200, {**index_info.overview(config.CFG["catalog"], fts_indexes()), "status": st})
        if u.path == "/snippets":
            try:
                if (content_verb(qs.get("q", [""])[0]) or ("",))[0] == "chroma":
                    snips, err = chroma_snippets(qs.get("remote", [""])[0], qs.get("q", [""])[0])
                else:
                    snips, err = fts_snippets(qs.get("remote", [""])[0], qs.get("q", [""])[0])
            except Exception as e:
                return self._json(200, {"snippets": [], "error": str(e)})
            return self._json(200, {"snippets": snips, "error": err})
        if u.path == "/thumb_hq":
            # sharp first page of a PDF: ready now, or queued for the background renderer
            remote = qs.get("remote", [""])[0]
            if not remote.lower().endswith(".pdf") or not remote.startswith("/"):
                return self._json(404, {"error": "not a local pdf"})
            dst = hq_path(remote)
            if os.path.exists(dst):
                return self._json(200, {"ready": True, "thumb": dst})
            with _hq_lock:
                _hq_want.pop(remote, None)
                _hq_want[remote] = time.time()
                while len(_hq_want) > HQ_MAX_WANTED:
                    _hq_want.popitem(last=False)
                failed = remote in _hq_failed
            return self._json(200, {"ready": False, "failed": failed})
        if u.path == "/paths":
            # folders for //path completion: a page at a time, the picker lists them virtually
            frag = qs.get("q", [""])[0].strip().strip('"')
            offset = int(qs.get("offset", ["0"])[0])
            top = int(qs.get("top", ["200"])[0])
            total, items = path_candidates(frag, offset, top)
            return self._json(200, {"total": total, "items": items})
        if u.path == "/faces/pane":
            # random indexed faces to pick from: the picker shows the crops, no names involved.
            # Served from the pre-cut pool, so opening the pane does not wait on photo reads.
            n = int(qs.get("n", ["48"])[0])
            seed = int(qs["seed"][0]) if "seed" in qs else None
            rnd = random.Random(seed)
            with _face_pool_lock:
                ready = list(FACE_POOL)
            if ready:
                picks = rnd.sample(ready, min(n, len(ready)))
                faces = [{"id": r["id"], "thumb": face_crop_path(r)} for r in picks]
            else:
                with _q_lock:
                    rows = search.face_pane(n, seed)
                faces = [{"id": r["id"], "thumb": face_crop(r)} for r in rows]
            return self._json(200, {"faces": [f for f in faces if f["thumb"]]})
        if u.path == "/debugmem":
            # where the process memory is: Python objects by type, numpy arrays that own memory, the biggest module-level containers
            import gc, collections, numpy as _np
            cnt, sz = collections.Counter(), collections.Counter()
            arrays = 0
            for o in gc.get_objects():
                t = type(o).__name__
                cnt[t] += 1
                try:
                    sz[t] += sys.getsizeof(o)
                except Exception:
                    pass
                if isinstance(o, _np.ndarray) and not isinstance(o, _np.memmap) and o.base is None:
                    arrays += o.nbytes
            glob = {}
            for k, v in list(globals().items()):
                if isinstance(v, (dict, list, set, collections.deque)) and len(v) > 1000:
                    glob[k] = len(v)
            smaps = {}
            for line in open("/proc/self/smaps_rollup"):
                if line.split(":")[0] in ("Rss", "Anonymous", "Locked", "Swap"):
                    smaps[line.split(":")[0]] = int(line.split()[1]) // 1024
            return self._json(200, {"smaps_mb": smaps, "python_objects_mb_by_type": {k: round(v / 1e6, 1) for k, v in sz.most_common(12)},
                                    "object_counts": dict(cnt.most_common(8)), "owned_numpy_arrays_mb": round(arrays / 1e6, 1),
                                    "big_globals": glob, "gc_objects": sum(cnt.values()),
                                    "names": {"d_entries": len(NAMES.d_entries), "tm_cache": len(NAMES._tm_cache),
                                              "has_cache": NAMES._cache is not None}})
        if u.path == "/ver":
            # bumps whenever the name table changes (live delta or reload): the picker polls this to refresh itself
            return self._json(200, {"ver": NAMES._ver + sum(b["table"]._ver for b in BACKUPS.values()) + _chroma_up[0]})
        if u.path == "/facets":
            # values for the //dm and //mime completions
            return self._json(200, {"dates": NAMES.dates, "mimes": list(filesearch.KINDS),
                                    "exts": NAMES.top_exts(),
                                    "attrs": attr_facets(), "columns": column_vocabulary(), "column_info": column_info(),
                                    "tags": [["pages", "PDF page count, e.g. >100 (PDFs whose pages are already counted)"]],
                                    "fts": [fts_name(c) for c in fts_indexes()]})
        if u.path == "/people":
            with _q_lock:
                search._refresh()
                names = sorted(search._index["people"])
            return self._json(200, {"people": names})
        if u.path == "/thumb":
            remote = qs.get("remote", [""])[0]
            ready = enqueue(remote)
            return self._json(200, {"ready": ready, "thumb": thumb_path(remote)})
        self._json(404, {"error": "not found"})

NAMES_IDLE_S = float(os.environ.get("NAMES_IDLE_S", "300"))

def _release_name_pages():
    """After a few idle minutes the name table's mapped pages are handed back (they stay cached, the next query faults them in)."""
    for t in [NAMES] + [b["table"] for b in BACKUPS.values()]:
        if t.paths and t.last_used and time.time() - t.last_used > NAMES_IDLE_S and not getattr(t, "_released", False):
            t.release_pages(); t._released = True
        elif t.last_used and time.time() - t.last_used <= NAMES_IDLE_S:
            t._released = False

def _mem_line():
    """One log line: the process memory (smaps) next to the size of the Python objects, so a creeping process shows which side grows."""
    import gc
    d = {}
    for line in open("/proc/self/smaps_rollup"):
        k = line.split(":")[0]
        if k in ("Rss", "Anonymous", "Locked", "Swap"):
            d[k] = int(line.split()[1]) // 1024
    py = 0
    for o in gc.get_objects():
        try:
            py += sys.getsizeof(o)
        except Exception:
            pass
    return f"mem: rss={d.get('Rss')}MB anon={d.get('Anonymous')}MB swap={d.get('Swap')}MB locked={d.get('Locked')}MB python_objects={py // 1048576}MB " \
           f"overlay={len(NAMES.d_entries)} term_cache={len(NAMES._tm_cache)} pages_cache={len(_pages_cache)} threads={threading.active_count()}"

def _idle_unloader():
    import ctypes, gc
    tick = 0
    while True:
        time.sleep(60)
        tick += 1
        if tick % 10 == 0:
            print(_mem_line(), file=sys.stderr, flush=True)
        if NAMES.last_used and time.time() - NAMES.last_used > 60:      # nobody is typing: hand freed heap pages back to the OS
            try:
                ctypes.CDLL("libc.so.6").malloc_trim(0)
            except OSError:
                pass
        last = max(_use["t"], search._last_use["t"])
        if not last or time.time() - last < IDLE_UNLOAD_S:
            continue
        if not (search._index or _meta_loaded[0]):
            continue
        if not _q_lock.acquire(timeout=5):
            continue
        try:
            search.unload()
            try:
                import clip_text
                clip_text.unload()
            except Exception:
                pass
            with _meta_lock:
                META.clear(); _meta_loaded[0] = False
            gc.collect()
            try:
                ctypes.CDLL("libc.so.6").malloc_trim(0)       # hand the freed heap back to the OS
            except OSError:
                pass
            print("idle: image/face tables and text model unloaded", file=sys.stderr, flush=True)
        finally:
            _q_lock.release()

def main():
    global DELTA_TOKEN
    DELTA_TOKEN = delta_token()
    NAMES.load()
    filesearch.start_refresh(NAMES)
    # Only the name table is resident. The image/face tables, the text model and the photo metadata load on first use
    # (the first image or face query takes a few seconds) and are dropped again after IDLE_UNLOAD_S without use.
    threading.Thread(target=_idle_unloader, daemon=True).start()
    threading.Thread(target=ready_warmer, daemon=True).start()
    threading.Thread(target=hq_worker, daemon=True).start()
    for _ in range(8):                      # thumbnails are I/O bound (rclone / FUSE reads), so run several at once
        threading.Thread(target=thumb_worker, daemon=True).start()
    print(f"search server on 127.0.0.1:{PORT}", file=sys.stderr, flush=True)
    ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()

if __name__ == "__main__":
    main()
