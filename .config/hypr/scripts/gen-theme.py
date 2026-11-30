#!/usr/bin/env python3
"""Generates a Material You dark scheme, either seeded from this desktop's
existing cyan/green accent (the PRIMARY_SEED/SECONDARY_SEED pair,
the default) or extracted from a wallpaper image via --image PATH.

Uses python-materialyoucolor (the same real HCT/tonal-palette algorithm
caelestia-shell used) directly, without the shell around it.

Usage:
  gen-theme.py                    # seed from the cyan/green accent
  gen-theme.py --image PATH       # extract primary+secondary from an image

Writes/applies (2026-08-28, expanded past just GTK/KDE -- see conversation
2026-08-28 for the GTK root-cause writeup):
  - ~/.local/state/quickshell/scheme.json      -- read by Theme.qml (FileView)
  - ~/.config/gtk-3.0/gtk.css, gtk-4.0/gtk.css -- a full libadwaita-style
    `@define-color` block (accent_color, window_bg_color, headerbar_bg_color,
    card_bg_color, ...). The active GTK theme is `adw-gtk3-dark` (installed
    via extra/adw-gtk-theme), which -- like libadwaita itself -- reads these
    named colors straight out of gtk.css for BOTH GTK3 and GTK4, so this one
    block themes every GTK app. No `@import`, no colors.css: the previous
    `*_breeze` + Infinity-GTK approach only worked while Infinity-GTK was the
    active theme, and it wasn't -- gsettings/dconf `org.gnome.desktop.interface
    gtk-theme` (the value GTK actually honours on Wayland, above settings.ini
    and xsettingsd) pointed at a NON-INSTALLED `adw-gtk3-dark`, so every GTK
    app fell back to bare Adwaita = white (2026-08-28). This script now also
    enforces that gsettings key each run so it can't drift again.
  - kdeglobals [Colors:*] -- the COMPLETE Breeze key set (every section,
    every Foreground*/Decoration* key), plus [WM] and [ColorEffects:*].
    This is what KColorScheme actually reads at runtime. Missing keys fall
    back to compiled-in Breeze defaults, so a partial scheme renders as an
    incoherent mix (learned the hard way once Kvantum stopped masking it,
    2026-08-29). A KGlobalSettings D-Bus signal forces running apps to
    re-read it.
  - ~/.local/share/color-schemes/MaterialYou.colors -- the same palette as
    a named scheme file, for the System Settings KCM and plasma-apply-
    colorscheme's initial switch (which no-ops once MaterialYou is already
    the current scheme -- it will NOT re-copy changed colours).
  - Hyprland window border colors, live via `hyprctl keyword` (NOT written
    into appearance.lua -- reverts to that file's static default on the
    next full Hyprland restart until wallpaper-watch.sh's next theme regen
    reapplies it; editing the live Lua config file itself was judged too
    risky to do unattended).
  - ~/.config/alacritty/colors.toml -- just the [colors.primary/normal/bright]
    tables, imported by alacritty.toml via `[general] import` (alacritty.yml
    is untouched dead weight -- alacritty only reads the .toml).
  - ~/.config/rofi/materialyou.rasi, auto-@import-ed from config.rasi.
  - ~/.config/nsxiv/xresources -- the `Nsxiv.*` X resources, `xrdb -merge`d
    into the running XWayland server (nsxiv is an X11 app); also merged once
    at login by hyprland.lua.
  - ~/.local/state/quickshell/hyprlock-colors.conf -- hyprlang $lock_* variables
    `source`d by ~/.config/hypr/hyprlock.conf (screen-lock palette + wallpaper).
  - ~/.config/mpv/theme.conf -- osd-color (on-screen text) set to the accent,
    `include`d by mpv.conf. Read at mpv startup only; running players keep
    the colour they started with.
"""
import colorsys
import argparse
import configparser
import io
import json
import os
import subprocess
import sys
import types
from pathlib import Path

# python-materialyoucolor 3.0.2-1 (AUR) ships a theme_utils.py that imports
# `materialyoucolor.utils.string_utils.hex_from_argb`, but that module
# doesn't exist in this version -- the function lives in color_utils.py
# instead. Shimming it in sys.modules rather than patching the installed
# package.
if "materialyoucolor.utils.string_utils" not in sys.modules:
    from materialyoucolor.utils import color_utils as _color_utils

    _shim = types.ModuleType("materialyoucolor.utils.string_utils")
    _shim.hex_from_argb = _color_utils.hex_from_argb
    sys.modules["materialyoucolor.utils.string_utils"] = _shim

from materialyoucolor.hct.hct import Hct
from materialyoucolor.utils.theme_utils import CustomColor, theme_from_source_color
from materialyoucolor.score.score import Score, ScoreOptions
from materialyoucolor.quantize import QuantizeCelebi

PRIMARY_SEED = "#33ccff"   # appearance.lua active_border color / scheme primary seed
SECONDARY_SEED = "#00ff99"  # scheme secondary seed

STATE_DIR = Path.home() / ".local/state/quickshell"
GTK3_DIR = Path.home() / ".config/gtk-3.0"
GTK4_DIR = Path.home() / ".config/gtk-4.0"
KDEGLOBALS = Path.home() / ".config/kdeglobals"
QT6CT_DIR = Path.home() / ".config" / "qt6ct"
COLOR_SCHEME_NAME = "MaterialYou"
COLOR_SCHEME_FILE = Path.home() / f".local/share/color-schemes/{COLOR_SCHEME_NAME}.colors"
ALACRITTY_COLORS = Path.home() / ".config/alacritty/colors.toml"
ROFI_DIR = Path.home() / ".config/rofi"
ROFI_THEME = ROFI_DIR / "materialyou.rasi"
ROFI_CONFIG = ROFI_DIR / "config.rasi"
TMUX_THEME = Path.home() / ".config/tmux/theme.conf"
NSXIV_XRESOURCES = Path.home() / ".config/nsxiv/xresources"
MPV_THEME = Path.home() / ".config/mpv/theme.conf"
SDDM_THEME_DIR = Path("/usr/share/sddm/themes/material-you")
HYPR_BORDER_COLORS = STATE_DIR / "hyprland-border-colors.lua"
HYPRLOCK_COLORS = STATE_DIR / "hyprlock-colors.conf"


