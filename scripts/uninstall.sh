#!/bin/sh
# Removes what scripts/install.sh installed, as root. The installer puts
# this script at /usr/local/bin/hearth-uninstall.
#
# Hearth's data (/var/lib/hearth) and app data (/DATA) stay. Docker, Kiri,
# Samba and the other packages stay, and so do your apps' containers.
#
# Options:
#   --purge   also delete /var/lib/hearth, /etc/hearth and the hearth
#             user. /DATA is never deleted.
set -eu

DATA=/var/lib/hearth
UNITS=/etc/systemd/system

say() { printf '%s\n' "$*"; }
die() { printf 'uninstall: %s\n' "$*" >&2; exit 1; }

purge=no
for arg in "$@"; do
    case $arg in
        --purge) purge=yes ;;
        -h | --help)
            sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//'
            exit 0
            ;;
        *) die "unknown option $arg; try --help" ;;
    esac
done
[ "$(id -u)" = 0 ] || die "run this as root."

# Refuse before anything changes, so a refused purge removes nothing.
if [ "$purge" = yes ] && [ -e "$DATA" ]; then
    real=$(readlink -f "$DATA")
    case $real in
        / | /DATA | /DATA/*) die "$DATA is $real; that holds app data, so it is not deleted." ;;
    esac
    if [ -d /DATA ]; then
        case $(readlink -f /DATA)/ in
            "$real"/*) die "/DATA is inside $real, so $real is not deleted." ;;
        esac
    fi
fi

systemctl disable --now hearthd.service 2>/dev/null || true
systemctl disable --now hearth-priv.socket 2>/dev/null || true
rm -f "$UNITS/hearthd.service" "$UNITS/hearth-priv.socket" "$UNITS/hearth-priv@.service"
systemctl daemon-reload 2>/dev/null || true
rm -f /usr/local/bin/hearthd /usr/local/bin/hearthd.prev /usr/local/bin/hearth-priv
rm -rf /usr/local/share/hearth
say "Hearth is removed."

if [ "$purge" = yes ]; then
    rm -rf "$DATA" /etc/hearth
    if id hearth >/dev/null 2>&1; then
        userdel hearth || true
    fi
    say "Its data in $DATA and the hearth user are deleted too. /DATA is kept."
else
    say "Its data in $DATA is kept; hearth-uninstall --purge deletes it. /DATA is kept."
fi
rm -f /usr/local/bin/hearth-uninstall
