#!/usr/bin/env python3
"""Rate-limited desktop warnings when memory/swap get critical or the system
starts thrashing. Pure /proc reads every 15s (negligible cost). The last-resort
kill is earlyoom's job (only when swap is ~96% used); this just tells you
earlier. Levels: swap >=85% warn, >=93% or RAM<8% critical, memory PSI = thrash."""
import subprocess, time

def meminfo():
    d = {}
    for l in open("/proc/meminfo"):
        k, v = l.split(":", 1); d[k] = int(v.split()[0])
    return d

def psi():
    out = {}
    for l in open("/proc/pressure/memory"):
        kind, *kv = l.split(); out[kind] = {k: float(v) for k, v in (x.split("=") for x in kv)}
    return out

def top_procs(n=4):
    r = subprocess.run(["ps", "-eo", "rss,comm", "--sort=-rss", "--no-headers"], capture_output=True, text=True).stdout.splitlines()[:n]
    return ", ".join(f"{l.split(None,1)[1]} {int(l.split()[0])//1024}M" for l in r)

LIMITS = {"warn": 900, "crit": 300, "thrash": 180}   # seconds between repeats per level
last = {}
def notify(level, title, body, urgency):
    now = time.time()
    if now - last.get(level, 0) < LIMITS[level]: return
    last[level] = now
    subprocess.run(["notify-send", "-u", urgency, "-a", "memwatch", title, body])

while True:
    try:
        m = meminfo(); p = psi()
        swap_total = m["SwapTotal"]; swap_used = (swap_total - m["SwapFree"]) / swap_total * 100 if swap_total else 0
        avail = m["MemAvailable"] / m["MemTotal"] * 100
        full10 = p["full"]["avg10"]; some10 = p["some"]["avg10"]
        if full10 >= 15 or some10 >= 50:
            notify("thrash", "System is thrashing",
                   f"memory stall some {some10:.0f}% / full {full10:.0f}% (10s). swap {swap_used:.0f}%, RAM avail {avail:.0f}%. Biggest: {top_procs()}", "critical")
        elif swap_used >= 93 or avail < 8:
            notify("crit", "Memory critical",
                   f"swap {swap_used:.0f}% used, RAM avail {avail:.0f}%. earlyoom kills claude/node at ~96% swap. Biggest: {top_procs()}", "critical")
        elif swap_used >= 85:
            notify("warn", "Swap getting full", f"swap {swap_used:.0f}% used, RAM avail {avail:.0f}%. Biggest: {top_procs()}", "normal")
    except Exception as e:
        print("memwatch:", e, flush=True)
    time.sleep(15)
