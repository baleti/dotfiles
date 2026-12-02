#!/usr/bin/env python3
"""Weekly fixer for known-vulnerable Python packages and Debian packages in the services we run.

Policy (it never "chases latest"):
  - only packages with a published fix are touched, only to the smallest fixed release, and only if that
    release has been on PyPI at least MIN_AGE_DAYS;
  - torch, CUDA, onnx, numpy and the speech/ML stack are protected (a Pascal GPU and compiled wheels make
    upgrades there a human decision): they are pinned by a constraints file, so pip refuses any change that
    would need them to move, and they stay in the report;
  - the ai1 stack is also tested with a real Chatterbox synthesis on a GPU (and an arch check for Pascal cards);
  - packages Chatterbox pins exactly (transformers, diffusers, gradio, torch ...) are moved by a LADDER, least to most
    disruptive: each fixed release in turn, smallest first, tested after every step, rolled back at the first failure;
    when a step fails or nothing safe exists you get an email, and what already passed stays;
  - a newer chatterbox-tts is installed only after the review marker from check-aur-security.sh says CLEAN;
  - every environment is backed up first, changed, restarted, health-checked, and rolled back on any failure;
  - the ai1 container image is rebuilt (fresh Debian packages) when Debian published fixes for it.
Result: one email when anything changed, failed or was skipped for a reason worth knowing.

  dependency-fix.py              do it
  dependency-fix.py --plan       show what would change (pip --dry-run), touch nothing
  dependency-fix.py --env news|ai1|image   only that part
  dependency-fix.py --drill news restart the service, break nothing, prove the rollback path works
"""
import importlib.util, json, os, re, subprocess, sys, time, urllib.request
from datetime import datetime, timezone

HOME = os.path.expanduser("~")
STATE = f"{HOME}/.local/share/dependency-fix"
MIN_AGE_DAYS = 3
MAIL, TO = f"{HOME}/.config/claude-email/mail", "baleti3266@gmail.com"
PROTECTED = re.compile(r"^(torch|torchaudio|torchvision|triton|nvidia-|ctranslate2|onnxruntime|numpy$|scipy$|numba$|llvmlite$|"
                       r"chatterbox|kokoro|faster-whisper|tokenizers$|safetensors$|sentence-transformers|"
                       r"transformers$|diffusers$|gradio)", re.I)

spec = importlib.util.spec_from_file_location("scan", f"{HOME}/bin/cron/dependency-vulns.py")
scan = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scan)

ENVS = {
    "news": dict(kind="venv", where="local", venv=f"{HOME}/.venvs/newsdigest-server", label="~/.venvs/newsdigest-server",
                 units=["newsdigest-server"], health="curl -sS -m 10 -o /dev/null -w '%{http_code}' http://10.10.0.2:8792/status",
                 ok=("200", "403")),   # 403: the server answering; it only talks to the phone's subnet
    "ai1": dict(kind="venv", where="host1", venv="$HOME/ai1-native/venv", label="host1:ai1-native/venv",
                units=["ai1-gpu-manager", "ai1-tts-stt"],
                # 403 is the server answering: it only talks to the phone's subnet
                health="curl -sS -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8100/status", ok=("200", "403")),
    "ai1clip": dict(kind="venv", where="host1", venv="$HOME/ai1-native/clip-venv", label="host1:ai1-native/clip-venv",
                    units=[], health=None, ok=()),
}


# ---------------------------------------------------------------- running things
def run(cmd, where="local", timeout=900, check=False):
    argv = ["bash", "-c", cmd] if where == "local" else ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", "host1", cmd]
    r = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
    if check and r.returncode:
        raise RuntimeError(f"{cmd[:80]}: {(r.stderr or r.stdout).strip()[-300:]}")
    return r


def mail(subject, body):
    subprocess.run([MAIL, "send", "--to", TO, "--subject", subject, "--body", body], check=False, capture_output=True)


def vkey(v):
    return [int(x) if x.isdigit() else x for x in re.split(r"[.\-+]", v)]


def vless(a, b):
    try:
        return vkey(a) < vkey(b)
    except TypeError:
        return a < b


