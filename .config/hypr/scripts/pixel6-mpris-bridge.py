#!/usr/bin/env python3
"""
pixel6-mpris-bridge - registers org.mpris.MediaPlayer2.pixel6 on host3's
session bus and proxies MPRIS calls to the phone's PeerAgent Companion app
directly over WireGuard (http://10.10.0.5:8788, guarded by the X-Peer-Agent
header). peer-agent used to sit in front of this on the phone; it was retired
from the phone since it only held a perimeter the Companion app now carries
itself - see BridgeHttpServer.kt.

This is what makes playerctl (and the existing mod+ctrl+x/z keybinds, and the
ALT+CTRL+SHIFT+m zenity player picker, which already read/write
~/.config/playerctl-current) able to control playback on the phone: it just
needed a real MPRIS name on the bus to select.

No new dependency: dbus-python + PyGObject/GLib are both already installed.
"""
import json
import os
import threading
import time
import urllib.parse
import urllib.request
from urllib.error import URLError

import dbus
import dbus.mainloop.glib
import dbus.service
from gi.repository import GLib

BUS_NAME = os.environ.get("PIXEL6_BRIDGE_BUS", "org.mpris.MediaPlayer2.pixel6")
OBJECT_PATH = "/org/mpris/MediaPlayer2"
ROOT_IFACE = "org.mpris.MediaPlayer2"
PLAYER_IFACE = "org.mpris.MediaPlayer2.Player"
BRIDGE_IFACE = "local.Pixel6Bridge"  # non-MPRIS extras, see AdjustVolume

COMPANION_BASE = os.environ.get("PIXEL6_BRIDGE_URL", "http://10.10.0.5:8788")
POLL_INTERVAL_S = 4
HTTP_TIMEOUT_S = 3
VOLUME_ATTEMPTS = 3
STATE_SETTLE_S = 2.5  # the phone reports the old play state for ~1s after a command
VOLUME_BASE_MAX_AGE_S = 60  # oldest known level a relative step may build on

# Android package -> friendly name, for the Identity property (shown by the
# waybar widget). BridgeForegroundService.kt already reports the source
# app's package name in media-status's "package" field; unmapped packages
# fall back to their last dot-segment.
KNOWN_APPS = {
    "InfinityLoop1309.NewPipeEnhanced": "NewPipe",
    "org.videolan.vlc": "VLC",
    "com.google.android.youtube": "YouTube",
    "com.google.android.apps.youtube.music": "YT Music",
    "com.spotify.music": "Spotify",
    "com.google.android.apps.podcasts": "Podcasts",
}


# Cover art fetched from the Companion app's GET /art, one file per track (a
# fresh path each time so anything caching by URL never shows the last cover).
# Notification cards and the notifyd history keep pointing at these paths, so
# they live in the cache dir, pruned to the newest ART_KEEP.
ART_DIR = os.path.join(os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"), "pixel6-mpris")
ART_KEEP = 40

NOTIFY_BUS = "org.freedesktop.Notifications"
NOTIFY_PATH = "/org/freedesktop/Notifications"


def friendly_app_name(pkg):
    if not pkg:
        return "pixel6"
    if pkg in KNOWN_APPS:
        return KNOWN_APPS[pkg]
    return pkg.rsplit(".", 1)[-1]


def _request(method, path, params=None):
    """Hit the Companion app, return the raw response body (bytes) or None."""
    url = COMPANION_BASE + path
    if params:
        url += "?" + urllib.parse.urlencode(params)
    req = urllib.request.Request(
        url,
        method=method,
        headers={"X-Peer-Agent": "1"},
    )
    try:
        with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT_S) as resp:
            return resp.read()
    except (URLError, TimeoutError, OSError, ValueError):
        return None


def command(name, params=None):
    """POST /command/<name> on the Companion app. Reply body is unused."""
    return _request("POST", f"/command/{name}", params)


def fetch_art():
    """GET /art -> JPEG bytes, or None (no art / phone unreachable)."""
    body = _request("GET", "/art")
    return body if body else None


def fetch_status():
    """GET /status on the Companion app - already the bare status JSON."""
    body = _request("GET", "/status")
    if body is None:
        return None
    try:
        return json.loads(body)
    except ValueError:
        return None


