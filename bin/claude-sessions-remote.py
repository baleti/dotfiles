#!/usr/bin/env python3
"""Print this host's live Claude Code sessions as JSON rows (same shape as
claude-usage-daemon.py list_sessions, plus host/account). Read-only.
Run on a remote host via ssh by the usage daemon."""
import json, os, socket, subprocess, sys
from pathlib import Path

home = Path.home()
host = socket.gethostname().split(".")[0]

panes = {}
try:
    out = subprocess.run(
        ["tmux", "list-panes", "-a", "-F",
         "#{pane_tty}\t#{session_id}\t#{window_id}\t#{pane_id}\t#{pane_title}"],
        capture_output=True, timeout=3, text=True, check=True).stdout
    for line in out.splitlines():
        p = line.split("\t", 4)
        if len(p) == 5:
            panes[p[0]] = {"session": p[1].lstrip("$"), "window": p[2].lstrip("@"),
                           "pane": p[3].lstrip("%"), "title": p[4]}
except Exception:
    pass

def tokens(path):
    try:
        size = path.stat().st_size
        with path.open("rb") as fh:
            fh.seek(max(0, size - 1_500_000))
            data = fh.read().decode("utf-8", errors="ignore")
    except OSError:
        return None, None, None
    for line in reversed(data.split("\n")):
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        if rec.get("type") != "assistant":
            continue
        m = rec.get("message") or {}
        u = m.get("usage")
        if u and m.get("model") != "<synthetic>":
            return ((u.get("input_tokens") or 0) + (u.get("cache_creation_input_tokens") or 0)
                    + (u.get("cache_read_input_tokens") or 0)), u.get("output_tokens"), m.get("model")
    return None, None, None


rows = []
for cfg in sorted(home.glob(".claude*")):
    sdir = cfg / "sessions"
    if not sdir.is_dir():
        continue
    account = cfg.name.lstrip(".")
    for f in sdir.glob("*.json"):
        try:
            d = json.loads(f.read_text())
            pid = int(d.get("pid"))
        except (OSError, ValueError, TypeError):
            continue
        if not Path(f"/proc/{pid}").is_dir():
            continue
        try:
            state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
        except OSError:
            continue
        cwd = d.get("cwd") or ""
        sid = d.get("sessionId")
        ts = None
        ctx = out_t = model = None
        if sid and cwd:
            tp = cfg / "projects" / cwd.replace(".", "-").replace("/", "-") / f"{sid}.jsonl"
            ctx, out_t, model = tokens(tp)
            try:
                ts = int(tp.stat().st_mtime * 1000)
            except OSError:
                pass
        try:
            tty = os.readlink(f"/proc/{pid}/fd/0")
        except OSError:
            tty = None
        pane = panes.get(tty) if tty else None
        rows.append({
            "account": account, "host": host, "remote": True,
            "pid": pid,
            "status": "stopped" if state == "T" else d.get("status"),
            "title": (pane or {}).get("title") or d.get("name"),
            "cwd": cwd, "session_id": sid,
            "tmux_self_session": None,
            "tmux_session": pane["session"] if pane else None,
            "tmux_window": pane["window"] if pane else None,
            "tmux_pane": pane["pane"] if pane else None,
            "updated_at_ms": ts or d.get("updatedAt"),
            "context_tokens": ctx, "last_output_tokens": out_t, "model": model,
            "hypr_address": None, "hypr_class": None, "hypr_title": None,
            "hypr_workspace": None, "hypr_monitor": None,
        })
json.dump(rows, sys.stdout)
