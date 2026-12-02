#!/usr/bin/env python3
"""Reads what the ai1 watch on host1 found and emails when something needs attention (host1 has no mail).

  - the hourly regression test failed twice in a row (and again when it recovers)
  - the watch itself stopped running, or host1 has been unreachable for many hours
  - NEW high or critical advisories in the ai1 Python environment (with what pins them)
  - a newer chatterbox-tts release (it pins torch, transformers, diffusers and gradio, so it unlocks their updates)
  - Debian packages in the image that can be upgraded
Run hourly by ai1-watch-report.timer. First run records the current advisories silently.
"""
import json, os, subprocess, sys, time

HOME = os.path.expanduser("~")
STATE = f"{HOME}/.local/share/ai1-watch-report"
MAIL, TO = f"{HOME}/.config/claude-email/mail", "baleti3266@gmail.com"
os.makedirs(STATE, exist_ok=True)
try:
    st = json.load(open(f"{STATE}/state.json"))
except Exception:
    st = {}


def mail(subject, body):
    subprocess.run([MAIL, "send", "--to", TO, "--subject", subject, "--body", body], capture_output=True)


def save():
    json.dump(st, open(f"{STATE}/state.json", "w"), indent=1)


r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", "host1", "~/.local/bin/ai1-watch --status"],
                   capture_output=True, text=True, timeout=120)
if r.returncode:
    st["unreachable"] = st.get("unreachable", 0) + 1
    if st["unreachable"] == 8 and not st.get("told_unreachable"):
        mail("host1 (ai1) unreachable for 8 hours", f"The hourly ai1 check could not reach host1 over ssh: {r.stderr.strip()[-300:]}")
        st["told_unreachable"] = True
    save()
    sys.exit(0)
st["unreachable"], st["told_unreachable"] = 0, False
d = json.loads(r.stdout)
now = d["now"]
t = d.get("test")

# --- the hourly test
if not t or now - t["epoch"] > 3 * 3600 + 900:
    if not st.get("told_stale"):
        mail("ai1 watch stopped running on host1", "No regression test result in the last 3 hours (timer ai1-watch-test.timer on host1).")
        st["told_stale"] = True
else:
    st["told_stale"] = False
    fails = d["consecutive_failures"]
    if fails >= 2:
        bad = [c for c in t["checks"] if not c["ok"]]
        if now - st.get("alerted_at", 0) > 6 * 3600:
            mail(f"ai1 regression test FAILING ({fails} hours in a row)",
                 "Failing checks at %s:\n%s\n\nLook: ssh host1; ~/.local/bin/ai1-watch --test --verbose; journalctl --user -u ai1-tts-stt"
                 % (t["t"], "\n".join(f"- {c['name']}: {c['detail']}" for c in bad)))
            st["alerted_at"] = now
    elif fails == 0 and st.get("alerted_at"):
        mail("ai1 regression test passes again", f"All checks passed at {t['t']}.")
        st["alerted_at"] = 0

# --- the nightly GPU test (a real Chatterbox synthesis)
g = d.get("gpu")
if g and g["state"] == "fail" and st.get("gpu_alert") != g["epoch"]:
    mail("ai1 nightly GPU test FAILED (Chatterbox)", f"At {g['t']}: {json.dumps(g['detail'])[:1500]}\n\nRun on host1: ~/.local/bin/ai1-watch --gpu-test")
    st["gpu_alert"] = g["epoch"]

# --- the daily check
daily = d.get("daily")
if daily:
    seen = set(st.get("seen_advisories", []))
    keys = {f"{f['pkg']}:{f['version']}:{f['id']}": f for f in daily["findings"]}
    if "seen_advisories" not in st:
        st["seen_advisories"] = sorted(keys)                       # first run: baseline, no email
    else:
        new = [f for k, f in keys.items() if k not in seen and f["severity"] in ("CRITICAL", "HIGH")]
        if new:
            lines = [f"- [{f['severity']}] {f['pkg']} {f['version']} {f['id']}: {f['summary']}"
                     + (f" (fixed in {', '.join(f['fixed'][:3])})" if f["fixed"] else " (no fix yet)")
                     + (f"  [pinned by {', '.join(f['pinned_by'])}]" if f["pinned_by"] else "") for f in new[:40]]
            mail(f"ai1: {len(new)} new high/critical advisories", "\n".join(lines) +
                 "\n\nThe weekly dependency fixer upgrades what it may; packages pinned by chatterbox-tts need a chatterbox update.")
        st["seen_advisories"] = sorted(seen | set(keys))
    cb = next((o for o in daily["outdated"] if o["pkg"] == "chatterbox-tts"), None)
    if cb and st.get("told_chatterbox") != cb["latest"]:
        mail(f"chatterbox-tts {cb['latest']} is out (installed {cb['installed']})",
             "It pins torch, transformers, diffusers and gradio exactly, so a new release is what unlocks their security updates. "
             "Not installed automatically: it needs testing on the GTX 1060s (Pascal).")
        st["told_chatterbox"] = cb["latest"]
    deb = daily.get("debian_upgradable") or []
    if deb and st.get("told_debian") != sorted(deb):
        mail(f"ai1 image: {len(deb)} Debian packages can be upgraded", ", ".join(deb[:40]) + "\n\nThe weekly fixer rebuilds the image (Wednesday ~03:40).")
        st["told_debian"] = sorted(deb)
save()
