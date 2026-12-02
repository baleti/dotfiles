#!/usr/bin/env python3
"""Deterministic half of the chatterbox-tts release check (run by check-aur-security.sh before the headless review).

chatterbox-tts pins torch, transformers, diffusers and gradio exactly, so a new release is what unlocks their updates,
and it runs inside the speech service with GPU access. This picks a CANDIDATE (newest stable release at least
MIN_AGE_DAYS old, not yanked), checks the publisher is who it has always been, and writes into $CB/pending/:
  chatterbox.diff   previous reviewed sdist -> candidate sdist (text files)
  meta.txt          requirements diff, publisher / provenance checks, hints (added lines using exec, network, ...)
  candidate         the candidate version
  blocked           present when a deterministic check failed: the release is NOT sent to the reviewer (an email is sent)
$CB/reviewed-ok holds the last version judged CLEAN; the fixer (dependency-fix.py) installs only that exact version.
Baseline on first run = the version installed on host1.
"""
import difflib, io, json, os, re, subprocess, sys, tarfile, urllib.request
from datetime import datetime, timezone

HOME = os.path.expanduser("~")
CB = f"{HOME}/.local/share/aur-security-check/chatterbox"
OUT = f"{CB}/pending"
MIN_AGE_DAYS = 3
NAME = "chatterbox-tts"
MAIL, TO = f"{HOME}/.config/claude-email/mail", "baleti3266@gmail.com"
os.makedirs(CB, exist_ok=True)
for f in os.listdir(OUT) if os.path.isdir(OUT) else []:
    os.remove(f"{OUT}/{f}")
os.makedirs(OUT, exist_ok=True)


def get(url, binary=False):
    with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "chatterbox-review"}), timeout=60) as r:
        data = r.read()
    return data if binary else json.loads(data)


def vkey(v):
    return [int(x) if x.isdigit() else x for x in re.split(r"[.\-+]", v)]


project = get(f"https://pypi.org/pypi/{NAME}/json")
try:
    baseline = open(f"{CB}/reviewed-ok").read().strip()
except Exception:
    r = subprocess.run(["ssh", "-o", "BatchMode=yes", "host1", f"~/ai1-native/venv/bin/python -m pip show {NAME}"], capture_output=True, text=True)
    m = re.search(r"^Version: (\S+)", r.stdout, re.M)
    baseline = m.group(1) if m else None
if not baseline:
    sys.exit("cannot tell the installed chatterbox-tts version")


def uploaded(v):
    files = [f for f in project["releases"].get(v, []) if not f.get("yanked")]
    return min(datetime.fromisoformat(f["upload_time_iso_8601"].replace("Z", "+00:00")) for f in files) if files else None


now = datetime.now(timezone.utc)
cands = [v for v in project["releases"] if re.fullmatch(r"\d+(\.\d+)*", v) and uploaded(v) and (now - uploaded(v)).days >= MIN_AGE_DAYS
         and vkey(v) > vkey(baseline)]
if not cands:
    open(f"{OUT}/nothing-to-review", "w").write(f"nothing to review: {baseline} is the newest release at least {MIN_AGE_DAYS} days old\n")
    print("nothing to review")
    sys.exit(0)
cand = max(cands, key=vkey)
open(f"{OUT}/candidate", "w").write(cand)


def release_info(v):
    return get(f"https://pypi.org/pypi/{NAME}/{v}/json")


old, new = release_info(baseline), release_info(cand)
problems, notes = [], []


def ident(info):
    i = info["info"]
    urls = {k: v for k, v in (i.get("project_urls") or {}).items()}
    return {"author": i.get("author"), "author_email": i.get("author_email"), "maintainer": i.get("maintainer"),
            "license": i.get("license") or i.get("license_expression"), "urls": sorted(set(urls.values()) | {i.get("home_page") or ""})}


io_, in_ = ident(old), ident(new)
for k in ("author", "author_email", "maintainer", "license"):
    if io_[k] != in_[k]:
        problems.append(f"{k} changed: {io_[k]!r} -> {in_[k]!r}")
gh = lambda ident_: {u for u in ident_["urls"] if "github.com" in u}
repo_old = {re.sub(r"(\.git)?/?$", "", u.lower()) for u in gh(io_)}
repo_new = {re.sub(r"(\.git)?/?$", "", u.lower()) for u in gh(in_)}
if repo_old and repo_new and not (repo_old & repo_new):
    problems.append(f"source repository changed: {sorted(repo_old)} -> {sorted(repo_new)}")


