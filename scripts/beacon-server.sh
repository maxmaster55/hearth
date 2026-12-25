#!/bin/sh
# Sets up the other end of Beacon's "Remote server" on a Linux server with
# systemd, as root, and prints a link to paste into Beacon:
#
#   curl -fsSL https://raw.githubusercontent.com/maxmaster55/hearth/main/scripts/beacon-server.sh | sudo sh -s -- --sni www.example.com
#
# It installs sing-box (https://sing-box.sagernet.org, GPL-3.0), makes keys
# that exist only on this server, and runs a VLESS server with REALITY under
# beacon-server.service. Run it again to update sing-box: the keys, and so
# the link, stay.
#
# Options:
#   --sni NAME       the site visitors without a key are shown, and whose name
#                    is sent when Beacon connects. It must support TLS 1.3.
#                    Needed the first time
#   --port N         the port to listen on (443)
#   --address HOST   the name or address Beacon should dial, when the one
#                    found is wrong
#   --name NAME      what to call this server in Beacon
#   --new-keys       start over with new keys and settings; the old link stops
#                    working
#   --install-only   only install sing-box, as the router needs it too
#   --from FILE      use this sing-box release tarball instead of downloading
#                    it. Its checksum must match all the same
#   --uninstall      remove the service, its keys and the sing-box it installed
set -eu

VERSION=1.14.11
SHA256_amd64=4ee312005becc6cdb9315508f42238d2908eac62cde895d2000aa278ec7feeec
SHA256_arm64=ec4d676f4f92b6f75065eb9b8e5ea9a3f4181d0624ba1517b5bebd4409bf4182
BIN=/usr/local/bin/sing-box
DIR=/etc/beacon-server
UNIT=/etc/systemd/system/beacon-server.service

say() { printf '%s\n' "$*"; }
die() { printf 'beacon-server: %s\n' "$*" >&2; exit 1; }

sni=
port=443
address=
name=Remote
new=no
mode=server
from=
while [ $# -gt 0 ]; do
    case $1 in
        --sni|--port|--address|--name|--from)
            [ $# -ge 2 ] || die "$1 needs a value"
            case $1 in
                --sni) sni=$2 ;;
                --port) port=$2 ;;
                --address) address=$2 ;;
                --name) name=$2 ;;
                --from) from=$2 ;;
            esac
            shift
            ;;
        --new-keys) new=yes ;;
        --install-only) mode=install ;;
        --uninstall) mode=uninstall ;;
        *) die "unknown option $1; the top of this script lists them" ;;
    esac
    shift
done
# These end up in files and in the link.
case $sni$address in *[!A-Za-z0-9.:-]*) die "--sni and --address take a name like www.example.com" ;; esac
case $name in *[!A-Za-z0-9._-]*|'') die "--name takes letters, digits, dots and hyphens" ;; esac
case $port in *[!0-9]*|'') die "--port takes a number" ;; esac
[ "$port" -ge 1 ] && [ "$port" -le 65535 ] || die "ports go from 1 to 65535"
[ "$(id -u)" = 0 ] || die "run it as root, with sudo"

if [ "$mode" = uninstall ]; then
    systemctl disable --now beacon-server.service 2>/dev/null || true
    rm -f "$UNIT"
    [ ! -e "$DIR/installed" ] || rm -f "$BIN"
    rm -rf "$DIR"
    systemctl daemon-reload
    say "Removed."
    exit 0
fi

install_sing_box() {
    if [ -x "$BIN" ] && [ "$("$BIN" version | awk 'NR == 1 { print $3 }')" = "$VERSION" ]; then
        return
    fi
    if [ -e "$BIN" ] && [ ! -e "$DIR/installed" ]; then
        die "$BIN is there already, in another version, and is not from this script. Move it away first."
    fi
    case $(uname -m) in
        x86_64) arch=amd64 sum=$SHA256_amd64 ;;
        aarch64) arch=arm64 sum=$SHA256_arm64 ;;
        *) die "no sing-box for $(uname -m) here; amd64 and arm64 are supported" ;;
    esac
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    if [ -n "$from" ]; then
        cp "$from" "$work/sing-box.tar.gz"
    else
        say "Downloading sing-box $VERSION."
        curl -fsSL -o "$work/sing-box.tar.gz" \
            "https://github.com/SagerNet/sing-box/releases/download/v$VERSION/sing-box-$VERSION-linux-$arch.tar.gz" ||
            die "the download failed"
    fi
    printf '%s  %s\n' "$sum" "$work/sing-box.tar.gz" | sha256sum -c - >/dev/null 2>&1 ||
        die "the download is not the sing-box this script expects, so nothing was installed"
    tar -xzf "$work/sing-box.tar.gz" -C "$work" --strip-components=1
    install -m 0755 "$work/sing-box" "$BIN"
    install -d -m 0700 "$DIR"
    : > "$DIR/installed"
}

