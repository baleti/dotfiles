#!/usr/bin/env python3
"""appmenu-daemon: menus for the mod+a global menu, for programs that cannot expose one themselves.

The picker (~/.config/hypr/scripts/appmenu-atspi.py) asks, in this order: the window's own menu socket, this daemon, AT-SPI.
The daemon sleeps in accept() until mod+a: no polling, no per-window sockets, nothing runs in the background.

Protocol: unix socket $XDG_RUNTIME_DIR/appmenu/daemon.sock, one JSON line per request, `win` = {"pid","class","title"}:
    {"cmd":"menu","win":..}              -> {"title","items":[{"id","label","path","shortcut","checked"}]}
                                            {"none":true} = no provider for this window, {"error":".."} = provider failed
    {"cmd":"activate","win":..,"id":..}  -> {"ok":true} or {"error":".."}

A provider is a class with match(win) -> key or None, menu(key) -> items, activate(key, id). Add it to PROVIDERS.
Rhino and Revit are only talked to through their public command lines (`rb`, `revit`); neither project knows about this daemon.
Which windows show a Revit is configured in ~/.config/appmenu/config.json (private to the machine, see config.example.json).
"""
import base64, gzip, json, os, re, socket, subprocess, sys, threading, time

HOME = os.path.expanduser("~")
HERE = os.path.dirname(os.path.realpath(__file__))
SOCK = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/run/user/%d" % os.getuid()), "appmenu", "daemon.sock")
CONFIG = os.environ.get("APPMENU_CONFIG", os.path.join(HOME, ".config/appmenu/config.json"))
CACHE = os.environ.get("APPMENU_CACHE", os.path.join(HOME, ".cache/appmenu"))


class ProviderError(Exception):
    pass


def log(msg):
    print(msg, file=sys.stderr, flush=True)


def config():
    try:
        with open(CONFIG) as f:
            return json.load(f)
    except FileNotFoundError:
        return {}


