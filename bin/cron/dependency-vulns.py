#!/usr/bin/env python3
"""Known-vulnerability scan of the dependencies of own projects. Reports only:
nothing is ever updated.

Reads Cargo.lock files, package-lock.json files and Python virtualenvs here,
the libraries of own Android apps (resolved by Gradle where used, plus the
Kotlin standard library the others are built with), and over ssh the virtualenvs and the Debian packages of the ai1 podman
containers on host1. Asks the public OSV database (api.osv.dev; only public package names and versions are
sent) and emails when something appears that has not been reported before.

  dependency-vulns.py              scan, email anything new
  dependency-vulns.py --no-mail    scan, print, and mark everything as reported
Full report: ~/.local/share/aur-security-check/deps/report.txt
Run by check-aur-security.sh.
"""
import concurrent.futures, glob, json, os, re, subprocess, sys, urllib.request

HOME = os.path.expanduser("~")
STATE = f"{HOME}/.local/share/aur-security-check/deps"
MAIL = f"{HOME}/.config/claude-email/mail"
TO = "baleti3266@gmail.com"
CARGO = [".config/hypr/*/Cargo.lock", ".config/hypr/*/*/Cargo.lock", ".config/dsl/rs/Cargo.lock",
         "bin/*/Cargo.lock", "bin/*/*/Cargo.lock", "src/*/Cargo.lock", "src/patched/*/Cargo.lock"]
NODE = [".local/share/*/package-lock.json", "src/*/package-lock.json", "bin/*/package-lock.json"]
VENVS = [".venvs/*", ".cache/indexes/venv"]
ANDROID = ["src/*/AndroidManifest.xml", "src/*/app/src/main/AndroidManifest.xml"]
# Apps built without Gradle bundle this machine's Kotlin standard library.
KOTLIN_VERSION_FILE = "/usr/share/kotlin/build.txt"
JAVA_HOME = "/usr/lib/jvm/java-17-openjdk"
SSH_HOST = "host1"
# Runs on host1: the containers' virtualenvs are host directories mounted into
# them; their Debian packages live in the image, so ask each running container.
REMOTE = r"""
import glob, json, os, re, subprocess
out = []
for venv in sorted(glob.glob(os.path.expanduser("~/ai1-native/*venv"))):
    for m in glob.glob(venv + "/lib/python*/site-packages/*.dist-info/METADATA"):
        head = open(m, errors="replace").read().split("\n\n")[0]
        n, v = re.search(r"^Name: (\S+)", head, re.M), re.search(r"^Version: (\S+)", head, re.M)
        if n and v:
            out.append(["PyPI", n.group(1), v.group(1), "host1:ai1-native/" + os.path.basename(venv)])
def run(*a):
    return subprocess.run(a, capture_output=True, text=True, check=True, timeout=60).stdout
containers = [l.split(" ", 1) for l in run("podman", "ps", "--format", "{{.Names}} {{.Image}}").splitlines()]
for name, image in containers:
    release = run("podman", "exec", name, "sh", "-c", '. /etc/os-release; echo "$ID $VERSION_ID"').split()
    if release[0] != "debian":
        continue
    for line in run("podman", "exec", name, "dpkg-query", "-W", "-f=${source:Package} ${source:Version}\\n").splitlines():
        pkg, ver = line.split()
        out.append(["Debian:" + release[1], pkg, ver, "host1:container image " + image.split("/")[-1]])
print(json.dumps({"containers": len(containers), "packages": out}))
"""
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


def android_packages(out):
    """Adds each Android app's libraries to [out]; returns (apps seen, problem or None)."""
    apps = sorted({re.sub(r"/(app/src/main/)?AndroidManifest\.xml$", "", m) for m in found(ANDROID)})
    problems = []
    for app in apps:
        where = app.replace(HOME, "~")
        try:
            if os.path.exists(f"{app}/gradlew"):
                task = ":app:dependencies" if os.path.isdir(f"{app}/app") else "dependencies"
                env = dict(os.environ, JAVA_HOME=JAVA_HOME)
                cmd = ["./gradlew", "-q", task, "--configuration", "debugRuntimeClasspath"]
                r = subprocess.run(cmd + ["--offline"], cwd=app, env=env, capture_output=True, text=True, timeout=600)
                libs = set()
                for g, a, v, to, constraint in re.findall(
                        r"--- ([\w.\-]+):([\w.\-]+)(?::(?:\{strictly )?([\w.\-]+)\}?)?(?: -> ([\w.\-]+))?( \(c\))?", r.stdout):
                    if not constraint and (to or v):
                        libs.add((f"{g}:{a}", to or v))
                if r.returncode or not libs:
                    raise RuntimeError(r.stderr.strip()[-400:] or "Gradle listed no libraries")
            else:
                libs = {("org.jetbrains.kotlin:kotlin-stdlib", open(KOTLIN_VERSION_FILE).read().strip().split("-")[0])}
            for name, version in libs:
                out.setdefault(("Maven", name, version), set()).add(where)
        except Exception as e:
            problems.append(f"{where}: {e}")
    return len(apps), "; ".join(problems) or (None if apps else "no Android apps found")