class Pixel6Player(dbus.service.Object):
    def __init__(self, bus):
        super().__init__(bus, OBJECT_PATH)
        self._bus = bus
        self._art_key = None  # track key the cached cover below belongs to
        self._art_path = None
        self._art_seq = 0
        self._notified_ready = False  # False until the first fetch, so a restart doesn't notify
        self._status = None  # last-fetched status dict, or None if unreachable
        self._status_mono = None  # time.monotonic() at that fetch, for Position interpolation
        # Bumped by every local (optimistic) change; a /status reply requested
        # before the latest bump is stale and gets dropped.
        self._gen = 0
        self._state_mono = None  # when we last sent play/pause, see _state_settling
        self._polling = False
        # Last known/requested level and when, surviving a missed poll.
        self._volume = None
        self._volume_mono = 0.0
        # Newest level not yet picked up by the sender thread. Main loop writes
        # it, the thread takes it; guarded by _volume_cond.
        self._volume_cond = threading.Condition()
        self._volume_target = None
        self._volume_busy = False
        threading.Thread(target=self._volume_worker, daemon=True).start()

    # ------------------------------------------------------------------
    # org.freedesktop.DBus.Properties
    # ------------------------------------------------------------------

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ss", out_signature="v")
    def Get(self, interface, prop):
        return self.GetAll(interface)[prop]

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ssv")
    def Set(self, interface, prop, value):
        if interface == PLAYER_IFACE and prop == "Volume":
            self._set_volume(float(value))

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        if interface == ROOT_IFACE:
            s = self._status
            identity = friendly_app_name(s.get("package")) if s and s.get("active") else "pixel6"
            return {
                "CanQuit": False,
                "CanRaise": False,
                "HasTrackList": False,
                "Identity": identity,
                "SupportedUriSchemes": dbus.Array([], signature="s"),
                "SupportedMimeTypes": dbus.Array([], signature="s"),
            }
        if interface == PLAYER_IFACE:
            return self._player_props()
        return {}

    @dbus.service.signal(dbus.PROPERTIES_IFACE, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalidated):
        pass

    # ------------------------------------------------------------------
    # org.mpris.MediaPlayer2 (root)
    # ------------------------------------------------------------------

    @dbus.service.method(ROOT_IFACE)
    def Quit(self):
        pass

    @dbus.service.method(ROOT_IFACE)
    def Raise(self):
        pass

    # ------------------------------------------------------------------
    # org.mpris.MediaPlayer2.Player
    # ------------------------------------------------------------------

    def _player_props(self):
        s = self._status
        reachable = s is not None
        active = reachable and s.get("active")

        if not active:
            metadata = {"mpris:trackid": dbus.ObjectPath("/org/mpris/MediaPlayer2/TrackList/NoTrack")}
            playback_status = "Stopped"
        else:
            metadata = {
                "mpris:trackid": dbus.ObjectPath("/org/mpris/MediaPlayer2/pixel6/CurrentTrack"),
                "xesam:title": s.get("title") or "",
                "xesam:artist": dbus.Array([s.get("artist") or ""], signature="s"),
                "xesam:album": s.get("album") or "",
                "mpris:length": dbus.Int64(max(0, int(s.get("duration", 0))) * 1000),
            }
            if self._art_path and self._art_key == self._track_key(s):
                metadata["mpris:artUrl"] = "file://" + self._art_path
            playback_status = {
                "playing": "Playing",
                "paused": "Paused",
                "buffering": "Playing",
            }.get(s.get("state"), "Playing" if reachable else "Stopped")

        # Interpolate Position between polls (POLL_INTERVAL_S) instead of showing
        # the same stale number for up to 4s: local arithmetic, no extra phone
        # traffic/battery. Scaled by the on-device playback speed (statusJson's
        # "speed", e.g. NewPipe's speed control at 1.73x) - without this it
        # under-advances between polls then jumps to catch up at the next real
        # one, which is what "choppy" looked like in practice.
        rate = float(s.get("speed", 1.0)) if active else 1.0
        position_ms = max(0, int(s.get("position", 0))) if active else 0
        if active and playback_status == "Playing" and self._status_mono is not None:
            position_ms += (time.monotonic() - self._status_mono) * 1000 * rate
            length_ms = max(0, int(s.get("duration", 0)))
            if length_ms:
                position_ms = min(position_ms, length_ms)

        return {
            "PlaybackStatus": playback_status,
            "Metadata": dbus.Dictionary(metadata, signature="sv"),
            "Volume": dbus.Double(float(s.get("volume", 1.0)) if reachable else 1.0),
            "Rate": dbus.Double(rate),
            "Position": dbus.Int64(int(position_ms) * 1000),
            "CanGoNext": reachable,
            "CanGoPrevious": reachable,
            "CanPlay": reachable,
            "CanPause": reachable,
            "CanSeek": reachable,
            "CanControl": reachable,
        }

    @dbus.service.method(PLAYER_IFACE)
    def Next(self):
        command("next")
        # No refresh(force=True) here (or below): that was a second,
        # sequential WireGuard round trip after the action's own, blocking
        # this method that much longer for no real benefit - playerctl
        # doesn't wait on Next/Previous/Play/Pause/Stop's reply anyway (measured
        # live: these already return in ~50-130ms, under one single HTTP round
        # trip, so it's firing without waiting). Leave the cache as-is - the
        # next periodic poll_tick (<= POLL_INTERVAL_S) picks up the real new
        # track. Deliberately NOT clearing self._status here: that would make
        # _player_props() report "Stopped"/no-track in the meantime, a worse
        # flicker than just showing the stale track a little longer.
        pass

    @dbus.service.method(PLAYER_IFACE)
    def Previous(self):
        command("prev")

    def _send(self, name):
        """command() with one retry (a dozing phone often drops the first
        request), and a visible card if the phone still did not answer - a
        silently dropped pause looked like the keybind doing nothing."""
        ok = command(name) is not None or command(name) is not None
        if not ok:
            self._notify_text("Pixel 6 unreachable", "'%s' was not delivered" % name)
        return ok

    @dbus.service.method(PLAYER_IFACE)
    def Pause(self):
        if self._send("pause"):
            self._optimistic_state("paused")

    @dbus.service.method(PLAYER_IFACE)
    def Play(self):
        if self._send("play"):
            self._optimistic_state("playing")

    @dbus.service.method(PLAYER_IFACE)
    def PlayPause(self):
        # Decide from the phone's real state, not the cache (up to 4s stale, or
        # None/"Stopped" after a timeout - which used to turn a pause press
        # into a dropped "play"). If it can't be read, say so instead of guessing.
        # Right after our own play/pause the phone still reports the old state,
        # so a quick second press would repeat the command: trust ours then.
        if self._state_settling() and self._status is not None:
            if self._status.get("state") in ("playing", "buffering"):
                self.Pause()
            else:
                self.Play()
            return
        status = fetch_status() or fetch_status()
        if status is None:
            self._notify_text("Pixel 6 unreachable", "play/pause not sent")
            return
        self._status = status
        self._status_mono = time.monotonic()
        if status.get("state") in ("playing", "buffering"):
            self.Pause()
        else:
            self.Play()

    @dbus.service.method(PLAYER_IFACE)
    def Stop(self):
        command("pause")
        self._optimistic_state("paused")

    def _state_settling(self):
        return (self._state_mono is not None
                and time.monotonic() - self._state_mono < STATE_SETTLE_S)

    def _optimistic_state(self, state):
        # Cheap, no extra network call: flip the cached playback state so a
        # rapid double-tap of play/pause (or the widget reading Position
        # right after) sees the right thing immediately, same spirit as
        # _seek_to_ms/_set_volume. poll_tick corrects it for real shortly.
        self._gen += 1
        self._state_mono = time.monotonic()
        if self._status is not None:
            self._status = dict(self._status, state=state)
            self._status_mono = time.monotonic()
            self.PropertiesChanged(PLAYER_IFACE, self._player_props(), [])

    def _seek_to_ms(self, target_ms):
        props = self._player_props()
        length_us = props["Metadata"].get("mpris:length")
        length_ms = int(length_us) // 1000 if length_us else 0
        target_ms = max(0, int(target_ms))
        if length_ms:
            target_ms = min(target_ms, length_ms)
        command("seek-to", {"ms": target_ms})
        # Don't refresh(force=True) here: an immediate /status re-fetch
        # racingly reads the phone's PRE-seek position (confirmed live -
        # transportControls.seekTo() returns to the HTTP caller before the
        # underlying MediaSession's position actually catches up, worse over
        # a network-backed player like Spotify buffering to the new spot).
        # Broadcasting that stale value is what made the quickshell bar's
        # scrub-bar visibly snap back to the old position right after a
        # click. Patch the cached status optimistically instead - poll_tick
        # reconciles with the real device state on the next regular poll
        # (<= POLL_INTERVAL_S later), by which point it has settled.
        self._gen += 1
        if self._status is not None:
            self._status = dict(self._status, position=target_ms)
            self._status_mono = time.monotonic()
            self.PropertiesChanged(PLAYER_IFACE, self._player_props(), [])

    def _set_volume(self, target):
        # Never waits for the phone: record the level, let _volume_worker send
        # it. While a request is in flight newer levels replace the queued one,
        # so a burst of presses costs a couple of requests, not one each.
        target = max(0.0, min(1.0, target))
        self._gen += 1
        self._show_volume(target)
        with self._volume_cond:
            self._volume_target = target
            self._volume_cond.notify()
        return target

    def _show_volume(self, level):
        self._volume = level
        self._volume_mono = time.monotonic()
        if self._status is not None:
            # Only the level: "position" still belongs to _status_mono.
            self._status = dict(self._status, volume=level)
            self.PropertiesChanged(PLAYER_IFACE, {"Volume": dbus.Double(level)}, [])

    @dbus.service.method(BRIDGE_IFACE, in_signature="d", out_signature="d")
    def AdjustVolume(self, delta):
        """Relative volume step, returns the new level (-1 if none is known).

        `playerctl volume 0.05+` is a Get then a Set of an absolute level, so
        over a slow link several presses read the same old level and collapsed
        into one step. Here read + write happen in one call, so none are lost."""
        if self._volume is None or (
                self._status is None
                and time.monotonic() - self._volume_mono > VOLUME_BASE_MAX_AGE_S):
            self._notify_text("Pixel 6 unreachable", "volume not changed")
            return -1.0
        return self._set_volume(self._volume + float(delta))

    def _volume_worker(self):
        """Thread: send the newest requested level. No D-Bus or player state
        here - results go back to the main loop through GLib.idle_add."""
        while True:
            with self._volume_cond:
                while self._volume_target is None:
                    self._volume_cond.wait()
                target, self._volume_target = self._volume_target, None
                self._volume_busy = True
            # volume-set is absolute, so repeating it after a lost reply is safe.
            ok = False
            for _ in range(VOLUME_ATTEMPTS):
                ok = command("volume-set", {"ratio": "%.4f" % target}) is not None
                if ok or self._volume_target is not None:
                    break
            with self._volume_cond:
                self._volume_busy = False
                superseded = self._volume_target is not None
            if superseded:
                continue
            if ok:
                # Pick up the device's rounded step.
                GLib.idle_add(self.poll_now)
            else:
                GLib.idle_add(self._notify_text, "Pixel 6 unreachable", "volume not changed")

    @dbus.service.method(PLAYER_IFACE, in_signature="x")
    def Seek(self, offset):
        # /command/seek-to (BridgeHttpServer -> BridgeForegroundService.seekTo)
        # carries an absolute ms position, validated digits-only in the app.
        # Compute the absolute target from the last-known interpolated Position
        # plus this relative offset (both microseconds) so an arbitrary-
        # magnitude Seek (e.g. the quickshell bar's scrub-bar drag) actually
        # lands where it was dropped, instead of a flat 5s nudge.
        current_us = int(self._player_props()["Position"])
        self._seek_to_ms((current_us + int(offset)) // 1000)

    @dbus.service.method(PLAYER_IFACE, in_signature="ox")
    def SetPosition(self, track_id, position):
        self._seek_to_ms(int(position) // 1000)

    @dbus.service.method(PLAYER_IFACE, in_signature="s")
    def OpenUri(self, uri):
        pass

    # ------------------------------------------------------------------
    # polling
    # ------------------------------------------------------------------

    @staticmethod
    def _track_key(status):
        """(title, artist, album) of the current track, None if nothing is playing."""
        if not status or not status.get("active"):
            return None
        return (status.get("title") or "", status.get("artist") or "", status.get("album") or "")

    def _update_art(self, status, fetch=fetch_art):
        """Fetch + cache the cover once per track (retrying on later polls while the
        phone says it has art but we don't yet). Returns True if the cover changed."""
        key = self._track_key(status)
        if key is None:
            return False
        if key != self._art_key:
            self._art_key, self._art_path = key, None
        if self._art_path or not status.get("art"):
            return False
        data = fetch()
        if not data:
            return False
        try:
            os.makedirs(ART_DIR, exist_ok=True)
            self._art_seq += 1
            path = os.path.join(ART_DIR, "%d-%d.jpg" % (int(time.time()), self._art_seq))
            with open(path, "wb") as f:
                f.write(data)
            olds = sorted(os.listdir(ART_DIR))[:-ART_KEEP]
            for name in olds:
                os.unlink(os.path.join(ART_DIR, name))
        except OSError:
            return False
        self._art_path = path
        return True

    def _notify_text(self, summary, body):
        try:
            self._bus.call_async(
                NOTIFY_BUS, NOTIFY_PATH, NOTIFY_BUS, "Notify", "susssasa{sv}i",
                ("pixel6", dbus.UInt32(0), "dialog-warning", summary, body,
                 dbus.Array([], signature="s"),
                 dbus.Dictionary({"urgency": dbus.Byte(1)}, signature="sv"),
                 dbus.Int32(4000)),
                lambda *_: None, lambda *_: None)
        except dbus.DBusException:
            pass

    def _notify_track(self, status):
        """Same card mpDris2 posts for mpd (app, 'by artist', normal-low urgency, no
        replaces_id so each track gets its own history entry), for the phone. The
        icon is the track's cover when the phone has one, else mpDris2's 'sound'."""
        title = status.get("title") or "Unknown Title"
        body = "by %s" % (status.get("artist") or "Unknown Artist")
        icon = self._art_path or "sound"
        if status.get("state") == "paused":
            body += " (Paused)"
        try:
            self._bus.call_async(
                NOTIFY_BUS, NOTIFY_PATH, NOTIFY_BUS, "Notify", "susssasa{sv}i",
                (friendly_app_name(status.get("package")), dbus.UInt32(0), icon, title, body,
                 dbus.Array([], signature="s"),
                 dbus.Dictionary({"urgency": dbus.Byte(0)}, signature="sv"),
                 dbus.Int32(-1)),
                lambda *_: None, lambda *_: None)
        except dbus.DBusException:
            pass

    def refresh(self, force=False):
        """Blocking fetch + apply; only for startup."""
        return self._apply_status(fetch_status(), force=force)

    def _apply_status(self, new_status, art=None, force=False):
        changed = new_status != self._status
        # Notify on a track change, like mpDris2 does for mpd. Skipped on the very
        # first fetch (bridge restart) and when the phone is unreachable/inactive.
        new_key = self._track_key(new_status)
        is_new_track = new_key and new_key != self._track_key(self._status)
        art_changed = self._update_art(new_status, fetch_art if art is None else (lambda: art))
        if self._notified_ready and is_new_track:
            self._notify_track(new_status)
        changed = changed or art_changed
        self._notified_ready = True
        self._status = new_status
        self._status_mono = time.monotonic()
        if new_status and "volume" in new_status:
            self._volume = float(new_status["volume"])
            self._volume_mono = self._status_mono
        if changed or force:
            self.PropertiesChanged(PLAYER_IFACE, self._player_props(), [])
        return changed

    def poll_now(self):
        """Fetch /status off the main loop, so a slow link never holds up
        D-Bus calls (keypresses, the bar) for the length of a round trip."""
        if not self._polling:
            self._polling = True
            threading.Thread(
                target=self._poll_worker,
                args=(self._gen, self._art_key if self._art_path else None),
                daemon=True).start()
        return False  # one-shot when used as an idle callback

    def _poll_worker(self, gen, have_art_key):
        status = art = None
        try:
            status = fetch_status()
            key = self._track_key(status)
            if key is not None and key != have_art_key and status.get("art"):
                art = fetch_art()
        finally:
            GLib.idle_add(self._poll_done, gen, status, art)

    def _poll_done(self, gen, status, art):
        self._polling = False
        with self._volume_cond:
            volume_pending = self._volume_busy or self._volume_target is not None
        # Asked before the latest keypress: would undo it. The next poll settles it.
        # Likewise a reply that still has the play state from before our command.
        stale_state = (self._state_settling() and status is not None and self._status is not None
                       and status.get("state") != self._status.get("state"))
        if gen == self._gen and not volume_pending and not stale_state:
            self._apply_status(status, art or b"")
        return False

    def poll_tick(self):
        self.poll_now()
        return True  # keep the GLib timeout running


def main():
    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName(BUS_NAME, bus)
    player = Pixel6Player(bus)
    player.refresh(force=True)
    GLib.timeout_add_seconds(POLL_INTERVAL_S, player.poll_tick)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
