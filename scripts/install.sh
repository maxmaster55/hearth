#!/bin/sh
# Installs Hearth on Debian, Ubuntu or Raspberry Pi OS, as root:
#
#   curl -fsSL https://raw.githubusercontent.com/maxmaster55/hearth/main/scripts/install.sh | sudo sh
#
# It installs Docker Engine unless docker.service already runs, the tools
# the disk and share pages use, and Hearth's latest release: hearthd as the
# `hearth` system user under hearthd.service, and the root helper
# hearth-priv under hearth-priv.socket. Hearth listens on port 80, or 8787
# when 80 is taken. Terminal, files, power and mounts stay off.
#
# Options:
#   --yes          continue on a distribution other than Debian, Ubuntu or
#                  Raspberry Pi OS
#   --with-kiri    also install Kiri (runkiri.com) and let hearth use it
#   --engine NAME  docker (the default) or kiri: the engine Hearth drives;
#                  kiri implies --with-kiri
#   --from FILE    install this release tarball instead of downloading one
#   --print-unit   print the hearthd unit this machine would get, and its
#                  architecture, and change nothing
#   --check        check the system, architecture and engine, and change
#                  nothing
#
# For tests: HEARTH_UNAME_M stands in for `uname -m`, HEARTH_OS_RELEASE for
# /etc/os-release, and HEARTH_PORT80=free|busy for the port probe.
set -eu

REPO=maxmaster55/hearth
DOCKER_SOCK=unix:///var/run/docker.sock
KIRI_SOCK=unix:///run/kiri/docker.sock
DATA=/var/lib/hearth
SHARE=/usr/local/share/hearth
BIN=/usr/local/bin
UNITS=/etc/systemd/system
CONF=/etc/hearth/helper.conf
# What the disk and share pages run. smartmontools reads disk health.
PACKAGES="curl ca-certificates tar smartmontools samba cifs-utils udevil mergerfs ntfs-3g rclone fuse3"

say() { printf '%s\n' "$*"; }
die() { printf 'install: %s\n' "$*" >&2; exit 1; }

yes=no
with_kiri=no
engine=docker
from=
mode=install
while [ $# -gt 0 ]; do
    case $1 in
        --yes) yes=yes ;;
        --with-kiri) with_kiri=yes ;;
        --engine)
            [ $# -ge 2 ] || die "--engine needs docker or kiri"
            engine=$2
            shift
            ;;
        --from)
            [ $# -ge 2 ] || die "--from needs a tarball"
            from=$2
            shift
            ;;
        --print-unit) mode=print ;;
        --check) mode=check ;;
        -h | --help)
            sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//'
            exit 0
            ;;
        *) die "unknown option $1; try --help" ;;
    esac
    shift
done
case $engine in
    docker) ;;
    kiri) with_kiri=yes ;;
    *) die "--engine is docker or kiri, not $engine" ;;
esac

# The release name for this machine, as casaos.sh Check_Arch maps it.
# Releases exist for amd64 and arm64 only (decision 16).
arch() {
    machine=${HEARTH_UNAME_M:-$(uname -m)}
    case $machine in
        x86_64 | amd64) echo amd64 ;;
        aarch64 | arm64) echo arm64 ;;
        armv7* | armhf) die "this is an armv7 machine; Hearth publishes releases for amd64 and arm64 only. Build it from source with cargo." ;;
        riscv64) die "this is a riscv64 machine; Hearth publishes releases for amd64 and arm64 only. Build it from source with cargo." ;;
        *) die "$machine is not an architecture Hearth publishes releases for (amd64 and arm64)." ;;
    esac
}

# Debian, Ubuntu and Raspberry Pi OS are tested. OpenWrt is not a fit.
# Anything else continues with --yes.
check_system() {
    [ "$(uname -s)" = Linux ] || die "Hearth runs on Linux."
    release=${HEARTH_OS_RELEASE:-/etc/os-release}
    id=$( (. "$release" 2>/dev/null && echo "${ID:-unknown}") || echo unknown)
    case $id in
        debian | ubuntu | raspbian) ;;
        openwrt) die "OpenWrt is not a system Hearth installs on." ;;
        *)
            say "Hearth is tested on Debian, Ubuntu and Raspberry Pi OS; this is $id."
            [ "$yes" = yes ] || die "run again with --yes to install anyway."
            ;;
    esac
}

# Whether something listens on TCP 80, as casaos.sh Check_Port asks.
port80_busy() {
    case ${HEARTH_PORT80:-} in
        busy) return 0 ;;
        free) return 1 ;;
    esac
    if command -v ss >/dev/null 2>&1; then
        [ -n "$(ss -Hltn 'sport = :80' 2>/dev/null)" ]
    elif command -v netstat >/dev/null 2>&1; then
        netstat -ltn 2>/dev/null | awk '{print $4}' | grep -q ':80$'
    else
        return 1
    fi
}

