NAME=nsxiv
PKG=nsxiv-local
UPSTREAM_URL=https://github.com/nsxiv/nsxiv.git
TAG_GLOB='v*'
BRANCH=local
DEPS="imlib2 libexif libx11 libxft fontconfig giflib"
PATCH_NOTES="Shift+space navigates to the previous image: config.def.h binding {ShiftMask, XK_space, i_navigate, -1}, and main.c on_keypress sets sh=ShiftMask for XK_space (shift does not change the keysym, so it was otherwise ignored)."