def atomic_write(path: Path, content: str) -> None:
    """Write-to-temp-then-rename, not a direct write_text(). This script is
    invoked repeatedly and automatically -- every wallpaper-rotate.sh cycle
    (every 15 min) and every manual wallpaper switch, both live -- and a
    direct write_text() truncates the target file before writing the new
    content, leaving a window where any app reading it (e.g. an app
    launching right then) gets a half-written, invalid file. rename() is
    atomic on the same filesystem, so readers only ever see the fully-old
    or fully-new content, never a partial write. Suspected as the real
    cause of intermittent "still white" GTK app reports that a fresh
    relaunch, tested a moment later, could never reproduce (2026-08-28)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(content)
    os.replace(tmp, path)


def hex_to_argb(hex_color: str) -> int:
    h = hex_color.lstrip("#")
    r, g, b = int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)
    return 0xFF000000 | (r << 16) | (g << 8) | b


def argb_to_hex(argb: int) -> str:
    return f"#{argb & 0xFFFFFF:06x}"


def argb_to_rgb_tuple(argb: int) -> tuple[int, int, int]:
    return ((argb >> 16) & 0xFF, (argb >> 8) & 0xFF, argb & 0xFF)


def max_chroma_hex(hue: float) -> str:
    """Searches tones for whichever actually maximizes achieved chroma at
    this hue. A single fixed tone was never going to work for every hue
    (2026-08-28 x3, x4): HCT/CAM16's max-chroma tone varies a lot by hue --
    verified directly by sweeping tone 20-88 at a deliberately out-of-
    gamut chroma request (200) and reading back Hct's actual *clamped*
    chroma: vivid magenta (hue 0) peaks near tone 54 (chroma ~101), vivid
    yellow-orange (hue 60) peaks near tone 70 (chroma ~64), vivid green
    (hue 120) near tone 88 (chroma ~77). A fixed tone=55 undershot green/
    yellow badly (muddy olive) while only coincidentally working for
    magenta/blue -- this is why "just raise chroma" alone never helped
    (chroma 90/120/150/200 all clamp to the identical color at a given
    tone; tone is the only real lever once you're past the gamut edge)."""
    best_chroma = -1.0
    best_hex = "#000000"
    for tone in range(20, 90, 2):
        h = Hct.from_hct(hue, 200, tone)
        if h.chroma > best_chroma:
            best_chroma = h.chroma
            best_hex = argb_to_hex(h.to_int())
    return best_hex


def vivid_hex(hex_color: str, hue_offset: float = 0) -> str:
    """The color's own hue (or +hue_offset degrees around the wheel, for a
    complementary variant), pushed to its own true maximum saturation via
    max_chroma_hex."""
    hue = (Hct.from_int(hex_to_argb(hex_color)).hue + hue_offset) % 360
    return max_chroma_hex(hue)


def soft_accent_hex(hex_color: str, hue_offset: float = 0, chroma: float = 35, tone: float = 75) -> str:
    """A deliberately gentle accent -- FIXED, moderate chroma/tone, not a
    search for peak saturation. vivid_hex's chroma_target-cap approach
    (tried first) didn't actually work for this: capping the search still
    picks whichever tone reaches that chroma *fastest* sweeping from
    tone=20 up, which can still land on a fairly dark, punchy color for
    some hues -- capping chroma isn't the same as choosing a calm one.
    Direct fixed chroma/tone is simpler and actually predictable. Used for
    tmux's active-window highlight, which is glanced at constantly (unlike
    a window border, seen only momentarily) and read as "too strong" at
    full saturation (2026-08-28 x6)."""
    hue = (Hct.from_int(hex_to_argb(hex_color)).hue + hue_offset) % 360
    return argb_to_hex(Hct.from_hct(hue, chroma, tone).to_int())


def seeds_from_image(path: Path) -> tuple[int, int]:
    """primary (-> background/UI) and secondary are Score.score's usual
    population-ranked dominant colors."""
    from PIL import Image

    img = Image.open(path).convert("RGBA")
    img.thumbnail((128, 128))  # quantizing the full-res image is needless work
    pixels = list(img.getdata())  # [(r, g, b, a), ...] -- QuantizeCelebi wants per-pixel sequences, not flat ARGB ints
    quantized = QuantizeCelebi(pixels, 128)  # {argb: pixel_count}, up to 128 clusters

    ranked = Score.score(quantized, ScoreOptions(desired=2))
    primary = ranked[0]
    secondary = ranked[1] if len(ranked) > 1 else primary

    return primary, secondary


def build_scheme(primary_argb: int, secondary_argb: int) -> dict:
    theme = theme_from_source_color(
        primary_argb,
        custom_colors=[CustomColor(secondary_argb, "accentSecondary", blend=True)],
    )
    scheme = theme.schemes["dark"]
    secondary_group = theme.custom_colors[0].dark  # harmonized green, dark-scheme tones

    # 8 evenly-spaced hues off the primary seed's own HCT hue, fixed
    # chroma/tone so they all read as "vivid, on a dark background" --
    # used to color distinguishable series (CPU cores, network interfaces,
    # disk devices), not for the base UI palette above.
    primary_hue = Hct.from_int(scheme.primary).hue
    series_palette = [
        argb_to_hex(Hct.from_hct((primary_hue + i * 45) % 360, 60, 72).to_int())
        for i in range(8)
    ]

    # Intensity / "temperature" ramp: 5 stops from calm (a low metric value)
    # to hot (a pegged one). Chroma rises monotonically and the hue rotates
    # from the theme's own primary toward amber then red-orange, so a
    # maxed-out CPU/temp/net reads as "hot" regardless of the base palette
    # hue. Consumed by the quickshell bar (Theme.rampColor) to colour metric
    # values and single-series graphs by magnitude.
    def _lerp_hue(a: float, b: float, t: float) -> float:
        d = ((b - a + 180) % 360) - 180
        return (a + d * t) % 360

    warm, hot = 50.0, 25.0
    intensity_ramp = [
        argb_to_hex(Hct.from_hct(primary_hue, 12, 75).to_int()),
        argb_to_hex(Hct.from_hct(_lerp_hue(primary_hue, warm, 0.30), 34, 74).to_int()),
        argb_to_hex(Hct.from_hct(_lerp_hue(primary_hue, warm, 0.60), 55, 72).to_int()),
        argb_to_hex(Hct.from_hct(_lerp_hue(primary_hue, hot, 0.85), 74, 66).to_int()),
        argb_to_hex(Hct.from_hct(hot, 92, 60).to_int()),
    ]

    return {
        "background": argb_to_hex(scheme.background),
        "surface": argb_to_hex(scheme.surface),
        "surfaceContainer": argb_to_hex(scheme.surface_variant),
        "onBackground": argb_to_hex(scheme.on_background),
        "onSurface": argb_to_hex(scheme.on_surface),
        "onSurfaceVariant": argb_to_hex(scheme.on_surface_variant),
        "outline": argb_to_hex(scheme.outline),
        "outlineVariant": argb_to_hex(scheme.outline_variant),
        "primary": argb_to_hex(scheme.primary),
        "onPrimary": argb_to_hex(scheme.on_primary),
        "primaryContainer": argb_to_hex(scheme.primary_container),
        "secondary": argb_to_hex(secondary_group.color),
        "onSecondary": argb_to_hex(secondary_group.on_color),
        "error": argb_to_hex(scheme.error),
        "seriesPalette": series_palette,
        "intensityRamp": intensity_ramp,
    }


def write_scheme_json(out: dict) -> None:
    atomic_write(STATE_DIR / "scheme.json", json.dumps(out, indent=2) + "\n")
    print(f"wrote {STATE_DIR / 'scheme.json'}")


# --- GTK -----------------------------------------------------------------

GTK_THEME_NAME = "adw-gtk3-dark"


GTK_CSS_STATIC = """/* Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.
 * Static shim: the actual colors live in colors.css, imported here. That
 * indirection is deliberate -- `colorreload-gtk-module` (loaded by every
 * GTK3 app via gtk-modules in settings.ini) puts a GFileMonitor on
 * ~/.config/gtk-3.0/colors.css specifically and live-reloads it into every
 * running GTK3 app the instant its mtime changes. Rewriting gtk.css itself
 * would not trigger that. */
@import "colors.css";
"""


def gtk_colors_css(out: dict) -> str:
    """The libadwaita-style `@define-color` block -- the whole GTK recolor.
    adw-gtk3(-dark), the active theme, reads these names for both GTK3 and
    GTK4, and libadwaita reads them directly for GTK4 apps that ignore the
    theme. Lives in colors.css (not gtk.css) so colorreload-gtk-module's
    file monitor picks up every change live -- see GTK_CSS_STATIC.

    `shade`/`backdrop` colors are left as literal rgba() -- they're
    semi-transparent black overlays in every libadwaita palette regardless
    of hue, nothing to recolor."""
    destructive_fg = contrasting_text_hex(out["error"])
    return f"""/* Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.
 * libadwaita-style named colors, consumed by adw-gtk3-dark (from
 * extra/adw-gtk-theme) for GTK3 AND GTK4, and by libadwaita directly.
 * Imported by gtk.css; watched live by colorreload-gtk-module for GTK3. */
@define-color accent_color {out['primary']};
@define-color accent_bg_color {out['primary']};
@define-color accent_fg_color {out['onPrimary']};
@define-color destructive_color {out['error']};
@define-color destructive_bg_color {out['error']};
@define-color destructive_fg_color {destructive_fg};
@define-color error_color {out['error']};
@define-color error_bg_color {out['error']};
@define-color error_fg_color {destructive_fg};

@define-color window_bg_color {out['background']};
@define-color window_fg_color {out['onBackground']};
@define-color view_bg_color {out['surface']};
@define-color view_fg_color {out['onSurface']};

@define-color headerbar_bg_color {out['surfaceContainer']};
@define-color headerbar_fg_color {out['onSurface']};
@define-color headerbar_border_color {out['onSurface']};
@define-color headerbar_backdrop_color {out['background']};
@define-color headerbar_shade_color rgba(0, 0, 0, 0.36);

@define-color card_bg_color {out['surfaceContainer']};
@define-color card_fg_color {out['onSurface']};
@define-color card_shade_color rgba(0, 0, 0, 0.36);

@define-color dialog_bg_color {out['surfaceContainer']};
@define-color dialog_fg_color {out['onSurface']};
@define-color popover_bg_color {out['surfaceContainer']};
@define-color popover_fg_color {out['onSurface']};

@define-color sidebar_bg_color {out['background']};
@define-color sidebar_fg_color {out['onBackground']};
@define-color sidebar_backdrop_color {out['background']};
@define-color sidebar_shade_color rgba(0, 0, 0, 0.36);
"""


def enforce_gtk_settings() -> None:
    """gsettings/dconf `org.gnome.desktop.interface gtk-theme` is the value
    GTK honours on Wayland (above settings.ini and xsettingsd). It had
    drifted to a non-installed `adw-gtk3-dark` once already, whitening every
    GTK app -- pin it (and the dark preference) here every run. Best-effort:
    silently skipped if gsettings/the schema isn't present."""
    for key, val in (
        ("gtk-theme", GTK_THEME_NAME),
        ("color-scheme", "prefer-dark"),
    ):
        try:
            subprocess.run(
                ["gsettings", "set", "org.gnome.desktop.interface", key, val],
                capture_output=True, text=True, timeout=5,
            )
        except (subprocess.SubprocessError, OSError):
            pass


def theme_gtk(out: dict) -> None:
    colors_css = gtk_colors_css(out)
    for d in (GTK3_DIR, GTK4_DIR):
        atomic_write(d / "gtk.css", GTK_CSS_STATIC)
        # colors.css last: for GTK3 this write is the event colorreload-gtk-
        # module's file monitor fires on, so gtk.css's @import must already
        # be in place when it re-reads.
        atomic_write(d / "colors.css", colors_css)
    enforce_gtk_settings()
    print(f"wrote {GTK3_DIR} and {GTK4_DIR} {{gtk,colors}}.css, pinned gtk-theme={GTK_THEME_NAME}")


# --- KDE / Dolphin ---------------------------------------------------------

def rgb(hexcolor: str) -> str:
    r, g, b = argb_to_rgb_tuple(hex_to_argb(hexcolor))
    return f"{r},{g},{b}"


def _mix(hex_a: str, hex_b: str, t: float) -> str:
    a = argb_to_rgb_tuple(hex_to_argb(hex_a))
    b = argb_to_rgb_tuple(hex_to_argb(hex_b))
    return "#" + "".join(f"{round(a[i] + (b[i] - a[i]) * t):02x}" for i in range(3))


def color_sections(out: dict) -> dict:
    """A COMPLETE Breeze-compatible [Colors:*] set -- every section
    (View/Window/Button/Selection/Tooltip/Complementary/Header +
    Header][Inactive) and every key Breeze reads (Background{Normal,
    Alternate}, Foreground{Normal,Inactive,Active,Link,Visited,Negative,
    Neutral,Positive}, Decoration{Focus,Hover}).

    This has to be exhaustive: once Kvantum was dropped (2026-08-29) Breeze
    actually *reads* the scheme, and KColorScheme fills any missing key from
    its compiled-in Breeze defaults -- a sparse scheme (what this used to
    emit) came out as an incoherent mix of Material You greys and stock
    Breeze blue/purple ("colors dont look coherent at all"). The operative
    copy is kdeglobals's own [Colors:*] (written by patch_kdeglobals_inline);
    the named .colors file is only for the System Settings KCM and for
    plasma-apply-colorscheme's initial switch.

    Elevation (View darkest -> Button lightest) is interpolated between the
    scheme background and surfaceContainer; semantic fg colours are fixed
    HCT hues so negative/neutral/positive always read as red/amber/green
    regardless of the wallpaper's own hue."""
    bg = out["background"]
    sc = out["surfaceContainer"]
    view_bg = bg
    # No zebra striping in list views (Dolphin etc.) -- BackgroundAlternate
    # == BackgroundNormal. Matches the old Kvantum/darknord look; the Breeze
    # default stripe read as too strong on warm wallpapers where background
    # and surfaceContainer are further apart (2026-08-29).
    view_alt = view_bg
    window_bg = _mix(bg, sc, 0.20)
    window_alt = _mix(bg, sc, 0.34)
    button_bg = _mix(bg, sc, 0.30)
    button_alt = _mix(bg, sc, 0.46)
    tooltip_bg = _mix(bg, sc, 0.26)

    fg = out["onSurface"]
    fg_dim = _mix(out["onSurfaceVariant"], bg, 0.30)
    neutral = argb_to_hex(Hct.from_hct(75, 70, 72).to_int())   # amber
    positive = argb_to_hex(Hct.from_hct(145, 45, 74).to_int())  # green

    common_fg = {
        "ForegroundNormal": rgb(fg),
        "ForegroundInactive": rgb(fg_dim),
        "ForegroundActive": rgb(out["primary"]),
        "ForegroundLink": rgb(out["primary"]),
        "ForegroundVisited": rgb(out["secondary"]),
        "ForegroundNegative": rgb(out["error"]),
        "ForegroundNeutral": rgb(neutral),
        "ForegroundPositive": rgb(positive),
        "DecorationFocus": rgb(out["primary"]),
        "DecorationHover": rgb(out["primary"]),
    }

    def sec(bgn: str, bga: str) -> dict:
        return {"BackgroundNormal": rgb(bgn), "BackgroundAlternate": rgb(bga), **common_fg}

    on_primary = out["onPrimary"]
    selection = {
        "BackgroundNormal": rgb(out["primary"]),
        "BackgroundAlternate": rgb(out["primaryContainer"]),
        "ForegroundNormal": rgb(on_primary),
        "ForegroundInactive": rgb(_mix(on_primary, out["primary"], 0.35)),
        "ForegroundActive": rgb(on_primary),
        "ForegroundLink": rgb(on_primary),
        "ForegroundVisited": rgb(on_primary),
        "ForegroundNegative": rgb(on_primary),
        "ForegroundNeutral": rgb(on_primary),
        "ForegroundPositive": rgb(on_primary),
        "DecorationFocus": rgb(out["primary"]),
        "DecorationHover": rgb(out["primary"]),
    }

    return {
        "Colors:View": sec(view_bg, view_alt),
        "Colors:Window": sec(window_bg, window_alt),
        "Colors:Button": sec(button_bg, button_alt),
        "Colors:Tooltip": sec(tooltip_bg, window_alt),
        "Colors:Complementary": sec(window_bg, window_alt),
        "Colors:Header": sec(window_bg, view_bg),
        "Colors:Header][Inactive": sec(view_bg, window_bg),
        "Colors:Selection": selection,
    }


# Effect params (not hues) -- lifted verbatim from Breeze Dark; the
# disabled/inactive dimming maths is hue-independent.
COLOR_EFFECTS = {
    "ColorEffects:Disabled": {
        "Color": "56,56,56", "ColorAmount": "0", "ColorEffect": "0",
        "ContrastAmount": "0.65", "ContrastEffect": "1",
        "IntensityAmount": "0.1", "IntensityEffect": "2",
    },
    "ColorEffects:Inactive": {
        "ChangeSelectionColor": "true", "Color": "112,111,110",
        "ColorAmount": "0.025", "ColorEffect": "2", "ContrastAmount": "0.1",
        "ContrastEffect": "2", "Enable": "false", "IntensityAmount": "0",
        "IntensityEffect": "0",
    },
}


def wm_section(out: dict) -> dict:
    bg = out["background"]
    sc = out["surfaceContainer"]
    return {
        "activeBackground": rgb(_mix(bg, sc, 0.20)),
        "activeBlend": rgb(out["onSurface"]),
        "activeForeground": rgb(out["onSurface"]),
        "inactiveBackground": rgb(bg),
        "inactiveBlend": rgb(_mix(out["onSurfaceVariant"], bg, 0.30)),
        "inactiveForeground": rgb(_mix(out["onSurfaceVariant"], bg, 0.30)),
    }


def write_color_scheme_file(out: dict) -> None:
    """A proper named KDE color scheme -- Dolphin/other KDE apps resolve
    their actual palette from kdeglobals's `[KDE] ColorScheme=<name>`
    pointing at a file exactly like this one under
    ~/.local/share/color-schemes/, NOT from kdeglobals's own inline
    [Colors:*] sections (those are only a fallback used when no named
    scheme is configured at all -- confirmed this system has
    `ColorScheme=Breeze` set, which is why patching kdeglobals in place
    alone never visibly changed Dolphin)."""
    cp = configparser.ConfigParser(strict=False, interpolation=None)
    cp.optionxform = str
    cp.add_section("General")
    cp.set("General", "Name", COLOR_SCHEME_NAME)
    cp.set("General", "ColorScheme", COLOR_SCHEME_NAME)
    cp.set("General", "shadeSortColumn", "true")
    cp.add_section("KDE")
    cp.set("KDE", "contrast", "4")
    all_sections = {
        **color_sections(out),
        "WM": wm_section(out),
        **COLOR_EFFECTS,
    }
    for section, keys in all_sections.items():
        cp.add_section(section)
        for k, v in keys.items():
            cp.set(section, k, v)
    buf = io.StringIO()
    cp.write(buf, space_around_delimiters=False)
    atomic_write(COLOR_SCHEME_FILE, buf.getvalue())


def patch_kdeglobals_inline(out: dict) -> None:
    """Fallback for anything that reads kdeglobals's own [Colors:*]
    sections directly instead of following [KDE] ColorScheme=. Every other
    section (fonts, icons, KDE internals, the ColorScheme pointer itself)
    is preserved untouched.

    Also sets [General] AccentColor -- Plasma 6's newer accent-color
    feature takes priority over a named scheme's own Colors:Selection for
    widget accents (confirmed: this system's /etc/xdg/kdeglobals ships a
    distro-default AccentColor=146,110,228, and since the user's own
    kdeglobals never had that key at all, `kreadconfig6` was falling
    through to that system default -- which is why Dolphin kept showing
    "old" purple-ish selection/accent colors no matter what
    MaterialYou.colors said, 2026-08-28).

    Pins widgetStyle=Breeze too. The Qt widget style used to be
    `kvantum-dark` (the `darknord-kvantum` Kvantum theme). Kvantum themes
    hardcode their whole palette -- `[GeneralColors]` in the .kvconfig plus
    colours baked into the theme SVG -- and override the KDE colour scheme
    wholesale, so plasma-apply-colorscheme had no visible effect on Dolphin
    or any other Qt/KDE app. Breeze reads the colour scheme natively and
    picks up plasma-apply-colorscheme live. Kvantum was uninstalled
    2026-08-29; the darknord theme files are preserved in git history at
    commit 02abf2c (`git show 02abf2c -- .config/Kvantum/`) if ever needed."""
    cp = configparser.ConfigParser(strict=False, interpolation=None)
    cp.optionxform = str
    if KDEGLOBALS.exists():
        cp.read(KDEGLOBALS)
    inline = {**color_sections(out), "WM": wm_section(out), **COLOR_EFFECTS}
    for section, keys in inline.items():
        if not cp.has_section(section):
            cp.add_section(section)
        for k, v in keys.items():
            cp.set(section, k, v)
    if not cp.has_section("General"):
        cp.add_section("General")
    cp.set("General", "AccentColor", rgb(out["primary"]))
    cp.set("General", "ColorScheme", COLOR_SCHEME_NAME)
    if not cp.has_section("UiSettings"):
        cp.add_section("UiSettings")
    cp.set("UiSettings", "ColorScheme", COLOR_SCHEME_NAME)
    for section in ("KDE", "General"):
        if not cp.has_section(section):
            cp.add_section(section)
        cp.set(section, "widgetStyle", "Breeze")
    buf = io.StringIO()
    cp.write(buf, space_around_delimiters=False)
    atomic_write(KDEGLOBALS, buf.getvalue())


def write_qt6ct() -> None:
    """Qt platform theme without Plasma (plasma-integration was removed
    2026-11-30): translate the MaterialYou scheme written above into a qt6ct
    palette. qt6ct watches its config directory, so rewriting these files
    also recolours running Qt apps."""
    c = configparser.ConfigParser(strict=False, interpolation=None)
    c.optionxform = str
    c.read(COLOR_SCHEME_FILE)

    def g(section: str, key: str) -> str:
        r, gr, b = (int(x) for x in c[f"Colors:{section}"][key].split(",")[:3])
        return f"#ff{r:02x}{gr:02x}{b:02x}"

    window, view, button = g("Window", "BackgroundNormal"), g("View", "BackgroundNormal"), g("Button", "BackgroundNormal")
    dim, sel = g("View", "ForegroundInactive"), g("Selection", "BackgroundNormal")
    # QPalette::ColorRole order, WindowText .. Accent
    active = [
        g("Window", "ForegroundNormal"), button, button, button, view, window,
        g("View", "ForegroundNormal"), g("Selection", "ForegroundNormal"),
        g("Button", "ForegroundNormal"), view, window, "#ff000000", sel,
        g("Selection", "ForegroundNormal"), g("View", "ForegroundLink"),
        g("View", "ForegroundVisited"), g("View", "BackgroundAlternate"), view,
        g("Tooltip", "BackgroundNormal"), g("Tooltip", "ForegroundNormal"), dim, sel,
    ]
    disabled = list(active)
    for i in (0, 6, 8):
        disabled[i] = dim
    palette = QT6CT_DIR / "colors" / f"{COLOR_SCHEME_NAME}.conf"
    palette.parent.mkdir(parents=True, exist_ok=True)
    atomic_write(palette, "[ColorScheme]\n" + "".join(
        f"{name}_colors={', '.join(colors)}\n"
        for name, colors in (("active", active), ("disabled", disabled), ("inactive", active))
    ))
    font = '"{},10,-1,5,400,0,0,0,0,0,0,0,0,0,0,1"'
    atomic_write(QT6CT_DIR / "qt6ct.conf", (
        "[Appearance]\n"
        "style=Breeze\n"
        "icon_theme=Tela-blue-dark\n"
        "custom_palette=true\n"
        f"color_scheme_path={palette}\n"
        "standard_dialogs=default\n"
        "\n[Fonts]\n"
        f"general={font.format('Noto Sans')}\n"
        f"fixed={font.format('Hack')}\n"
    ))


def theme_kde(out: dict) -> None:
    write_color_scheme_file(out)
    patch_kdeglobals_inline(out)
    write_qt6ct()
    # Force running KDE/Qt apps to re-read the kdeglobals palette regardless
    # (KGlobalSettings notifyChange, ChangeType 0 = PaletteChanged).
    try:
        subprocess.run(
            ["dbus-send", "--session", "--type=signal", "/KGlobalSettings",
             "org.kde.KGlobalSettings.notifyChange", "int32:0", "int32:0"],
            capture_output=True, text=True, timeout=5,
        )
    except (subprocess.SubprocessError, OSError):
        pass
    print(f"wrote {COLOR_SCHEME_FILE}, patched {KDEGLOBALS}")


# --- Hyprland borders -------------------------------------------------------

def theme_hyprland_borders(out: dict) -> None:
    """Applied live via `hyprctl eval` for an instant update, AND written to
    HYPR_BORDER_COLORS -- a small generated Lua file, NOT appearance.lua
    itself (editing that live Lua config unattended was judged too risky).
    appearance.lua loadfile()s HYPR_BORDER_COLORS at parse time and falls
    back to its own hardcoded defaults if it's missing, the same pattern
    hyprland.lua already uses to re-merge nsxiv's generated X-resources on
    every load. Without this file, a plain `hyprctl reload` re-parses
    appearance.lua's hardcoded rgba(33ccff...) default and silently wipes
    out whatever the live `hyprctl eval` call had applied -- confirmed
    2026-08-31 as the cause of the focused-window border "reverting to the
    wrong color" after every reload once wallpaper-watch.sh (which used to
    paper over this by reapplying the live eval on its own poll loop) was
    retired 2026-08-30.

    Plain `hyprctl keyword` doesn't work here: this config is loaded
    through hyprland.lua's hl.config() (the Lua binding, see
    hyprland_lua_binding_dispatch_syntax), and Hyprland refuses `keyword`
    entirely once a non-legacy (Lua) config parser is active ("keyword
    can't work with non-legacy parsers. Use eval.") -- re-invoking
    hl.config() live via `hyprctl eval` is the equivalent that actually
    works with this setup.

    Single flat color, not a gradient (gradient explicitly removed on
    request, 2026-08-28 x5 -- multi-stop attempts along the way, kept here
    for context: 2 stops read as a hard diagonal split; 4 stops, 2 of them
    interpolated, read as an actual varying-per-corner gradient, which is
    what was originally asked for before this final "just remove it"
    request superseded that).

    Color is out["primary"] -- the same accent every other target (GTK's
    accent_color, KDE's AccentColor, alacritty, rofi, nsxiv, ...) is built
    from. This used to be a separately-extracted, max-chroma "accent"
    color instead, specifically for this border; that special-casing was
    removed on request (2026-08-29) so the focused-window border always
    matches the desktop's one accent color rather than its own thing.
    border_size is also re-set here (not just color) so this whole call is
    idempotent with appearance.lua's own static border_size=2 rather than
    silently depending on it."""
    primary = out["primary"].lstrip("#")
    outline = out["outlineVariant"].lstrip("#")
    active_border = f'rgba({primary}f2)'
    inactive_border = f'rgba({outline}aa)'
    # Grouped windows (tabs) get their own border so a group reads differently
    # from a plain focused window: the palette's second accent, or -- if a
    # wallpaper puts it within 60 degrees of the primary hue -- the series colour
    # on the opposite side of the wheel.
    def _hue(hex_color: str) -> float:
        r, g, b = (int(hex_color.lstrip("#")[i:i + 2], 16) / 255 for i in (0, 2, 4))
        return colorsys.rgb_to_hsv(r, g, b)[0] * 360
    hue_gap = abs(_hue(out["primary"]) - _hue(out["secondary"]))
    hue_gap = min(hue_gap, 360 - hue_gap)
    group_hex = out["secondary"] if hue_gap >= 60 else out["seriesPalette"][4]
    group = group_hex.lstrip("#")
    group_active_border = f'rgba({group}f2)'
    group_inactive_border = f'rgba({group}77)'
    lua = (
        'hl.config({general={'
        'border_size=2,col={'
        f'active_border="{active_border}",'
        f'inactive_border="{inactive_border}"'
        '}},group={col={'
        f'border_active="{group_active_border}",'
        f'border_inactive="{group_inactive_border}"'
        '}}})'
    )
    # Callers started outside Hyprland's session env (e.g. wallpaper-rotate.sh
    # launched from a tty) have no HYPRLAND_INSTANCE_SIGNATURE; fall back to
    # the newest instance dir under XDG_RUNTIME_DIR/hypr.
    env = dict(os.environ)
    if not env.get("HYPRLAND_INSTANCE_SIGNATURE"):
        rt = Path(env.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")) / "hypr"
        try:
            newest = max((p for p in rt.iterdir() if (p / ".socket.sock").exists()),
                         key=lambda p: p.stat().st_mtime)
            env["HYPRLAND_INSTANCE_SIGNATURE"] = newest.name
        except (OSError, ValueError):
            pass
    try:
        result = subprocess.run(
            ["hyprctl", "eval", lua],
            capture_output=True, text=True, timeout=5, env=env,
        )
        if result.stdout.strip() != "ok":
            print(f"hyprctl eval border update returned unexpected output: {result.stdout!r} {result.stderr!r}", file=sys.stderr)
        else:
            print("applied Hyprland border colors live")
    except (subprocess.SubprocessError, OSError) as e:
        print(f"hyprctl border update failed (non-fatal): {e}", file=sys.stderr)

    atomic_write(
        HYPR_BORDER_COLORS,
        "-- Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.\n"
        "-- Read by appearance.lua at parse time (every `hyprctl reload` included)\n"
        "-- so reload doesn't revert to appearance.lua's hardcoded defaults.\n"
        "return {\n"
        f'    active_border   = "{active_border}",\n'
        f'    inactive_border = "{inactive_border}",\n'
        f'    group_active_border   = "{group_active_border}",\n'
        f'    group_inactive_border = "{group_inactive_border}",\n'
        "}\n",
    )
    print(f"wrote {HYPR_BORDER_COLORS}")


# --- Alacritty ---------------------------------------------------------------

def theme_alacritty(out: dict) -> None:
    """Writes a standalone ~/.config/alacritty/colors.toml holding just the
    [colors.primary/normal/bright] tables; alacritty.toml pulls it in via
    `[general] import`. Split out (rather than patched in place) so the
    wallpaper-driven recolour never touches the hand-maintained, git-tracked
    alacritty.toml -- `live_config_reload` re-reads imported files too, so
    the live update is unchanged. alacritty.yml alongside is dead weight:
    alacritty only reads the .toml."""
    series = out["seriesPalette"]
    toml = f"""# Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.
# Imported by alacritty.toml ([general] import). Kept in its own file so the
# wallpaper-driven recolour doesn't churn the tracked alacritty.toml.

[colors.primary]
background = "{out['background']}"
foreground = "{out['onBackground']}"

[colors.normal]
black = "{out['background']}"
red = "{series[5]}"
green = "{series[0]}"
yellow = "{series[6]}"
blue = "{series[2]}"
magenta = "{series[4]}"
cyan = "{out['primary']}"
white = "{out['onSurfaceVariant']}"

[colors.bright]
black = "{out['onSurfaceVariant']}"
red = "{series[5]}"
green = "{series[0]}"
yellow = "{series[6]}"
blue = "{series[2]}"
magenta = "{series[4]}"
cyan = "{out['primary']}"
white = "{out['onBackground']}"
"""
    atomic_write(ALACRITTY_COLORS, toml)
    print(f"wrote {ALACRITTY_COLORS}")


# --- Rofi --------------------------------------------------------------------

def theme_rofi(out: dict) -> None:
    rasi = f"""/* Generated by ~/.config/hypr/scripts/gen-theme.py. Re-styles the
 * widgets directly (rather than relying on @variable names the imported
 * system themes may or may not define) so this always takes effect
 * regardless of which base theme config.rasi imports.
 *
 * The selection highlight specifically needs the exact dot-notation
 * per-state selectors (element.selected.normal/.active/.urgent) that
 * Pop-Dark.rasi/glue_pro_blue.rasi actually use, not the shorthand
 * `element selected` -- that shorthand matches nothing real in rofi's
 * rasi selector grammar (it's not "a `selected` element nested inside
 * `element`", there's no such widget), so it silently applied to zero
 * elements while the base themes' own blue selected-background won by
 * default. Confirmed via screenshot (2026-08-28): rofi's drun list still
 * showed the stock Pop-Dark blue highlight despite this file importing
 * last. */
* {{
    background-color: {out['background']};
    text-color: {out['onBackground']};
}}
window {{
    background-color: {out['background']};
    border-color: {out['primary']};
}}
inputbar {{
    background-color: {out['surfaceContainer']};
    text-color: {out['onBackground']};
}}
element {{
    text-color: {out['onBackground']};
}}
element.selected.normal, element.selected.active, element.selected.urgent {{
    background-color: {out['primary']};
    text-color: {out['onPrimary']};
}}
button.selected {{
    background-color: {out['primary']};
    text-color: {out['onPrimary']};
}}
element-text, element-icon {{
    background-color: transparent;
}}
"""
    atomic_write(ROFI_THEME, rasi)

    if ROFI_CONFIG.exists():
        config_text = ROFI_CONFIG.read_text()
        import_line = f'@import "{ROFI_THEME}"'
        if import_line not in config_text:
            atomic_write(ROFI_CONFIG, config_text.rstrip("\n") + f"\n{import_line}\n")
    print(f"wrote {ROFI_THEME}")


def contrasting_text_hex(bg_hex: str) -> str:
    """Near-black or near-white depending on whether bg_hex's own HCT tone
    is light or dark -- for a background color picked/derived at runtime
    (not one of the fixed onX pairs from the base scheme), so there's
    always a real answer regardless of what hue/tone it ended up at."""
    tone = Hct.from_int(hex_to_argb(bg_hex)).tone
    return "#0a0a0a" if tone > 55 else "#f5f5f5"


def theme_tmux(out: dict) -> None:
    """~/.tmux.conf source-file's this (see that file's "change colors of
    status bar" section) instead of hardcoding status-bg/status-fg
    directly, so this can regenerate it without touching the main config.
    Applied live to the running server via `tmux source-file` -- non-fatal
    if no server is up yet (nothing to reload).

    The active-window highlight is vivid_hex(primary, hue_offset=40), not
    plain `secondary` -- out['primary'] and out['secondary'] can land on
    the *same* color for a given wallpaper (confirmed happening live,
    2026-08-28: both #adc6ff), which made the active-window block
    invisible against the status bar it's supposed to stand out from. A
    hue-shifted, independently max-chroma'd variant of primary itself
    stays thematically related ("matches") while being structurally
    guaranteed distinct ("stays contrasting") regardless of what
    secondary happens to be. soft_accent_hex, not vivid_hex -- full peak
    saturation read as "too strong" for a status-bar block glanced at
    constantly, unlike a window border seen only momentarily (2026-08-28
    x6)."""
    active_bg = soft_accent_hex(out["primary"], hue_offset=40)
    conf = f"""# Generated by ~/.config/hypr/scripts/gen-theme.py -- sourced from
# ~/.tmux.conf, not edited directly.
set -g status-bg "{out['primary']}"
set -g status-fg "{out['onPrimary']}"
set -g window-status-current-style "bg={active_bg},fg={contrasting_text_hex(active_bg)}"
"""
    atomic_write(TMUX_THEME, conf)
    result = subprocess.run(
        ["tmux", "source-file", str(TMUX_THEME)],
        capture_output=True, text=True,
    )
    if result.returncode != 0:
        print(f"tmux source-file failed (non-fatal, likely no server running yet): {result.stderr.strip()}", file=sys.stderr)
    print(f"wrote {TMUX_THEME}")


# --- nsxiv -----------------------------------------------------------------

def theme_nsxiv(out: dict) -> None:
    """nsxiv reads its colors from X resources under the `Nsxiv` class (it's
    an XWayland app here). Written to a standalone file this script then
    `xrdb -merge`s into the running XWayland server's RESOURCE_MANAGER;
    hyprland.lua also merges it once at login, in case the wallpaper -- and
    so this script -- hasn't changed yet this session. Only nsxiv's own
    resources are in the file, so the merge can't disturb anything else.

    window.* is the alacritty background/foreground pair (per request:
    "same colors as alacritty background"). The statusbar borrows
    primary/onPrimary so it reads like the tmux status line."""
    xres = (
        "! Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.\n"
        f"Nsxiv.window.background: {out['background']}\n"
        f"Nsxiv.window.foreground: {out['onBackground']}\n"
        f"Nsxiv.bar.background: {out['primary']}\n"
        f"Nsxiv.bar.foreground: {out['onPrimary']}\n"
        f"Nsxiv.mark.foreground: {out['primary']}\n"
    )
    atomic_write(NSXIV_XRESOURCES, xres)
    try:
        subprocess.run(
            ["xrdb", "-merge", str(NSXIV_XRESOURCES)],
            capture_output=True, text=True, timeout=5,
        )
    except (subprocess.SubprocessError, OSError):
        pass
    print(f"wrote {NSXIV_XRESOURCES}")


def theme_mpv(out: dict) -> None:
    """mpv's on-screen text (volume/seek/status messages) in the accent colour,
    pulled in by `include=` in mpv.conf. mpv only reads it at startup."""
    conf = (
        "# Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.\n"
        f"osd-color='{out['primary']}'\n"
    )
    atomic_write(MPV_THEME, conf)
    print(f"wrote {MPV_THEME}")


def theme_hyprlock(out: dict) -> None:
    """hyprlock palette: a tiny generated hyprlang variable file that
    ~/.config/hypr/hyprlock.conf `source`s (read each time hyprlock starts, so a
    lock always uses the theme current at that moment). The background is the
    current wallpaper copy (an explicit image path means hyprlock never
    screencopies, which enforce_permissions would prompt for)."""
    def c(key: str, alpha: str = "ff") -> str:
        return f"rgba({out[key].lstrip('#')}{alpha})"
    conf = (
        "# Generated by ~/.config/hypr/scripts/gen-theme.py -- do not edit.\n"
        f"$lock_text = {c('onSurface')}\n"
        f"$lock_text_dim = {c('onSurfaceVariant')}\n"
        f"$lock_field = {c('surfaceContainer', 'e6')}\n"
        f"$lock_accent = {c('primary')}\n"
        f"$lock_fail = {c('error')}\n"
        f"$lock_bg = {c('surface')}\n"
        f"$lock_wallpaper = {STATE_DIR / 'wallpaper.png'}\n"
    )
    atomic_write(HYPRLOCK_COLORS, conf)
    print(f"wrote {HYPRLOCK_COLORS}")


def theme_sddm(out: dict) -> None:
    """Login-screen theme (~/.config/sddm-theme/install.sh makes the theme dir
    user-owned once). theme.conf carries the palette, wallpaper.png a copy of
    the current wallpaper -- sddm cannot read $HOME. Skipped if not installed."""
    if not os.access(SDDM_THEME_DIR, os.W_OK):
        return
    wp = STATE_DIR / "wallpaper.png"
    if wp.exists():
        tmp = SDDM_THEME_DIR / "wallpaper.png.tmp"
        tmp.write_bytes(wp.read_bytes())
        tmp.chmod(0o644)
        os.replace(tmp, SDDM_THEME_DIR / "wallpaper.png")
    conf = "[General]\nbackground=wallpaper.png\nbackground_dim=0.45\n" + "".join(
        f"{k}={out[v]}\n" for k, v in (
            ("surface", "surface"), ("surfaceContainer", "surfaceContainer"),
            ("onSurface", "onSurface"), ("onSurfaceVariant", "onSurfaceVariant"),
            ("outline", "outline"), ("primary", "primary"),
            ("onPrimary", "onPrimary"), ("error", "error")))
    atomic_write(SDDM_THEME_DIR / "theme.conf", conf)
    (SDDM_THEME_DIR / "theme.conf").chmod(0o644)
    print(f"wrote {SDDM_THEME_DIR}/theme.conf")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", type=Path, help="extract seed colors from this image instead of the hardcoded accent")
    args = parser.parse_args()

    if args.image:
        primary_argb, secondary_argb = seeds_from_image(args.image)
        print(f"seeded from {args.image}: primary={argb_to_hex(primary_argb)} secondary={argb_to_hex(secondary_argb)}")
    else:
        primary_argb = hex_to_argb(PRIMARY_SEED)
        secondary_argb = hex_to_argb(SECONDARY_SEED)

    out = build_scheme(primary_argb, secondary_argb)
    write_scheme_json(out)
    theme_gtk(out)
    theme_kde(out)
    theme_hyprland_borders(out)
    theme_alacritty(out)
    theme_rofi(out)
    theme_tmux(out)
    theme_nsxiv(out)
    theme_mpv(out)
    theme_sddm(out)
    theme_hyprlock(out)


if __name__ == "__main__":
    main()
