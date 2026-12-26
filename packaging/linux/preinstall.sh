#!/bin/sh
set -e

# Not in an upgrade, which is `upgrade` for dpkg and 2 for rpm.
case ${1-} in
  install | 1) ;;
  *) exit 0 ;;
esac

# dnf cuts a line after 76 characters.
refuse() {
  cat >&2
  echo 'https://github.com/Darkim2004/Compass/blob/main/docs/INSTALLATION.md' >&2
  exit 1
}

if [ -f /etc/systemd/system/compass.service ]; then
  refuse <<'END'
Compass was not installed by this package: it is installed by hand already.
/etc/systemd/system/compass.service would be used in place of its unit.
The guide says how to change over and keep the index:
END
fi
# The account that the package, or the guide, made before.
case $(getent passwd _compass) in
  *':Compass file index:'*) exit 0 ;;
esac
if getent passwd _compass >/dev/null || getent group compass >/dev/null; then
  refuse <<'END'
Compass was not installed: the account _compass or the group compass is
there already and belongs to another program. Whoever is in that group
would see every indexed name. The guide has more:
END
fi
