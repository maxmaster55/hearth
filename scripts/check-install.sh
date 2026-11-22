#!/bin/sh
# Checks scripts/install.sh without installing anything: the unit it would
# write, the architectures it takes, the systems it accepts and the engines
# it accepts, against stand-ins for uname, os-release, port 80 and docker.
# No cargo needed: sh scripts/check-install.sh
set -u
cd "$(dirname "$0")/.."
install=scripts/install.sh
failed=0
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

check() {
    name=$1
    shift
    if "$@" >/dev/null 2>&1; then
        echo "ok    $name"
    else
        echo "FAIL  $name"
        failed=1
    fi
}
unit() { HEARTH_PORT80=${port:-free} HEARTH_UNAME_M=x86_64 sh "$install" --print-unit "$@" 2>/dev/null; }
has() { unit_text=$1; shift; printf '%s\n' "$unit_text" | grep -qxF -- "$*"; }
lacks() { ! has "$@"; }

# The default unit is the checked-in one.
port=free unit > "$work/unit"
check "the default unit is scripts/hearthd.service" diff "$work/unit" scripts/hearthd.service
plain=$(unit)
check "it runs as hearth" has "$plain" "User=hearth"
check "it starts after Docker" has "$plain" "After=network-online.target docker.service"
check "it drives Docker's socket" sh -c "printf '%s\n' \"\$1\" | grep -q -- '--docker-host unix:///var/run/docker.sock\$'" _ "$plain"
check "it prints the architecture" sh -c "HEARTH_PORT80=free HEARTH_UNAME_M=aarch64 sh $install --print-unit 2>&1 >/dev/null | grep -qx 'architecture: arm64'"

busy=$(port=busy unit)
check "port 80 taken gives 8787" sh -c "printf '%s\n' \"\$1\" | grep -q -- '--bind 0.0.0.0:8787 '" _ "$busy"

kiri=$(unit --with-kiri)
check "--with-kiri adds the kiri group" has "$kiri" "SupplementaryGroups=docker kiri"
check "--with-kiri still starts after Docker, not Kiri" has "$kiri" "After=network-online.target docker.service"
check "--with-kiri does not make Kiri the engine" sh -c "! printf '%s\n' \"\$1\" | grep -q kiri/docker.sock" _ "$kiri"

on_kiri=$(unit --engine kiri)
check "--engine kiri starts after Kiri" has "$on_kiri" "After=network-online.target kiri.service"
check "--engine kiri requires Kiri" has "$on_kiri" "Requires=kiri.service"
check "--engine kiri drives Kiri's socket" has "$on_kiri" "Environment=DOCKER_HOST=unix:///run/kiri/docker.sock"
check "--engine kiri never waits on Docker" sh -c "! printf '%s\n' \"\$1\" | grep -q 'docker.service'" _ "$on_kiri"

for machine in armv7l riscv64 mips; do
    check "$machine gets a sentence, not a download" sh -c "! HEARTH_UNAME_M=$machine sh $install --print-unit 2>&1 | grep -q '^\[Unit\]'"
done
check "armv7 is named" sh -c "HEARTH_UNAME_M=armv7l sh $install --print-unit 2>&1 | grep -q 'armv7 machine'"

# Systems and engines, through --check, with a docker stand-in.
mkdir -p "$work/bin"
fake_docker() {
    cat > "$work/bin/docker" <<FAKE
#!/bin/sh
case "\$*" in
    *APIVersion*) echo "$1" ;;
    *Server.Version*) echo "$2" ;;
esac
FAKE
    chmod +x "$work/bin/docker"
}
release() { printf 'ID=%s\n' "$1" > "$work/os-release"; }
run_check() { PATH="$work/bin:$PATH" HEARTH_OS_RELEASE="$work/os-release" HEARTH_UNAME_M=x86_64 sh "$install" --check "$@"; }

fake_docker 1.47 27.3.1
release debian
check "Debian with Docker 27 passes" run_check
release ubuntu
check "Ubuntu passes" run_check
release raspbian
check "Raspberry Pi OS passes" run_check
release openwrt
check "OpenWrt is refused" sh -c "! PATH='$work/bin:$PATH' HEARTH_OS_RELEASE='$work/os-release' sh $install --check --yes"
release fedora
check "another system needs --yes" sh -c "! PATH='$work/bin:$PATH' HEARTH_OS_RELEASE='$work/os-release' HEARTH_UNAME_M=x86_64 sh $install --check"
check "and continues with it" run_check --yes
release debian
fake_docker 1.40 19.03.15
check "Docker 19 is refused" sh -c "! PATH='$work/bin:$PATH' HEARTH_OS_RELEASE='$work/os-release' HEARTH_UNAME_M=x86_64 sh $install --check"
fake_docker 1.43 0.2.1
check "Kiri's 0.2.1 is accepted as Kiri" run_check --engine kiri
fake_docker "" ""
check "an engine with no API version is refused" sh -c "! PATH='$work/bin:$PATH' HEARTH_OS_RELEASE='$work/os-release' HEARTH_UNAME_M=x86_64 sh $install --check"

exit $failed