def target_for(name, current, findings):
    """The smallest release that fixes every finding for this package, preferring the installed major version."""
    best = None
    for f in findings:
        cands = [x for x in f["fixed_all"] if vless(current, x)]
        same = [x for x in cands if x.split(".")[0] == current.split(".")[0]]
        pick = min(same or cands, key=vkey, default=None)
        if pick is None:
            return None
        best = pick if best is None or vless(best, pick) else best
    return best


def age_days(name, version):
    try:
        with urllib.request.urlopen(f"https://pypi.org/pypi/{name}/{version}/json", timeout=30) as r:
            up = json.load(r)["urls"][0]["upload_time_iso_8601"]
        return (datetime.now(timezone.utc) - datetime.fromisoformat(up.replace("Z", "+00:00"))).days
    except Exception:
        return None


# ---------------------------------------------------------------- one virtualenv
def plan_env(name, e, findings):
    py = f"{e['venv']}/bin/python"
    mine = [f for f in findings if f["eco"] == "PyPI" and e["label"] in f["projects"]]
    by = {}
    for f in mine:
        by.setdefault(f["name"], []).append(f)
    todo, skipped = {}, []
    for pkg, fs in sorted(by.items()):
        cur = fs[0]["version"]
        if PROTECTED.match(pkg):
            skipped.append((pkg, f"{cur}: protected, needs a human ({len(fs)} findings)")); continue
        t = target_for(pkg, cur, fs)
        if not t:
            skipped.append((pkg, f"{cur}: no fixed release yet")); continue
        a = age_days(pkg, t)
        if a is None or a < MIN_AGE_DAYS:
            skipped.append((pkg, f"{cur} -> {t}: too new on PyPI (waiting {MIN_AGE_DAYS} days)")); continue
        todo[pkg] = (cur, t)
    return todo, skipped, py


def constraints(py, where):
    out = run(f"{py} -m pip list --format=json --disable-pip-version-check", where, check=True).stdout
    pkgs = json.loads(out)
    lines = [f"{p['name']}=={p['version']}" for p in pkgs if PROTECTED.match(p["name"])]
    # resemble-perth (under chatterbox) still imports pkg_resources, which setuptools 81 removed. Nothing in
    # the package metadata says so, and it only fails when Chatterbox is first used, so it is capped by hand.
    if any(re.search(r"perth|chatterbox", p["name"], re.I) for p in pkgs):
        lines.append("setuptools<81")
    return "\n".join(lines)


def pip_check(py, where):
    return set(run(f"{py} -m pip check 2>&1", where).stdout.strip().splitlines())


def pip_install(py, where, pins, cfile, dry):
    args = " ".join(f"'{p}=={v}'" for p, v in pins.items())
    return run(f"{py} -m pip install --no-input --disable-pip-version-check {'--dry-run ' if dry else ''}-c {cfile} {args} 2>&1",
               where, timeout=1800)


def gpu_test():
    """A real Chatterbox synthesis on a GPU, run on host1. ("pass"|"fail"|"busy", detail)"""
    for attempt in range(4):
        r = run("~/.local/bin/ai1-watch --gpu-test", "host1", timeout=1200)
        line = (r.stdout.strip().splitlines() or [""])[-1]
        state = line.split(" ", 1)[0]
        if state == "busy" and attempt < 3:
            time.sleep(300)
            continue
        return ("pass" if state == "pass" else "busy" if state == "busy" else "fail"), line[:400]
    return "busy", "GPUs stayed busy"


def health_ok(e, tries=18):
    if not e["health"]:
        return True
    time.sleep(15)
    for _ in range(tries):
        code = run(e["health"], e["where"]).stdout.strip()
        if code in e["ok"]:
            return True
        time.sleep(10)
    return False


def journal_clean(e, since):
    if not e["units"]:
        return True
    ufl = " ".join(f"-u {u}" for u in e["units"])
    out = run(f"journalctl --user {ufl} --since '{since}' --no-pager 2>/dev/null | grep -cE 'Traceback|ModuleNotFoundError|ImportError'", e["where"]).stdout.strip()
    return out in ("0", "")


def restart(e):
    # the ai1 containers are bound to their pod: restart the pod, then start them, in order
    if "ai1-gpu-manager" in e["units"]:
        run("systemctl --user restart ai1-pod && systemctl --user start ai1-gpu-manager ai1-tts-stt", e["where"], check=True, timeout=300)
        return
    for u in e["units"]:
        run(f"systemctl --user restart {u}", e["where"], check=True)


