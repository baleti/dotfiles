#!/usr/bin/env python3
"""Known-vulnerability scan of the dependencies of own projects. Reports only:
nothing is ever updated.

Reads Cargo.lock files, package-lock.json files and Python virtualenvs, asks
the public OSV database (api.osv.dev; only public package names and versions are
sent) and emails when something appears that has not been reported before.

  dependency-vulns.py              scan, email anything new
  dependency-vulns.py --no-mail    scan, print, and mark everything as reported
Full report: ~/.local/share/aur-security-check/deps/report.txt
Run by check-aur-security.sh.
"""
import glob, json, os, re, subprocess, sys, urllib.request

HOME = os.path.expanduser("~")
STATE = f"{HOME}/.local/share/aur-security-check/deps"
MAIL = f"{HOME}/.config/claude-email/mail"
TO = "baleti3266@gmail.com"
CARGO = [".config/hypr/*/Cargo.lock", ".config/hypr/*/*/Cargo.lock", ".config/dsl/rs/Cargo.lock",
         "bin/*/Cargo.lock", "bin/*/*/Cargo.lock", "src/*/Cargo.lock", "src/patched/*/Cargo.lock"]
NODE = [".local/share/*/package-lock.json", "src/*/package-lock.json", "bin/*/package-lock.json"]
VENVS = [".venvs/*", ".cache/indexes/venv"]
ORDER = {"CRITICAL": 0, "HIGH": 1, "MODERATE": 2, "MEDIUM": 2, "unrated": 3, "LOW": 4}


def found(patterns):
    return sorted({p for pat in patterns for p in glob.glob(f"{HOME}/{pat}")})


def packages():
    """{(ecosystem, name, version): {project, ...}} and the number of sources read."""
    out, sources = {}, 0

    def add(eco, name, version, where):
        out.setdefault((eco, name, version), set()).add(where.replace(HOME, "~"))

    for f in found(CARGO):
        sources += 1
        for block in open(f).read().split("[[package]]")[1:]:
            kv = dict(re.findall(r'^(name|version|source) = "([^"]*)"', block, re.M))
            if kv.get("source", "").startswith("registry+"):   # skips local crates
                add("crates.io", kv["name"], kv["version"], os.path.dirname(f))
    for f in found(NODE):
        sources += 1
        for path, info in json.load(open(f)).get("packages", {}).items():
            if path and "version" in info and not info.get("link"):
                add("npm", info.get("name") or path.split("node_modules/")[-1], info["version"], os.path.dirname(f))
    for venv in found(VENVS):
        metas = glob.glob(f"{venv}/lib/python*/site-packages/*.dist-info/METADATA")
        sources += bool(metas)
        for m in metas:
            head = open(m, errors="replace").read().split("\n\n")[0]
            n, v = re.search(r"^Name: (\S+)", head, re.M), re.search(r"^Version: (\S+)", head, re.M)
            if n and v:
                add("PyPI", n.group(1), v.group(1), venv)
    return out, sources


def api(path, body=None):
    req = urllib.request.Request("https://api.osv.dev/v1/" + path,
                                 data=json.dumps(body).encode() if body else None,
                                 headers={"Content-Type": "application/json", "User-Agent": "dependency-scan"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def scan():
    pk, sources = packages()
    if not sources:
        raise RuntimeError("no lock files or virtualenvs found - the paths may have moved")
    keys = sorted(pk)
    hits = {}
    for i in range(0, len(keys), 500):
        part = keys[i:i + 500]
        res = api("querybatch", {"queries": [{"package": {"ecosystem": e, "name": n}, "version": v} for e, n, v in part]})
        for k, r in zip(part, res["results"]):
            if r.get("vulns"):
                hits[k] = [v["id"] for v in r["vulns"]]
    cache, findings = {}, []
    for (eco, name, version), ids in hits.items():
        done = set()
        for vid in sorted(ids, key=lambda x: (not x.startswith("GHSA"), x)):   # GHSA entries carry a severity
            d = cache.get(vid) or cache.setdefault(vid, api("vulns/" + vid))
            names = {vid, *d.get("aliases", [])}
            if names & done or d.get("withdrawn"):
                continue
            done |= names
            fixed, info = [], None
            for a in d.get("affected", []):
                if a.get("package", {}).get("name", "").lower() != name.lower():
                    continue
                info = info or a.get("database_specific", {}).get("informational")
                fixed += [e["fixed"] for r in a.get("ranges", []) if r.get("type") != "GIT" for e in r["events"] if "fixed" in e]
            sev = str(d.get("database_specific", {}).get("severity") or "unrated").upper()
            findings.append({"key": f"{eco}:{name}:{version}:{vid}", "id": vid, "pkg": f"{name} {version} ({eco})",
                             "severity": "unrated" if sev == "UNRATED" else sev, "note": info,
                             "summary": (d.get("summary") or d.get("details", "").split("\n")[0])[:160],
                             "fixed": ", ".join(sorted(set(fixed))[:3]), "projects": sorted(pk[(eco, name, version)])})
    return findings, len(pk), sources


def render(findings):
    lines = []
    for project in sorted({p for f in findings for p in f["projects"]}):
        mine = [f for f in findings if project in f["projects"]]
        lines.append(f"\n{project}  ({len(mine)})")
        for f in sorted(mine, key=lambda f: (f["note"] is not None, ORDER.get(f["severity"], 3), f["pkg"])):
            tag = f["note"] or f["severity"]
            lines.append(f"  [{tag}] {f['pkg']} {f['id']}: {f['summary']}"
                         + (f" (fixed in {f['fixed']})" if f["fixed"] else ""))
    return "\n".join(lines).strip()


def mail(subject, body):
    subprocess.run([MAIL, "send", "--to", TO, "--subject", subject, "--body", body], check=True)


def main():
    quiet = "--no-mail" in sys.argv
    os.makedirs(STATE, exist_ok=True)
    findings, npk, nsrc = scan()
    seen_file = f"{STATE}/seen.json"
    seen = set(json.load(open(seen_file))) if os.path.exists(seen_file) else set()
    new = [f for f in findings if f["key"] not in seen]
    summary = f"{npk} packages from {nsrc} lock files/virtualenvs: {len(findings)} findings, {len(new)} new"
    open(f"{STATE}/report.txt", "w").write(summary + "\n\n" + render(findings) + "\n")
    print(summary)
    if quiet:
        print(render(findings))
    elif new:
        bad = sum(f["severity"] in ("CRITICAL", "HIGH") and not f["note"] for f in new)
        mail(f"Dependency vulnerabilities: {len(new)} new ({bad} high or critical)",
             f"{summary}.\nNothing was updated.\n\n{render(new)[:15000]}\n\nFull report: {STATE}/report.txt")
    json.dump(sorted(f["key"] for f in findings), open(seen_file, "w"))


try:
    main()
except Exception as e:
    print(f"dependency scan failed: {e!r}", file=sys.stderr)
    if "--no-mail" not in sys.argv:
        try:
            mail("Dependency vulnerability scan FAILED", f"{e!r}\nProjects were NOT scanned this cycle.")
        except Exception as m:
            print(f"could not send the failure email: {m!r}", file=sys.stderr)
    sys.exit(1)