def provenance(v, files):
    res = {}
    for f in files:
        try:
            d = get(f"https://pypi.org/integrity/{NAME}/{v}/{f['filename']}/provenance")
            pubs = {(b.get("repository"), b.get("workflow")) for bun in d.get("attestation_bundles", []) for b in [bun.get("publisher", {})]}
            res[f["filename"]] = sorted(map(str, pubs))
        except Exception:
            res[f["filename"]] = None
    return res


files_old = [f for f in old["urls"] if not f.get("yanked")]
files_new = [f for f in new["urls"] if not f.get("yanked")]
prov_old, prov_new = provenance(baseline, files_old), provenance(cand, files_new)
if any(prov_old.values()) and not all(prov_new.values()):
    problems.append("the previous release had PyPI publish attestations and this one does not")
if any(prov_old.values()) and any(prov_new.values()) and {x for v in prov_old.values() if v for x in v} != {x for v in prov_new.values() if v for x in v}:
    problems.append("the attested publisher changed")
notes.append(f"publish attestations: baseline {'yes' if any(prov_old.values()) else 'none'}, candidate {'yes' if any(prov_new.values()) else 'none'}")

# GitHub tag for the candidate
try:
    repo = next(iter(repo_new or repo_old), "https://github.com/resemble-ai/chatterbox")
    tags = subprocess.run(["git", "ls-remote", "--tags", repo], capture_output=True, text=True, timeout=60).stdout
    notes.append(f"git tag v{cand} or {cand} on {repo}: " + ("found" if re.search(rf"refs/tags/v?{re.escape(cand)}$", tags, re.M) else "NOT found"))
except Exception as e:
    notes.append(f"tag check failed: {e}")


def sdist_files(v, info):
    sd = next((f for f in info["urls"] if f["packagetype"] == "sdist" and not f.get("yanked")), None)
    if not sd:
        return None
    import hashlib
    data = get(sd["url"], binary=True)
    if hashlib.sha256(data).hexdigest() != sd["digests"]["sha256"]:
        problems.append(f"sdist of {v} does not match PyPI's own sha256")
    out = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        for m in t.getmembers():
            if m.isfile() and m.size < 2_000_000:
                name = m.name.split("/", 1)[1] if "/" in m.name else m.name
                raw = t.extractfile(m).read()
                if b"\0" not in raw[:4096]:
                    out[name] = raw.decode("utf-8", "replace").splitlines(keepends=True)
    return out


a, b = sdist_files(baseline, old), sdist_files(cand, new)
if a is None or b is None:
    problems.append("no sdist to compare")
    a, b = a or {}, b or {}
diff = []
for name in sorted(set(a) | set(b)):
    if a.get(name) != b.get(name):
        diff += list(difflib.unified_diff(a.get(name, []), b.get(name, []), f"a/{name}", f"b/{name}", n=2))
open(f"{OUT}/chatterbox.diff", "w").write("".join(diff))
hints = re.compile(r"subprocess|os\.system|\bexec\(|\beval\(|base64|urllib|requests\.|socket|http[s]?://|pickle|torch\.load|__import__|ctypes|setup\.py|cmdclass")
added = [l for l in diff if l.startswith("+") and not l.startswith("+++") and hints.search(l)]
req_old, req_new = set(old["info"].get("requires_dist") or []), set(new["info"].get("requires_dist") or [])
with open(f"{OUT}/meta.txt", "w") as m:
    m.write(f"baseline (reviewed): {baseline}\ncandidate: {cand} (uploaded {uploaded(cand):%F})\n")
    m.write(f"files added: {sorted(set(b) - set(a))}\nfiles removed: {sorted(set(a) - set(b))}\n")
    m.write("\nrequirements removed:\n" + "\n".join(f"  - {x}" for x in sorted(req_old - req_new)))
    m.write("\nrequirements added:\n" + "\n".join(f"  + {x}" for x in sorted(req_new - req_old)))
    m.write("\n\nchecks:\n" + "\n".join(f"  {x}" for x in notes))
    m.write("\n\nadded lines that use exec / network / pickle / ctypes (hints only):\n" + "".join(added[:80]))
if problems:
    open(f"{OUT}/blocked", "w").write("\n".join(problems) + "\n")
    subprocess.run([MAIL, "send", "--to", TO, "--subject", f"chatterbox-tts {cand}: release NOT sent for review",
                    "--body", "A deterministic check failed, so it will not be installed:\n" + "\n".join(f"- {p}" for p in problems)],
                   capture_output=True)
print(f"prepared chatterbox-tts {baseline}..{cand}; {len(diff)} diff lines" + ("; BLOCKED" if problems else ""))
