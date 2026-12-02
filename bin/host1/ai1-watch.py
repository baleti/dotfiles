#!/usr/bin/env python3
"""ai1 watch: runs on host1. Regression tests every hour, advisories and "is it up to date" every day.

  ai1-watch --test      the hourly regression test (services, GPUs, a real speech synthesis in a throwaway container)
  ai1-watch --gpu-test  a real Chatterbox synthesis on a GPU in a throwaway container (about a minute; not hourly)
  ai1-watch --daily     known vulnerabilities in the Python environment, newer releases, fixable Debian packages
  ai1-watch --status    JSON of the last results (host3 reads this over ssh and sends the emails)

It changes nothing on the system: the speech synthesis runs in its own container from the same image and the
same read-only volume as the real service, so it exercises exactly what is deployed without touching the
live process or the GPUs. Results: ~/.local/share/ai1-watch/.
"""
import glob, json, os, re, subprocess, sys, time, urllib.request
from concurrent.futures import ThreadPoolExecutor

HOME = os.path.expanduser("~")
STATE = f"{HOME}/.local/share/ai1-watch"
VENV = f"{HOME}/ai1-native/venv"
IMAGE = "localhost/ai1-runtime:latest"
UNITS = ["ai1-pod", "ai1-gpu-manager", "ai1-tts-stt"]
os.makedirs(STATE, exist_ok=True)


def sh(cmd, timeout=120):
    try:
        r = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True, timeout=timeout)
        return r.returncode, (r.stdout + r.stderr).strip()
    except subprocess.TimeoutExpired:
        return 124, "timed out"


# ------------------------------------------------------------------ hourly regression test
SMOKE = r'''
import time, numpy as np
t0 = time.time()
import PIL, fastapi, starlette, uvicorn, soundfile, faster_whisper
from kokoro_onnx import Kokoro
k = Kokoro("/ai1/models/tts-stt-cache/kokoro-v1.0.onnx", "/ai1/models/tts-stt-cache/voices-v1.0.bin")
samples, rate = k.create("Health check for the speech service.", voice="af_heart", speed=1.0, lang="en-us")
assert rate >= 16000 and len(samples) > rate, f"too short: {len(samples)} samples at {rate}"
assert np.isfinite(samples).all() and float(np.abs(samples).max()) > 0.01, "silent or broken audio"
print(f"ok {len(samples)/rate:.1f}s of audio in {time.time()-t0:.1f}s; pillow {PIL.__version__} starlette {starlette.__version__}")
'''