def remote_packages(out):
    """Adds the ai1 containers' packages to [out]; returns a problem or None."""
    try:
        r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", SSH_HOST, "python3 -"],
                           input=REMOTE, capture_output=True, text=True, timeout=300)
        if r.returncode:
            return r.stderr.strip()[-600:] or f"exit {r.returncode}"
        data = json.loads(r.stdout)
        if not data["containers"] or not data["packages"]:
            return "no running containers or packages found"
        for eco, name, version, where in data["packages"]:
            out.setdefault((eco, name, version), set()).add(where)
    except Exception as e:
        return repr(e)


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
    napps, android_problem = android_packages(pk)
    ssh_problem = remote_packages(pk)
    problems = ([f"ai1 on host1 was NOT scanned: {ssh_problem}"] if ssh_problem else []) + \
        ([f"Android libraries NOT fully scanned: {android_problem}"] if android_problem else [])
    keys = sorted(pk)
    hits = {}
    for i in range(0, len(keys), 500):
        part = keys[i:i + 500]
        res = api("querybatch", {"queries": [{"package": {"ecosystem": e, "name": n}, "version": v} for e, n, v in part]})
        for k, r in zip(part, res["results"]):
            if r.get("vulns"):
                hits[k] = [v["id"] for v in r["vulns"]]
    findings, unfixed = [], 0
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        wanted = sorted({i for ids in hits.values() for i in ids})
        cache = dict(zip(wanted, pool.map(lambda i: api("vulns/" + i), wanted)))
    for (eco, name, version), ids in hits.items():
        done = set()
        for vid in sorted(ids, key=lambda x: (not x.startswith("GHSA"), x)):   # GHSA entries carry a severity
            d = cache[vid]
            names = {vid, *d.get("aliases", [])}
            if names & done or d.get("withdrawn"):
                continue
            done |= names
            fixed, info = [], None
            for a in d.get("affected", []):
                p = a.get("package", {})
                if p.get("name", "").lower() != name.lower() or p.get("ecosystem", eco).split(":")[:2] != eco.split(":"):
                    continue
                info = info or a.get("database_specific", {}).get("informational")
                fixed += [e["fixed"] for r in a.get("ranges", []) if r.get("type") != "GIT" for e in r["events"] if "fixed" in e]
            if eco.startswith("Debian") and not fixed:
                unfixed += 1      # nothing to do until Debian ships a fix
                continue
            sev = str(d.get("database_specific", {}).get("severity") or "unrated").upper()
            findings.append({"key": f"{eco}:{name}:{version}:{vid}", "id": vid, "pkg": f"{name} {version} ({eco})",
                             "name": name, "version": version, "eco": eco, "fixed_all": sorted(set(fixed)),
                             "severity": "unrated" if sev == "UNRATED" else sev, "note": info,
                             "summary": (d.get("summary") or d.get("details", "").split("\n")[0])[:160],
                             "fixed": ", ".join(sorted(set(fixed))[:3]), "projects": sorted(pk[(eco, name, version)])})
    return findings, len(pk), sources, napps, unfixed, problems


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
    findings, npk, nsrc, napps, unfixed, problems = scan()
    seen_file = f"{STATE}/seen.json"
    seen = set(json.load(open(seen_file))) if os.path.exists(seen_file) else set()
    new = [f for f in findings if f["key"] not in seen]
    summary = (f"{npk} packages ({nsrc} local lock files/virtualenvs, {napps} Android apps and the ai1 containers): "
               f"{len(findings)} findings, {len(new)} new; {unfixed} more in Debian with no fix released yet")
    summary += "".join(f"\n{p}" for p in problems)
    open(f"{STATE}/report.txt", "w").write(summary + "\n\n" + render(findings) + "\n")
    print(summary)
    if quiet:
        print(render(findings))
    elif new or problems:
        bad = sum(f["severity"] in ("CRITICAL", "HIGH") and not f["note"] for f in new)
        mail(f"Dependency vulnerabilities: {len(new)} new ({bad} high or critical)"
             + (" - parts NOT scanned" if problems else ""),
             f"{summary}.\nNothing was updated.\n\n{render(new)[:15000]}\n\nFull report: {STATE}/report.txt")
    json.dump(sorted(seen | {f["key"] for f in findings}), open(seen_file, "w"))


if __name__ == "__main__":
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