def fix_env(name, e, findings, plan_only):
    py = e["venv"] + "/bin/python"
    where = e["where"]
    todo, skipped, _ = plan_env(name, e, findings)
    report = {"env": name, "upgraded": [], "skipped": skipped, "failed": [], "rolled_back": False}
    if not todo:
        return report
    cfile = f"/tmp/dependency-fix-{name}.constraints"
    run(f"cat > {cfile} <<'EOF'\n{constraints(py, where)}\nEOF", where, check=True)
    # try everything together; if the resolver objects, one package at a time
    chosen = {}
    if pip_install(py, where, {p: v[1] for p, v in todo.items()}, cfile, dry=True).returncode == 0:
        chosen = dict(todo)
    else:
        for p, v in sorted(todo.items()):
            r = pip_install(py, where, {p: v[1]}, cfile, dry=True)
            if r.returncode == 0:
                chosen[p] = v
            else:
                why = (r.stdout.strip().splitlines() or ["?"])[-1][:140]
                report["skipped"].append((p, f"{v[0]} -> {v[1]}: pip cannot do it with the protected packages ({why})"))
    if not chosen:
        return report
    if plan_only:
        report["upgraded"] = [f"{p} {v[0]} -> {v[1]} (planned)" for p, v in chosen.items()]
        return report
    venv = e["venv"]
    for _round in range(4):
        if not chosen:
            break
        since = time.strftime("%Y-%m-%d %H:%M:%S")
        before = pip_check(py, where)
        copy = "cp -a --reflink=auto"
        run(f"rm -rf {venv}.bak && {copy} {venv} {venv}.bak", where, timeout=3600, check=True)
        ok, blocked = False, {}
        try:
            r = pip_install(py, where, {p: v[1] for p, v in chosen.items()}, cfile, dry=False)
            if r.returncode:
                raise RuntimeError("pip failed: " + r.stdout.strip()[-300:])
            new = pip_check(py, where) - before
            if new:
                # "gradio 6.8.0 has requirement pillow<13.0,>=8.0, but you have pillow 13.0.0."
                for line in new:
                    m = re.search(r"^(\S+) \S+ has requirement .*, but you have (\S+) ", line)
                    if m and m.group(2).lower() in {c.lower() for c in chosen}:
                        blocked[m.group(2)] = f"{m.group(1)} requires {line.split('has requirement ')[1].split(',')[0]}"
                raise RuntimeError("new dependency conflicts: " + "; ".join(sorted(new))[:300])
            restart(e)
            if not health_ok(e):
                raise RuntimeError("service did not become healthy")
            if not journal_clean(e, since):
                raise RuntimeError("errors in the service log after the restart")
            if name == "ai1":
                state, detail = gpu_test()
                if state == "fail":
                    raise RuntimeError("GPU test failed: " + detail)
            ok = True
        except Exception as ex:
            run(f"rm -rf {venv} && mv {venv}.bak {venv}", where, timeout=3600, check=True)
            if blocked:
                # not a failure of the service: just packages that something installed insists on keeping back
                for pkg, why in blocked.items():
                    key = next(c for c in chosen if c.lower() == pkg.lower())
                    report["skipped"].append((key, f"{chosen[key][0]} -> {chosen[key][1]}: held back, {why}"))
                    chosen.pop(key)
                continue
            report["failed"].append(str(ex))
            report["rolled_back"] = True
            try:
                restart(e)
                if not health_ok(e):
                    report["failed"].append("AFTER ROLLBACK the service is still not healthy: look at it by hand")
            except Exception as ex2:
                report["failed"].append(f"rollback restart failed: {ex2}")
            return report
        if ok:
            report["upgraded"] = [f"{p} {v[0]} -> {v[1]}" for p, v in chosen.items()]
            run(f"rm -rf {venv}.bak", where)
            return report
    return report


# ---------------------------------------------------------------- pinned packages: the ladder
PURE = {"transformers", "diffusers", "gradio", "gradio-client", "safetensors", "huggingface-hub", "tokenizers"}
TORCH_INDEX = "https://download.pytorch.org/whl/cu126"      # CUDA 12.6 builds still include Pascal kernels
TORCH_FAMILY = re.compile(r"^(torch|torchaudio|triton|nvidia-)", re.I)
AI1 = ENVS["ai1"]


