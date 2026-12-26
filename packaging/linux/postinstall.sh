#!/bin/sh
set -e

systemd-sysusers compass.conf

# dpkg names the version there was, also after a removal; rpm counts how many there are.
case "${1-} ${2-}" in
  'configure ' | '1 ') is_first=yes ;;
  *) is_first= ;;
esac
if [ "$is_first" ]; then
  systemctl -q enable compass.service
fi

if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
  case ${1-} in
    1) systemctl start compass.service ;;
    [0-9]*) systemctl try-restart compass.service ;;
    # Starts it if it is enabled, unless the administrator's policy-rc.d forbids it.
    *) deb-systemd-invoke restart compass.service ;;
  esac || echo 'Compass did not start: `systemctl status compass` says why.' >&2
fi

if [ "$is_first" ]; then
  cat <<'END'
Every account can search for what is in the folders that it can open:
start Compass from the applications menu, or run `compass report`.
To let an account find every indexed name, size and date, whoever owns it:
  sudo usermod -aG compass NAME
END
fi
