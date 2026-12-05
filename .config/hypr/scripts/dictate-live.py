#!/usr/bin/env python3
"""Live desktop dictation client for dictate-toggle.sh (stdlib only).

Same protocol as the phone's LiveStt.kt: websocket /stt/live on ai1, JSON
{"model":..} first, then binary PCM16 16kHz mono chunks (~0.25s) while still
recording, then {"type":"end"}; server sends "partial" and a "final" text.
Audio is also kept in RAWFILE so the caller can fall back to the one-shot
upload if the live route fails (exit code 3, nothing printed).

Usage: dictate-live.py HOST PORT MODEL RAWFILE   (SIGTERM/SIGINT = stop)
Prints the final text on stdout, exit 0. Text is never typed while recording.
"""
import base64, hashlib, html, json, os, signal, socket, struct, subprocess, sys, threading, time

host, port, model, rawfile = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
SEND = 8000
stop = threading.Event()
for s in (signal.SIGTERM, signal.SIGINT):
    signal.signal(s, lambda *_: stop.set())

def frame(opcode, payload=b""):
    hdr = bytes([0x80 | opcode])
    n = len(payload)
    if n < 126: hdr += bytes([0x80 | n])
    elif n < 65536: hdr += bytes([0x80 | 126]) + struct.pack(">H", n)
    else: hdr += bytes([0x80 | 127]) + struct.pack(">Q", n)
    mask = os.urandom(4)
    return hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload))

send_lock = threading.Lock()
def ssend(sock, data):
    with send_lock: sock.sendall(data)

def recvn(sock, n):
    buf = b""
    while len(buf) < n:
        d = sock.recv(n - len(buf))
        if not d: raise EOFError
        buf += d
    return buf

def read_msg(sock):
    data, op0 = b"", None
    while True:
        b1, b2 = recvn(sock, 2)
        op, n = b1 & 0x0F, b2 & 0x7F
        if n == 126: n = struct.unpack(">H", recvn(sock, 2))[0]
        elif n == 127: n = struct.unpack(">Q", recvn(sock, 8))[0]
        p = recvn(sock, n)
        if op == 8: raise EOFError
        # The server pings every 20s and drops the connection after 20s without
        # a pong -- exactly the 40s after which live partials used to stop.
        if op == 9:
            ssend(sock, frame(10, p)); continue
        if op == 10: continue
        if op in (1, 2): op0 = op
        data += p
        if b1 & 0x80: return op0, data

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(3)

sock = None
state = {"final": None, "failed": False, "ready": False}

# ---- the one recording notification (id 9171), kept up to date ----------
# dictate-toggle.sh shows "waiting for mic"; from the first real audio this
# thread owns the card: summary "Recording", body = live transcript (settled
# words normal, the still-changing tail in italics), like the phone overlay.
# One thread, synchronous notify-send, newest content only, at most one
# update per NOTIFY_GAP s and only on change -- updates can't arrive out of
# order and a fast stream of partials costs ~2 notify-send runs a second.
NOTIFY_GAP = 0.5
note = {"want": None, "sent": None, "closed": False}
note_cv = threading.Condition()

def show(summary, body, urgency="normal"):
    with note_cv:
        if note["closed"]: return
        note["want"] = (summary, body, urgency)
        note_cv.notify()

def notifier():
    while True:
        with note_cv:
            while note["want"] == note["sent"] and not note["closed"]: note_cv.wait()
            if note["want"] == note["sent"]: return
            want = note["want"]
        subprocess.run(["notify-send", "-t", "0", "-u", want[2], "-r", "9171", "-a", "Dictate",
                        want[0], want[1]], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        note["sent"] = want
        time.sleep(NOTIFY_GAP)

notify_thread = threading.Thread(target=notifier, daemon=True)
notify_thread.start()

RECORDING = "● Recording - speak now"
transcript = {"stable": "", "tentative": ""}

def transcript_markup():
    st, tt = html.escape(transcript["stable"]), html.escape(transcript["tentative"])
    if tt: return (st + " " if st else "") + "<i>" + tt + "</i>"
    return st or "(SUPER+CTRL+t to stop)"

def connect():
    global sock
    try:
        c = socket.create_connection((host, port), 4)
        c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        key = base64.b64encode(os.urandom(16)).decode()
        c.sendall((f"GET /stt/live HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
                   f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
                   f"X-Peer-Agent: 1\r\n\r\n").encode())
        resp = b""
        while b"\r\n\r\n" not in resp: resp += recvn(c, 1)
        if b" 101 " not in resp.split(b"\r\n")[0]: raise OSError(resp.split(b"\r\n")[0].decode())
        c.sendall(frame(1, json.dumps({"model": model}).encode()))
        sock = c
        threading.Thread(target=receiver, daemon=True).start()
        state["ready"] = True
    except Exception as e:
        print(f"connect: {e}", file=sys.stderr)
        state["failed"] = True   # keep recording locally; caller uploads the file

def receiver():
    try:
        while True:
            _, d = read_msg(sock)
            m = json.loads(d)
            if os.environ.get("DICTATE_DEBUG"): print("rx", m, file=sys.stderr)
            if m.get("type") == "partial":
                transcript["stable"], transcript["tentative"] = m.get("stable", ""), m.get("tentative", "")
                if not stop.is_set(): show(RECORDING, transcript_markup())
            if m.get("type") == "final": state["final"] = m.get("text", ""); return
            if m.get("type") == "error": state["failed"] = True; return
    except Exception:
        state["failed"] = True

# Recording starts immediately; the connection is made in the background and
# any audio recorded meanwhile is sent as soon as it is up.
rec = subprocess.Popen(["parecord", "--raw", "--rate=16000", "--channels=1", "--format=s16le",
                        "--latency-msec=50", "--device=@DEFAULT_SOURCE@"], stdout=subprocess.PIPE)
def stopper():
    stop.wait()
    rec.terminate()
threading.Thread(target=stopper, daemon=True).start()
ct = threading.Thread(target=connect, daemon=True); ct.start()

pend = b""
# A suspended Bluetooth mic delivers ~1.2s of digital silence while the headset
# switches profile; speech in that window is lost. Tell the user when audio is
# really flowing (first non-zero sample) instead of when parecord merely started.
awake = False
with open(rawfile, "wb") as raw:
    while True:
        d = rec.stdout.read(4000)
        if not d: break
        if not awake and any(d):
            awake = True
            # Replaces the "waiting" warning and stays up for the whole recording.
            show(RECORDING, transcript_markup())
        raw.write(d); raw.flush()
        pend += d
        if len(pend) >= SEND and state["ready"] and not state["failed"]:
            try: ssend(sock, frame(2, pend)); pend = b""
            except Exception: state["failed"] = True
ct.join(5)
# Stopped: last card update is "Transcribing…" (with the text so far); the
# caller replaces it with the result. Nothing is sent after this.
show("Transcribing…", transcript_markup() if transcript["stable"] or transcript["tentative"] else "")
with note_cv:
    note["closed"] = True
    note_cv.notify()
try:
    if pend and state["ready"] and not state["failed"]: ssend(sock, frame(2, pend))
    if state["ready"] and not state["failed"]: ssend(sock, frame(1, json.dumps({"type": "end"}).encode()))
except Exception:
    state["failed"] = True
deadline = time.time() + 30
while state["final"] is None and not state["failed"] and time.time() < deadline: time.sleep(0.05)
if state["final"] is None: fail("no final text from live route")
notify_thread.join(3)
print(state["final"], end="")