def step_constraints(py, free):
    """Pin every protected package except the ones this step is allowed to move."""
    out = run(f"{py} -m pip list --format=json --disable-pip-version-check", "host1", check=True).stdout
    lines = [f"{p['name']}=={p['version']}" for p in json.loads(out)
             if PROTECTED.match(p["name"]) and not free(p["name"])]
    lines.append("setuptools<81")
    return "\n".join(lines)


def ai1_step(label, pip_args, free):
    """Install, restart, test; roll back on any failure. Returns (ok, reason)."""
    py, venv = AI1["venv"] + "/bin/python", AI1["venv"]
    cfile = "/tmp/dependency-fix-ladder.constraints"
    run(f"cat > {cfile} <<'EOF'\n{step_constraints(py, free)}\nEOF", "host1", check=True)
    before = pip_check(py, "host1")
    since = time.strftime("%Y-%m-%d %H:%M:%S")
    run(f"rm -rf {venv}.bak && cp -a {venv} {venv}.bak", "host1", timeout=3600, check=True)
    reason = None
    try:
        r = run(f"{py} -m pip install --no-input --disable-pip-version-check -c {cfile} {pip_args} 2>&1", "host1", timeout=3600)
        if r.returncode:
            raise RuntimeError("pip failed: " + r.stdout.strip()[-250:])
        # the old chatterbox pins are expected to complain now; anything else is not
        new = {l for l in pip_check(py, "host1") - before if not l.startswith("chatterbox-tts ")}
        if new:
            raise RuntimeError("new dependency conflicts: " + "; ".join(sorted(new))[:250])
        restart(AI1)
        if not health_ok(AI1):
            raise RuntimeError("service did not become healthy")
        if not journal_clean(AI1, since):
            raise RuntimeError("errors in the service log after the restart")
        state, detail = gpu_test()
        if state == "fail":
            raise RuntimeError("GPU test failed: " + detail)
        run(f"rm -rf {venv}.bak", "host1")
        return True, ("GPUs were busy so the Chatterbox test was skipped" if state == "busy" else None)
    except Exception as ex:
        reason = str(ex)
        run(f"rm -rf {venv} && mv {venv}.bak {venv}", "host1", timeout=3600, check=True)
        try:
            restart(AI1)
            if not health_ok(AI1):
                reason += "; AFTER ROLLBACK the service is still not healthy: look at it by hand"
        except Exception as ex2:
            reason += f"; rollback restart failed: {ex2}"
        return False, reason


def fix_ladder(findings, plan_only):
    report = {"env": "ai1 pinned packages", "upgraded": [], "skipped": [], "failed": [], "rolled_back": False}
    by = {}
    for f in findings:
        if f["eco"] == "PyPI" and AI1["label"] in f["projects"] and PROTECTED.match(f["name"]):
            by.setdefault(f["name"], []).append(f)
    work = []
    for pkg, fs in sorted(by.items()):
        key, cur = pkg.lower(), fs[0]["version"]
        if key not in PURE and key != "torch":
            report["skipped"].append((pkg, f"{cur}: part of the CUDA/model stack, needs a human ({len(fs)} findings)"))
            continue
        cands = sorted({x for f in fs for x in f["fixed_all"] if vless(cur, x)}, key=vkey)
        if key == "torch":
            cands = [c for c in cands if c.split(".")[:2] in (["2", "7"], ["2", "8"], ["2", "9"])]
        aged = [c for c in cands if (age_days(pkg, c) or 0) >= MIN_AGE_DAYS]
        if not aged:
            report["skipped"].append((pkg, f"{cur}: no fixed release that is old enough" + (" and has a Pascal-capable CUDA 12.6 build" if key == "torch" else "")))
            continue
        work.append((pkg, cur, aged))
    if plan_only:
        report["upgraded"] = [f"{p} {c}: would try {', '.join(v)} in that order (planned)" for p, c, v in work]
        return report
    for pkg, cur, cands in work:
        key = pkg.lower()
        for ver in cands:
            if key == "torch":
                args = f"'torch=={ver}' 'torchaudio=={ver}' --index-url {TORCH_INDEX} --extra-index-url https://pypi.org/simple"
                ok, why = ai1_step(f"{pkg} {ver}", args, lambda n: bool(TORCH_FAMILY.match(n)))
            else:
                ok, why = ai1_step(f"{pkg} {ver}", f"'{pkg}=={ver}'", lambda n, k=key: n.lower() == k)
            if ok:
                report["upgraded"].append(f"{pkg} {cur} -> {ver}" + (f" ({why})" if why else ""))
                cur = ver
            else:
                report["failed"].append(f"{pkg} {cur} -> {ver} was rolled back: {why}")
                report["rolled_back"] = True
                break
    return report