def run_tests():
    checks = []

    def add(name, ok, detail=""):
        checks.append({"name": name, "ok": bool(ok), "detail": str(detail)[:300]})

    rc, out = sh("systemctl --user is-active " + " ".join(UNITS))
    states = out.split()
    add("units active", states == ["active"] * len(UNITS), out.replace("\n", " "))
    rc, out = sh("podman ps --format '{{.Names}}:{{.Status}}'")
    up = [l for l in out.splitlines() if l.split(":", 1)[0].startswith(("systemd-ai1-gpu-manager", "systemd-ai1-tts-stt"))]
    add("containers up", len(up) == 2 and all("Up" in l for l in up), out.replace("\n", " "))

    # restarts since the last run: informational unless it keeps happening
    rc, started = sh("systemctl --user show ai1-tts-stt -p ActiveEnterTimestamp --value")
    rc, nrest = sh("systemctl --user show ai1-tts-stt -p NRestarts --value")
    prev = last("test") or {}
    prev_n = int(prev.get("restarts", nrest or 0) or 0)
    add("no restart loop", int(nrest or 0) - prev_n < 3, f"restarts {prev_n} -> {nrest}, up since {started}")

    rc, code = sh("curl -sS -m 10 -o /dev/null -w '%{http_code}' http://127.0.0.1:8100/status")
    add("speech server answers", code in ("200", "403"), f"HTTP {code}")   # 403: it only talks to the phone's subnet
    rc, out = sh("podman exec systemd-ai1-gpu-manager python3 -c \"import urllib.request,urllib.error\n"
                 "try:\n r=urllib.request.urlopen('http://127.0.0.1:8101/',timeout=5); print(r.status)\n"
                 "except urllib.error.HTTPError as e: print(e.code)\"")
    add("GPU manager answers", out.strip().isdigit(), out)

    rc, out = sh("nvidia-smi --query-gpu=index,name,memory.used,memory.total,temperature.gpu --format=csv,noheader")
    gpus = [l for l in out.splitlines() if "GTX" in l or "NVIDIA" in l]
    add("two GPUs visible", len(gpus) == 2 and "ERR" not in out, out.replace("\n", " | "))
    rc, out = sh("podman exec systemd-ai1-tts-stt /ai1/venv/bin/python -c "
                 "\"import torch;print(torch.cuda.is_available(), torch.cuda.device_count(), torch.__version__)\"", 90)
    add("torch sees the GPUs", out.split()[:2] == ["True", "2"], out)

    rc, out = sh("journalctl --user -u ai1-tts-stt -u ai1-gpu-manager --since '-65 min' --no-pager 2>/dev/null "
                 "| grep -ciE 'CUDA error|out of memory|illegal memory|segfault|Traceback'")
    n = int(out.strip() or 0) if out.strip().isdigit() else 0
    add("no CUDA/memory errors in the log", n == 0, f"{n} matching lines in the last hour")

    rc, out = sh("nice -n 19 podman run --rm --memory=3g --user 1000:1000 -v " + HOME + "/ai1-native:/ai1:ro "
                 "-e HOME=/ai1/home -e HF_HUB_OFFLINE=1 -e PYTHONDONTWRITEBYTECODE=1 -e NUMBA_CACHE_DIR=/tmp/numba "
                 "-e XDG_CACHE_HOME=/tmp/xdg " + IMAGE + " /ai1/venv/bin/python -c '" + SMOKE.replace("'", "'\\''") + "'", 240)
    add("speech synthesis works (Kokoro, throwaway container)", rc == 0 and out.splitlines()[-1:] and out.splitlines()[-1].startswith("ok"),
        out.splitlines()[-1] if out else "no output")
    return checks, int(nrest or 0), started


def last(kind):
    try:
        lines = open(f"{STATE}/{kind}.jsonl").read().strip().splitlines()
        return json.loads(lines[-1]) if lines else None
    except Exception:
        return None


def record(kind, entry, keep=400):
    path = f"{STATE}/{kind}.jsonl"
    try:
        lines = open(path).read().strip().splitlines()
    except Exception:
        lines = []
    lines.append(json.dumps(entry))
    open(path, "w").write("\n".join(lines[-keep:]) + "\n")


def cmd_test():
    checks, nrest, started = run_tests()
    ok = all(c["ok"] for c in checks)
    record("test", {"t": time.strftime("%F %T"), "epoch": int(time.time()), "ok": ok, "restarts": nrest, "started": started, "checks": checks})
    for c in checks:
        print(("ok   " if c["ok"] else "FAIL ") + c["name"] + (": " + c["detail"] if not c["ok"] or "--verbose" in sys.argv else ""))
    sys.exit(0 if ok else 1)


# ------------------------------------------------------------------ the full test: Chatterbox on a GPU
GPU_SCRIPT = r'''
import json, sys, time, torch
t0 = time.time()
need = 4.8e9
dev = next((f"cuda:{i}" for i in range(torch.cuda.device_count()) if torch.cuda.mem_get_info(i)[0] > need), None)
arch = torch.cuda.get_arch_list()
# A GTX 1060 is sm_61. Its binary is compatible with sm_60 kernels (the stock torch 2.6 cu124 build has sm_60 and no
# sm_61 entry), so either one, or PTX for 6.x, means it can run. Builds that drop both are the real danger.
pascal = [a for a in arch if a in ("sm_60", "sm_61", "compute_60", "compute_61")]
out = {"torch": torch.__version__, "arch": arch, "pascal_ok": bool(pascal)}
if dev is None:
    out["busy"] = True; print(json.dumps(out)); sys.exit(3)
import numpy as np
from chatterbox.tts import ChatterboxTTS
from huggingface_hub import snapshot_download
ckpt = snapshot_download(repo_id="ResembleAI/chatterbox", allow_patterns=["*.safetensors", "*.json", "*.txt"], local_files_only=True)
m = ChatterboxTTS.from_local(ckpt, dev)
m.prepare_conditionals("/ai1/models/tts-stt-cache/chatterbox-voices/af_alloy.wav", exaggeration=0.5)
wav = m.generate("This is a regression test of the speech service.").squeeze().cpu().numpy()
secs = len(wav) / m.sr
assert out["pascal_ok"], f"this torch build has no kernels for Pascal GPUs (has {arch})"
assert secs > 1.0 and np.isfinite(wav).all() and float(np.sqrt((wav ** 2).mean())) > 0.01, f"bad audio: {secs:.1f}s"
out.update(device=dev, audio_seconds=round(secs, 1), seconds=round(time.time() - t0, 1), ok=True)
print(json.dumps(out))
'''


