#!/bin/sh
set -e

if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
fi
if [ "${1-}" = purge ]; then
  rm -f /etc/systemd/system/multi-user.target.wants/compass.service
  rm -rf /var/lib/compass /etc/compass
  if getent passwd _compass >/dev/null; then userdel _compass; fi
  if getent group compass >/dev/null; then groupdel compass; fi
fi