# ---------------------------------------------------------------- a new chatterbox-tts
CB_MARKER = f"{HOME}/.local/share/aur-security-check/chatterbox/reviewed-ok"


def fix_chatterbox(plan_only):
    report = {"env": "chatterbox-tts", "upgraded": [], "skipped": [], "failed": [], "rolled_back": False}
    try:
        want = open(CB_MARKER).read().strip()
    except Exception:
        return report
    py = AI1["venv"] + "/bin/python"
    have = run(f"{py} -m pip show chatterbox-tts 2>/dev/null | sed -n 's/^Version: //p'", "host1").stdout.strip()
    if not want or not have or not vless(have, want):
        return report
    if plan_only:
        report["upgraded"] = [f"chatterbox-tts {have} -> {want} (reviewed; planned)"]
        return report
    ok, why = ai1_step(f"chatterbox-tts {want}", f"'chatterbox-tts=={want}'", lambda n: True)
    if ok:
        report["upgraded"].append(f"chatterbox-tts {have} -> {want}, with whatever its new requirements pulled in"
                                  + (f" ({why})" if why else ""))
    else:
        report["failed"].append(f"chatterbox-tts {have} -> {want} was rolled back: {why}")
        report["rolled_back"] = True
    return report


# ---------------------------------------------------------------- the container image
def fix_image(findings, plan_only):
    fixable = [f for f in findings if f["eco"].startswith("Debian") and f["fixed_all"] and
               any("container image" in p for p in f["projects"])]
    report = {"env": "image", "upgraded": [], "skipped": [], "failed": [], "rolled_back": False}
    if not fixable:
        return report
    names = sorted({f["name"] for f in fixable})
    if plan_only:
        report["upgraded"] = [f"image rebuild would pick up fixes for {len(names)} Debian packages: {', '.join(names[:12])}"]
        return report
    units = ["ai1-gpu-manager", "ai1-tts-stt"]
    e = dict(where="host1", units=units, health="curl -sS -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8100/status", ok=("200", "403"))
    since = time.strftime("%Y-%m-%d %H:%M:%S")
    run("podman tag localhost/ai1-runtime:latest localhost/ai1-runtime:prev", "host1", check=True)
    old_id = run("podman image inspect localhost/ai1-runtime:prev --format '{{.Id}}'", "host1").stdout.strip()
    try:
        # --no-cache: the apt layer must really be fetched again, or the "new" image is the old one
        # The Containerfile only installs its own packages; the ones already in the base image (glibc, apt, ...)
        # are upgraded by a temporary copy with an added `apt-get upgrade`, so the original file is left alone.
        r = run("cd ~/ai1-native/deploy/podman && sed 's/apt-get update && apt-get install/apt-get update \\&\\& apt-get -y upgrade \\&\\& apt-get install/' "
                "Containerfile > /tmp/Containerfile.fix && grep -q 'apt-get -y upgrade' /tmp/Containerfile.fix && "
                "podman build -q --no-cache --pull=newer -t localhost/ai1-runtime:latest -f /tmp/Containerfile.fix . 2>&1; rc=$?; rm -f /tmp/Containerfile.fix; exit $rc",
                "host1", timeout=3600)
        if r.returncode:
            raise RuntimeError("image build failed: " + r.stdout[-300:])
        new_id = run("podman image inspect localhost/ai1-runtime:latest --format '{{.Id}}'", "host1").stdout.strip()
        if new_id == old_id:
            report["skipped"].append(("image", "rebuilt, but identical to the old one: Debian had nothing new for it"))
            return report
        restart(e)
        if not health_ok(e):
            raise RuntimeError("services did not become healthy on the new image")
        if not journal_clean(e, since):
            raise RuntimeError("errors in the service log on the new image")
        report["upgraded"] = [f"image rebuilt with current Debian packages (fixes for {len(names)}: {', '.join(names[:12])})"]
    except Exception as ex:
        report["failed"].append(str(ex))
        run("podman tag localhost/ai1-runtime:prev localhost/ai1-runtime:latest", "host1")
        report["rolled_back"] = True
        try:
            restart(e)
            if not health_ok(e):
                report["failed"].append("AFTER ROLLBACK the services are still not healthy: look at them by hand")
        except Exception as ex2:
            report["failed"].append(f"rollback restart failed: {ex2}")
    return report


