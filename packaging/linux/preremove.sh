#!/bin/sh
set -e

case ${1-} in
  remove | 0) ;;
  *) exit 0 ;;
esac
if [ -d /run/systemd/system ]; then
  systemctl stop compass.service
fi
# A .deb keeps the link until it is purged: installed again, it is as it was.
if [ "$1" = 0 ]; then
  systemctl -q disable compass.service
fi
