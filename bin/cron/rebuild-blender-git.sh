#!/usr/bin/env sh
# cd /home/user1/src/blender-git/blender
make update --directory /home/user1/src/blender-git/blender
# cd /home/user1/src/blender-git/build_linux
make -j1 --directory /home/user1/src/blender-git/build_linux
/home/user1/src/blender-git/build_linux/bin/blender