def run(argv, timeout, env=None):
    try:
        return subprocess.run(argv, capture_output=True, text=True, timeout=timeout, env=env, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        raise ProviderError("no answer within %d s" % timeout)
    except OSError as e:
        raise ProviderError(str(e))


def proc_read(pid, name):
    try:
        with open("/proc/%d/%s" % (pid, name), "rb") as f:
            return f.read()
    except OSError:
        return b""


class Rhino:
    """Rhino under Wine in bubblewrap. bridge/menu.py inside Rhino exports the Win32 menu; `rb` reaches it."""
    title = "Rhino"
    max_age = 0             # a local round trip: always read it live, so check marks are right
    RB = os.path.join(HOME, "src/rhino-ballet/bin/rb")

    def match(self, win):
        pid = win["pid"]
        if proc_read(pid, "comm").strip() != b"Rhino.exe":
            return None
        while pid > 1:      # up to the sandbox, whose command line names the bridge session
            m = re.search(rb"\0RB_INSTANCE\0([^\0]+)\0", proc_read(pid, "cmdline"))
            if m:
                return m[1].decode()
            stat = proc_read(pid, "stat")
            if not stat:
                break
            pid = int(stat[stat.rindex(b")") + 2:].split()[1])
        return None

    def _py(self, key, code):
        r = run([self.RB, "-s", key, "-t", "8", "--json", "py", "-c", code], 12)
        try:
            res = json.loads(r.stdout)
        except ValueError:
            raise ProviderError((r.stderr or r.stdout).strip()[-300:] or "no answer from Rhino")
        if not res.get("ok"):
            raise ProviderError(str(res.get("error") or "Rhino refused")[-300:])
        return res.get("result")

    def menu(self, key):
        items = []
        for it in json.loads(self._py(key, 'result = sc.sticky["rb_menu"].export()')):
            path = it["label"].split(" \u203a ")
            items.append({"id": str(it["id"]), "label": path[-1], "path": path, "shortcut": it.get("shortcut", ""),
                          "checked": True if it.get("checked") else None})
        return items

    def activate(self, key, item_id):
        self._py(key, 'result = sc.sticky["rb_menu"].activate(%d)' % int(item_id))


class Revit:
    """A Revit on another machine, seen through a remote desktop window. Its ribbon is read and its buttons are posted with small
    C# scripts that `revit run` executes in the live session."""
    title = "Revit"
    max_age = 60            # seconds; an older copy is still shown at once and refreshed behind it
    REVIT = os.path.join(HOME, "bin/revit")

    def __init__(self):
        self.ports = {}     # key -> agent port the menu came from

    def match(self, win):
        for w in config().get("revit", []):
            if w.get("class") and not re.search(w["class"], win.get("class") or ""):
                continue
            m = re.search(w["title"], win.get("title") or "")
            if m:
                return m.expand(w["target"])
        return None

    def _run(self, key, port, code_args, timeout=20):
        argv = [self.REVIT, "--target", key] + (["--port", str(port)] if port else []) + ["run", "--timeout", str(timeout)] + code_args
        r = run(argv, timeout + 25)
        if r.returncode:
            raise ProviderError(r.stderr.strip()[-400:] or "revit exited with %d" % r.returncode)
        return r.stdout

    def _front_port(self, key, ports):
        """Several Revits on that machine: the one whose window is in front, else the first that answers."""
        code = ('[System.Runtime.InteropServices.DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();\n'
                '[System.Runtime.InteropServices.DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);\n'
                'uint p; GetWindowThreadProcessId(GetForegroundWindow(), out p);\n'
                'Console.WriteLine("FRONT:" + (p == System.Diagnostics.Process.GetCurrentProcess().Id));')
        answers = {}

        def ask(port):
            try:
                answers[port] = "FRONT:True" in self._run(key, port, ["-c", code], 8)
            except ProviderError:
                pass
        threads = [threading.Thread(target=ask, args=(p,)) for p in ports]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        if not answers:
            raise ProviderError("several Revit sessions, none of them answers")
        return next((p for p in ports if answers.get(p)), next(p for p in ports if p in answers))

    def menu(self, key):
        script = ["-f", os.path.join(HERE, "providers/revit_ribbon.cs")]
        port = None
        try:
            out = self._run(key, None, script)
        except ProviderError as e:
            m = re.search(r"several Revit sessions.*: ([\d, ]+)", str(e))
            if not m:
                raise
            port = self._front_port(key, [int(p) for p in m[1].split(",")])
            out = self._run(key, port, script)
        m = re.search(r"RIBBON:(\S+)", out)
        if not m:
            raise ProviderError("unexpected answer from Revit")
        items = []
        for line in gzip.decompress(base64.b64decode(m[1])).decode().splitlines():
            item_id, _, path = line.partition("\t")
            path = path.split("\x1f")
            items.append({"id": item_id, "label": path[-1], "path": path})
        self.ports[key] = port
        return items

    def activate(self, key, item_id):
        # a JSON string is a valid C# string literal
        code = ('var c = RevitCommandId.LookupCommandId(%s);\n'
                'if (c == null || !UIApp.CanPostCommand(c)) throw new Exception("this command is not available right now");\n'
                'UIApp.PostCommand(c);' % json.dumps(item_id))
        self._run(key, self.ports.get(key), ["-c", code])


PROVIDERS = [Rhino(), Revit()]


class Menus:
    """Cached menus. A copy older than the provider's max_age is served at once while a new one is fetched."""

    def __init__(self):
        self.mem = {}       # (provider title, key) -> (time, items)
        self.busy = {}      # same key -> lock, so two requests never fetch the same menu twice
        self.lock = threading.Lock()

    def _file(self, k):
        return os.path.join(CACHE, re.sub(r"[^\w.-]", "_", "%s-%s.json" % k))

    def fetch(self, prov, key, newer_than=0.0):
        k = (prov.title, key)
        with self.lock:
            lk = self.busy.setdefault(k, threading.Lock())
        with lk:
            if k in self.mem and self.mem[k][0] > newer_than > 0:
                return self.mem[k][1]
            t0 = time.time()
            items = prov.menu(key)
            log("%s %s: %d items in %.1f s" % (prov.title, key, len(items), time.time() - t0))
            self.mem[k] = (time.time(), items)
            if prov.max_age:
                os.makedirs(CACHE, exist_ok=True)
                tmp = self._file(k) + ".tmp"
                with open(tmp, "w") as f:
                    json.dump(items, f)
                os.replace(tmp, self._file(k))
            return items

    def get(self, prov, key):
        if not prov.max_age:
            return self.fetch(prov, key)
        k = (prov.title, key)
        if k not in self.mem:
            try:
                with open(self._file(k)) as f:
                    self.mem[k] = (0, json.load(f))
            except (OSError, ValueError):
                return self.fetch(prov, key, time.time())
        ts, items = self.mem[k]
        if time.time() - ts > prov.max_age:
            threading.Thread(target=self._refresh, args=(prov, key, time.time()), daemon=True).start()
        return items

    def _refresh(self, prov, key, asked):
        try:
            self.fetch(prov, key, asked)
        except Exception as e:
            log("%s %s: refresh failed: %s" % (prov.title, key, e))


MENUS = Menus()


def answer(req):
    for prov in PROVIDERS:
        key = prov.match(req["win"])
        if key is None:
            continue
        if req.get("cmd") == "menu":
            return {"title": prov.title, "items": MENUS.get(prov, key)}
        if req.get("cmd") == "activate":
            if not any(i["id"] == req["id"] for i in MENUS.get(prov, key)):
                return {"error": "this item is no longer in the menu"}
            prov.activate(key, req["id"])
            log("%s %s: ran %s" % (prov.title, key, req["id"]))
            return {"ok": True}
        return {"error": "unknown cmd"}
    return {"none": True}


def handle(conn):
    with conn:
        try:
            conn.settimeout(5)
            line = conn.makefile().readline()
            if not line:
                return
            try:
                resp = answer(json.loads(line))
            except Exception as e:
                log("request failed: %r" % (e,))
                resp = {"error": str(e) or repr(e)}
            conn.sendall((json.dumps(resp) + "\n").encode())
        except OSError as e:
            log("client gone: %r" % (e,))


def main():
    os.makedirs(os.path.dirname(SOCK), exist_ok=True)
    try:
        os.unlink(SOCK)
    except FileNotFoundError:
        pass
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(SOCK)
    os.chmod(SOCK, 0o600)
    srv.listen(8)
    log("listening on %s" % SOCK)
    while True:
        conn, _ = srv.accept()
        threading.Thread(target=handle, args=(conn,), daemon=True).start()


if __name__ == "__main__":
    main()
