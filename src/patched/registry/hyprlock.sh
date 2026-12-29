# One file per patched program. Sourced by bin/patched-sync and bin/patched-update.
NAME=hyprlock
PKG=hyprlock-local
UPSTREAM_URL=https://github.com/hyprwm/hyprlock.git
TAG_GLOB='v*'                  # release tags to follow
BRANCH=local
DEPS="hyprgraphics hyprlang hyprutils sdbus-cpp mesa pango cairo libxkbcommon wayland"
PATCH_NOTES="No code patches at present: our cherry-pick of upstream c19f5bb (#1105, frozen clock on multi-monitor locks) is in the 0.9.8 release, so branch local = the release tag. The package still ships our /etc/pam.d/hyprlock (Nitrokey first) from build/hyprlock/hyprlock.pam."