docker_installed() {
    command -v dockerd >/dev/null 2>&1 || [ -S /var/run/docker.sock ]
}

# The engine answers with an API version. Docker Engine must also be 20 or
# newer; Kiri reports 0.x and is not held to that (decision 22).
check_engine() {
    sock=$DOCKER_SOCK
    [ "$engine" = kiri ] && sock=$KIRI_SOCK
    api=$(DOCKER_HOST=$sock docker version --format '{{.Server.APIVersion}}' 2>/dev/null) || api=
    [ -n "$api" ] || die "the $engine engine at $sock does not answer 'docker version'."
    if [ "$engine" = docker ]; then
        server=$(DOCKER_HOST=$sock docker version --format '{{.Server.Version}}' 2>/dev/null) || server=
        major=${server%%.*}
        case $major in
            '' | *[!0-9]*) die "Docker Engine did not say its version." ;;
        esac
        [ "$major" -ge 20 ] || die "Docker Engine $server is older than 20; update it first."
        say "Docker Engine $server answers, API $api."
    else
        say "Kiri answers, API $api."
    fi
}

# The checked-in unit, changed for this machine. Only these lines change.
unit() {
    template=$1
    [ -f "$template" ] || die "$template is missing; run this from the repository or the release folder."
    port=80
    port80_busy && port=8787
    groups=docker
    after=docker.service
    host=$DOCKER_SOCK
    fallback=
    if [ "$engine" = kiri ]; then
        after=kiri.service
        host=$KIRI_SOCK
        groups=kiri
        if docker_installed; then
            groups="kiri docker"
            fallback=" --docker-fallback-host $DOCKER_SOCK"
        fi
    elif [ "$with_kiri" = yes ]; then
        groups="docker kiri"
    fi
    written=$(sed -e "s|0\.0\.0\.0:80 |0.0.0.0:$port |" \
        -e "s|^After=network-online.target docker.service$|After=network-online.target $after|" \
        -e "s|^Wants=docker.service$|Wants=$after|" \
        -e "s|^SupplementaryGroups=docker$|SupplementaryGroups=$groups|" \
        -e "s|^Environment=DOCKER_HOST=$DOCKER_SOCK$|Environment=DOCKER_HOST=$host|" \
        -e "s|--docker-host $DOCKER_SOCK$|--docker-host $host$fallback|" \
        "$template")
    # Every line meant to change did: a template that drifted is caught here.
    for want in "--bind 0.0.0.0:$port " "After=network-online.target $after" "Wants=$after" \
        "SupplementaryGroups=$groups" "Environment=DOCKER_HOST=$host" "--docker-host $host$fallback"; do
        printf '%s\n' "$written" | grep -qF -- "$want" || die "the unit template does not have the line for $want"
    done
    printf '%s\n' "$written"
}

# Replaces $SHARE/$1 with the release's copy, keeping it whole until the
# new one is in place.
put_folder() {
    rm -rf "$SHARE/$1.new" "$SHARE/$1.old"
    cp -R "$release/$1" "$SHARE/$1.new"
    [ -e "$SHARE/$1" ] && mv "$SHARE/$1" "$SHARE/$1.old"
    mv "$SHARE/$1.new" "$SHARE/$1"
    rm -rf "$SHARE/$1.old"
}

here=$(cd "$(dirname "$0")" 2>/dev/null && pwd || echo .)

# Everything runs from main, so a download cut short runs nothing.
main() {
if [ "$mode" = print ]; then
    architecture=$(arch)
    say "architecture: $architecture" >&2
    unit "$here/hearthd.service"
    exit 0
fi
if [ "$mode" = check ]; then
    check_system
    architecture=$(arch)
    say "architecture: $architecture"
    check_engine
    exit 0
fi

[ "$(id -u)" = 0 ] || die "run this as root (sudo sh install.sh)."
check_system
architecture=$(arch)

say "Installing what the disk and share pages use: $PACKAGES"
if command -v apt-get >/dev/null 2>&1; then
    DEBIAN_FRONTEND=noninteractive apt-get update -q </dev/null
    # shellcheck disable=SC2086
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q $PACKAGES </dev/null
else
    say "There is no apt-get here: install $PACKAGES yourself."
fi

if [ "$engine" = docker ]; then
    if systemctl is-active --quiet docker 2>/dev/null; then
        say "Docker is already running; it is used as it is."
    elif command -v dockerd >/dev/null 2>&1; then
        say "Docker is installed but stopped; starting it."
        systemctl enable --now docker </dev/null
    else
        say "Installing Docker Engine from get.docker.com."
        curl -fsSL https://get.docker.com | sh -s </dev/null
        systemctl enable --now docker </dev/null
    fi
fi
if [ "$with_kiri" = yes ]; then
    if systemctl is-active --quiet kiri 2>/dev/null; then
        say "Kiri is already running."
    else
        say "Installing Kiri from runkiri.com."
        curl -fsSL https://runkiri.com/install.sh | sh -s </dev/null
    fi
fi
# Hearth reaches every engine through the docker CLI.
command -v docker >/dev/null 2>&1 || die "Hearth drives engines with the docker command line tool, which is missing. Install Docker's CLI (docker-ce-cli or docker.io) and run this again."
check_engine

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ -z "$from" ]; then
    name=hearth-linux-$architecture.tar.gz
    url=https://github.com/$REPO/releases/latest/download/$name
    say "Downloading $url"
    curl -fsSL -o "$work/$name" "$url"
    curl -fsSL -o "$work/$name.sha256" "$url.sha256"
    (cd "$work" && sha256sum -c "$name.sha256") || die "the download does not match its checksum."
    from=$work/$name