def quadlet_args():
    """podman run arguments that give a throwaway container the same GPU access as the real service."""
    args = ["--rm", "--read-only", "--tmpfs", "/tmp", "--cap-drop=ALL", "--security-opt", "no-new-privileges", "--userns=keep-id",
            "--memory=12g", "--memory-swap=12g", "--workdir", "/ai1/src/tts-stt-server"]
    for line in open(f"{HOME}/.config/containers/systemd/ai1-tts-stt.container"):
        line = line.strip()
        if line.startswith("AddDevice="):
            args += ["--device", line.split("=", 1)[1]]
        elif line.startswith("Volume="):
            args += ["-v", line.split("=", 1)[1].replace(":rw", ":ro")]
        elif line.startswith("Environment=") and not line.split("=", 1)[1].startswith(("TTS_STT_", "GPU_MANAGER_URL")):
            args += ["-e", line.split("=", 1)[1]]
    return args


def cmd_gpu_test():
    args = " ".join(f"'{a}'" for a in quadlet_args())
    rc, out = sh(f"nice -n 19 podman run {args} {IMAGE} /ai1/venv/bin/python -c '{GPU_SCRIPT.replace(chr(39), chr(39) + chr(92) + chr(39) + chr(39))}' 2>&1", 900)
    line = next((l for l in reversed(out.splitlines()) if l.startswith("{")), "")
    try:
        res = json.loads(line)
    except Exception:
        res = {}
    state = "pass" if rc == 0 and res.get("ok") else "busy" if rc == 3 else "fail"
    detail = res if res else {"output": out[-500:]}
    if state == "fail" and not res:
        detail["error"] = out.strip().splitlines()[-1][:300] if out.strip() else "no output"
    record("gpu", {"t": time.strftime("%F %T"), "epoch": int(time.time()), "state": state, "detail": detail}, keep=60)
    print(state, json.dumps(detail)[:400])
    sys.exit(0 if state in ("pass", "busy") else 1)