for tool in curl tar sha256sum awk; do
    command -v "$tool" >/dev/null || die "$tool is not installed"
done
if [ "$mode" = install ]; then
    install_sing_box
    say "sing-box $VERSION is installed."
    exit 0
fi
command -v systemctl >/dev/null || die "this needs a server with systemd"

[ "$new" = no ] || rm -f "$DIR/link" "$DIR/config.json"
if [ ! -e "$DIR/link" ]; then
    [ -n "$sni" ] || die "add --sni and the name of a site, such as --sni www.example.com"
    curl -sS --tlsv1.3 --max-time 10 -o /dev/null "https://$sni/" ||
        die "$sni does not answer over TLS 1.3 from here. Choose another site"
fi
install_sing_box
install -d -m 0700 "$DIR"

if [ ! -e "$DIR/link" ]; then
    if [ -z "$address" ]; then
        # The address this server reaches the internet from. No packet is sent.
        address=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p')
        case $address in
            ''|10.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[01].*|100.6[4-9].*|100.[7-9][0-9].*|100.1[01][0-9].*|100.12[0-7].*)
                die "this server does not know its public address. Add --address and the one your provider shows" ;;
        esac
    fi
    id=$("$BIN" generate uuid)
    pair=$("$BIN" generate reality-keypair)
    private=$(printf '%s\n' "$pair" | awk '/^PrivateKey/ { print $2 }')
    public=$(printf '%s\n' "$pair" | awk '/^PublicKey/ { print $2 }')
    short=$("$BIN" generate rand --hex 8)
    [ -n "$id" ] && [ -n "$private" ] && [ -n "$public" ] && [ -n "$short" ] || die "sing-box made no keys"
    umask 077
    # Through this server to the internet, and not into its own network or
    # its provider's.
    cat > "$DIR/config.json" <<EOF
{
  "log": { "level": "warn" },
  "dns": { "servers": [{ "type": "local", "tag": "local" }] },
  "inbounds": [{
    "type": "vless",
    "listen": "::",
    "listen_port": $port,
    "users": [{ "uuid": "$id", "flow": "xtls-rprx-vision" }],
    "tls": {
      "enabled": true,
      "server_name": "$sni",
      "reality": {
        "enabled": true,
        "handshake": { "server": "$sni", "server_port": 443 },
        "private_key": "$private",
        "short_id": ["$short"]
      }
    }
  }],
  "outbounds": [{ "type": "direct", "tag": "out" }],
  "route": {
    "default_domain_resolver": "local",
    "rules": [
      { "action": "resolve" },
      { "ip_is_private": true, "action": "reject" }
    ],
    "final": "out"
  }
}
EOF
    case $address in *:*) host="[$address]" ;; *) host=$address ;; esac
    printf '%s\n' "vless://$id@$host:$port?type=tcp&security=reality&pbk=$public&sid=$short&sni=$sni&fp=chrome&flow=xtls-rprx-vision#$name" > "$DIR/link"
else
    say "This server is set up already, so its keys stay. --new-keys starts over."
    port=$(sed -n 's/.*"listen_port": \([0-9]*\).*/\1/p' "$DIR/config.json")
fi
"$BIN" check -c "$DIR/config.json" || die "sing-box does not accept its settings"

# It runs as a user of its own that owns nothing, and is handed its settings.
cat > "$UNIT" <<EOF
[Unit]
Description=The far end of Beacon's remote server
After=network-online.target
Wants=network-online.target

[Service]
DynamicUser=yes
LoadCredential=config.json:$DIR/config.json
ExecStart=$BIN --disable-color run -c \${CREDENTIALS_DIRECTORY}/config.json
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectHome=yes
PrivateDevices=yes
Restart=on-failure
RestartSec=5
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
EOF
chmod 0644 "$UNIT"
systemctl daemon-reload
systemctl enable beacon-server.service >/dev/null 2>&1
systemctl restart beacon-server.service
sleep 2
systemctl is-active --quiet beacon-server.service ||
    die "it does not stay up. The log says why: journalctl -u beacon-server"
if command -v ufw >/dev/null && ufw status | grep -q '^Status: active'; then
    ufw allow "$port/tcp" >/dev/null
    say "Opened port $port in ufw."
fi

say ""
say "Ready. If your provider has a firewall of its own, open TCP port $port there."
say "Paste this link into Beacon, under Settings, Remote server. It is a key: keep it to yourself."
say ""
cat "$DIR/link"