fi
tar -xzf "$from" -C "$work"
release=$work/hearth
[ -x "$release/hearthd" ] || die "$from is not a Hearth release."

install -d -m 0755 "$(dirname "$CONF")"
if ! id hearth >/dev/null 2>&1; then
    useradd --system --user-group --home-dir "$DATA" --no-create-home --shell /usr/sbin/nologin hearth
    # So hearth-uninstall --purge removes only an account made here.
    : > /etc/hearth/installer-made-user
fi
for group in $( [ "$engine" = docker ] && echo docker; [ "$with_kiri" = yes ] && echo kiri; docker_installed && echo docker); do
    getent group "$group" >/dev/null && usermod -aG "$group" hearth
done
if [ "$with_kiri" = yes ]; then
    say "Note: the kiri group can run containers as root, and hearth is now in it."
fi

install -m 0755 "$release/hearthd" "$BIN/hearthd"
install -m 0755 "$release/hearth-priv" "$BIN/hearth-priv"
install -m 0755 "$release/uninstall.sh" "$BIN/hearth-uninstall"
mkdir -p "$SHARE"
put_folder web
put_folder catalog
[ -d "$DATA" ] || install -d -m 0750 -o hearth -g hearth "$DATA"
[ -d "$DATA/update" ] || install -d -m 0750 -o hearth -g hearth "$DATA/update"

if [ ! -f "$CONF" ]; then
    cat > "$CONF" <<'CONF'
# What hearth-priv, Hearth's root helper, may do. Turning power or disks on
# also needs the hearthd flag (--allow-power, --allow-mount) in
# /etc/systemd/system/hearthd.service.
allow_power = false
allow_mount = false
# Installing a release Hearth downloaded and checked, from Settings.
allow_update = true
# Where app data lives, for mounts and pools.
# data_root = /DATA
# A name for every app, <app id>.<app_domain>, in nginx on port 80. Also
# needs hearthd's --app-domain with the same name, nginx installed, and DNS
# for *.<app_domain> pointing at this machine.
# allow_proxy = true
# app_domain = homeserver
CONF
    chmod 0644 "$CONF"
fi

# A unit from an earlier run keeps its port, engine and flags: running the
# installer again updates Hearth and changes nothing else.
if [ -f "$UNITS/hearthd.service" ]; then
    say "Keeping $UNITS/hearthd.service as it is; delete it first to have it written again."
    # Except the line that made Hearth stop whenever its engine did.
    sed -i -E 's/^Requires=(docker|kiri)\.service$/Wants=\1.service/' "$UNITS/hearthd.service"
    # And the start limit, which left Hearth down after a few quick restarts.
    grep -q '^StartLimitIntervalSec=' "$UNITS/hearthd.service" ||
        sed -i 's/^\[Unit\]$/[Unit]\nStartLimitIntervalSec=0/' "$UNITS/hearthd.service"
else
    unit "$release/hearthd.service" > "$UNITS/hearthd.service.new"
    mv "$UNITS/hearthd.service.new" "$UNITS/hearthd.service"
fi
install -m 0644 "$release/hearth-priv.socket" "$UNITS/hearth-priv.socket"
install -m 0644 "$release/hearth-priv@.service" "$UNITS/hearth-priv@.service"
install -m 0644 "$release/rclone@.service" "$UNITS/rclone@.service"
systemctl daemon-reload
systemctl enable --now hearth-priv.socket
systemctl enable hearthd.service
systemctl restart hearthd.service

port=$(sed -n 's|.*--bind 0\.0\.0\.0:\([0-9]*\).*|\1|p' "$UNITS/hearthd.service")
address=$(hostname -I 2>/dev/null | awk '{print $1}')
say ""
say "Hearth $("$BIN/hearthd" --version | awk '{print $2}') is running: http://${address:-this-machine}:$port"
say "Open it to choose the first password. Uninstall with hearth-uninstall."
say "To turn on power or disk controls, add --allow-power or --allow-mount to"
say "ExecStart in $UNITS/hearthd.service and set allow_power or allow_mount to"
say "true in $CONF, then: systemctl daemon-reload && systemctl restart hearthd"
}

main