# ---------------------------------------------------------------- drill
def drill(name):
    """Restart the real service and prove the backup + restore + health path works, changing nothing."""
    e = ENVS[name]
    venv = e["venv"]
    run(f"rm -rf {venv}.bak && cp -a --reflink=auto {venv} {venv}.bak", e["where"], timeout=3600, check=True)
    try:
        restart(e)
        assert health_ok(e), "unhealthy after restart"
        # pretend something failed: put the backup back and start again
        run(f"rm -rf {venv} && mv {venv}.bak {venv}", e["where"], timeout=3600, check=True)
        restart(e)
        assert health_ok(e), "unhealthy after the rollback"
        print("drill ok: backup, restart, health check, rollback, restart, health check")
    finally:
        run(f"[ -d {venv}.bak ] && [ ! -d {venv} ] && mv {venv}.bak {venv}; rm -rf {venv}.bak", e["where"])


# ---------------------------------------------------------------- main
def main():
    args = sys.argv[1:]
    plan_only = "--plan" in args
    only = args[args.index("--env") + 1] if "--env" in args else None
    if "--drill" in args:
        return drill(args[args.index("--drill") + 1])
    os.makedirs(STATE, exist_ok=True)
    findings, _n, _s, _a, _u, problems = scan.scan()
    reports = []
    for name, e in ENVS.items():
        if only and only != name and not (only == "ai1" and name == "ai1clip"):
            continue
        try:
            reports.append(fix_env(name, e, findings, plan_only))
        except Exception as ex:
            reports.append({"env": name, "upgraded": [], "skipped": [], "failed": [f"could not run: {ex}"], "rolled_back": False})
    if not only or only == "ai1":
        for fn in (lambda: fix_chatterbox(plan_only), lambda: fix_ladder(findings, plan_only)):
            try:
                reports.insert(0 if fn is not None and not reports else len(reports), fn())
            except Exception as ex:
                reports.append({"env": "ai1 extra", "upgraded": [], "skipped": [], "failed": [f"could not run: {ex}"], "rolled_back": False})
    if not only or only == "image":
        try:
            reports.append(fix_image(findings, plan_only))
        except Exception as ex:
            reports.append({"env": "image", "upgraded": [], "skipped": [], "failed": [f"could not run: {ex}"], "rolled_back": False})
    lines, loud = [], False
    for r in reports:
        if not (r["upgraded"] or r["failed"] or r["skipped"]):
            continue
        lines.append(f"\n== {r['env']}")
        lines += [f"  upgraded: {u}" for u in r["upgraded"]]
        lines += [f"  FAILED: {f}" for f in r["failed"]]
        if r["rolled_back"]:
            lines.append("  rolled back to the previous state")
        lines += [f"  left alone: {p}: {why}" for p, why in r["skipped"]]
        loud = loud or bool(r["upgraded"] or r["failed"])
    lines += [f"\nNOT scanned: {p}" for p in problems]
    text = "\n".join(lines).strip() or "nothing to do"
    print(text)
    json.dump({"at": time.strftime("%F %T"), "reports": reports}, open(f"{STATE}/last.json", "w"), indent=1, default=str)
    if plan_only:
        return
    if loud:
        mail("Dependency fixes " + ("FAILED (rolled back)" if any(r["failed"] for r in reports) else "applied"), text[:15000])


if __name__ == "__main__":
    try:
        main()
    except Exception as ex:
        print(f"dependency fix failed: {ex!r}", file=sys.stderr)
        if "--plan" not in sys.argv:
            mail("Dependency fixer FAILED to run", repr(ex))
        sys.exit(1)
