# One file per patched program. Sourced by bin/patched-sync and bin/patched-update.
NAME=hyprlock
PKG=hyprlock-local
UPSTREAM_URL=https://github.com/hyprwm/hyprlock.git
TAG_GLOB='v*'                  # release tags to follow
BRANCH=local
DEPS="hyprgraphics hyprlang hyprutils sdbus-cpp mesa pango cairo libxkbcommon wayland"
PATCH_NOTES="(1) Cherry-pick of upstream c19f5bb (#1105, fixes #1104): CAsyncResourceManager::unload() ignores a null texture, and CLabel/CImage release their previous asset with unloadById(resourceID). Without it a label's update can erase another output's in-flight text resource, so on multi-monitor locks the \$TIME clock freezes on some screens. Drop this commit once the release tag already contains it (an empty rebase result is expected then)."
