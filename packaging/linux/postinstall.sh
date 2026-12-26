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
  if [ "${SUDO_USER:-root}" != root ] && gpasswd -a "$SUDO_USER" compass >/dev/null; then
    cat <<END
$SUDO_USER is now in the group \`compass\`.
Sign out and in again to search with the command \`compass\`,
or with the launcher: start Compass from the applications menu.
Members see the name, size and date of every indexed file, whoever owns it.
To leave the group: sudo gpasswd -d $SUDO_USER compass
END
  else
    cat <<'END'
Only root can search yet. To let an account search, add it to the group:
  sudo usermod -aG compass NAME
Members see the name, size and date of every indexed file, whoever owns it.
END
  fi
fi