# ------------------------------------------------------------------ daily: advisories and "is it current"
def api(path, body=None):
    req = urllib.request.Request("https://api.osv.dev/v1/" + path, data=json.dumps(body).encode() if body else None,
                                 headers={"Content-Type": "application/json", "User-Agent": "ai1-watch"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def installed():
    out = {}
    for m in glob.glob(f"{VENV}/lib/python*/site-packages/*.dist-info/METADATA"):
        head = open(m, errors="replace").read()
        n, v = re.search(r"^Name: (\S+)", head, re.M), re.search(r"^Version: (\S+)", head, re.M)
        if n and v:
            out[n.group(1).lower().replace("_", "-")] = (v.group(1), head)
    return out


def vkey(v):
    return [int(x) if x.isdigit() else x for x in re.split(r"[.\-+]", v)]


def cmd_daily():
    pk = installed()
    # what pins what: chatterbox-tts declares exact versions of torch, transformers, diffusers, gradio...
    pinned_by = {}
    for owner, (ver, meta) in pk.items():
        for dep, pin in re.findall(r"^Requires-Dist: ([A-Za-z0-9_.\-]+)==([\w.\-+]+)(?:;[^\n]*)?$", meta, re.M):
            pinned_by.setdefault(dep.lower().replace("_", "-"), []).append(f"{owner}=={pin}")
    keys = sorted(pk)
    res = api("querybatch", {"queries": [{"package": {"ecosystem": "PyPI", "name": k}, "version": pk[k][0]} for k in keys]})
    hits = {k: [v["id"] for v in r.get("vulns", [])] for k, r in zip(keys, res["results"]) if r.get("vulns")}
    ids = sorted({i for v in hits.values() for i in v})
    with ThreadPoolExecutor(8) as pool:
        det = dict(zip(ids, pool.map(lambda i: api("vulns/" + i), ids)))
    findings, seen = [], set()
    for k, vs in sorted(hits.items()):
        for vid in sorted(vs, key=lambda x: (not x.startswith("GHSA"), x)):
            d = det[vid]
            names = {vid, *d.get("aliases", [])}
            if names & seen or d.get("withdrawn"):
                continue
            seen |= names
            fixed = sorted({e["fixed"] for a in d.get("affected", []) if a.get("package", {}).get("name", "").lower().replace("_", "-") == k
                            for r in a.get("ranges", []) if r.get("type") != "GIT" for e in r["events"] if "fixed" in e}, key=vkey)
            findings.append({"pkg": k, "version": pk[k][0], "id": vid, "severity": str(d.get("database_specific", {}).get("severity") or "unrated").upper(),
                             "summary": (d.get("summary") or "")[:140], "fixed": fixed, "pinned_by": pinned_by.get(k, [])})
    # newer releases of the packages that matter most
    outdated = []
    for k in ["torch", "transformers", "diffusers", "gradio", "chatterbox-tts", "faster-whisper", "kokoro-onnx", "onnxruntime", "ctranslate2", "pillow", "starlette"]:
        if k in pk:
            try:
                with urllib.request.urlopen(f"https://pypi.org/pypi/{k}/json", timeout=30) as r:
                    latest = json.load(r)["info"]["version"]
                if latest != pk[k][0]:
                    outdated.append({"pkg": k, "installed": pk[k][0], "latest": latest, "pinned_by": pinned_by.get(k, [])})
            except Exception:
                pass
    rc, out = sh(f"podman run --rm --user 0 {IMAGE} sh -c 'apt-get update -qq >/dev/null 2>&1; apt list --upgradable 2>/dev/null | tail -n +2'", 300)
    debian = [l.split("/")[0] + " " + l.split(" ")[-1].rstrip("]") if False else l.split("/")[0] for l in out.splitlines() if "/" in l] if rc == 0 else None
    rc, drv = sh("nvidia-smi --query-gpu=driver_version --format=csv,noheader | head -1")
    entry = {"t": time.strftime("%F %T"), "epoch": int(time.time()), "packages": len(pk), "findings": findings, "outdated": outdated,
             "debian_upgradable": debian, "nvidia_driver": drv.strip(),
             "chatterbox_pins": {p: v for p, v in pinned_by.items() if any(o.startswith("chatterbox") for o in v)}}
    record("daily", entry, keep=60)
    high = [f for f in findings if f["severity"] in ("CRITICAL", "HIGH")]
    print(f"{len(pk)} packages, {len(findings)} advisories ({len(high)} high/critical), "
          f"{len(outdated)} newer releases of key packages, "
          f"{'?' if debian is None else len(debian)} Debian packages upgradable in the image")


def cmd_status():
    t, d, g = last("test"), last("daily"), last("gpu")
    hist = []
    try:
        hist = [json.loads(l) for l in open(f"{STATE}/test.jsonl").read().strip().splitlines()[-24:]]
    except Exception:
        pass
    fails = 0
    for h in reversed(hist):
        if h["ok"]:
            break
        fails += 1
    print(json.dumps({"now": int(time.time()), "test": t, "consecutive_failures": fails, "failures_24h": sum(1 for h in hist if not h["ok"]),
                      "runs_24h": len(hist), "daily": d, "gpu": g}))


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else ""
    {"--test": cmd_test, "--daily": cmd_daily, "--status": cmd_status, "--gpu-test": cmd_gpu_test}.get(mode, lambda: print(__doc__))()
