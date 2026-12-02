#!/usr/bin/env sh
for i in $(find /home/user1/src -maxdepth 1 | grep -v linux)
    do git -C $i pull origin master || git -C $i pull origin main
done
