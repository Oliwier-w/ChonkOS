#!/bin/sh
set -e

# Parse the entire installation before executing any command from a pipe.
{
REPO_URL="https://oliwier-w.github.io/ChonkOS"
KEYRING_PATH="/usr/share/keyrings/chonkos.gpg"
SOURCES_PATH="/etc/apt/sources.list.d/chonkos.sources"
NFT_CONFIG="/etc/nftables.conf"
NFT_RULES="/usr/share/chonkos/nftables/default.nft"
SSH_RULE="/etc/nftables.d/10-admin-ssh.nft"

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

live_systemd() {
    [ "$(id -u)" -eq 0 ] &&
        [ -d /run/systemd/system ] &&
        [ "$(cat /proc/1/comm 2>/dev/null)" = systemd ] &&
        host_root=$(stat -Lc '%d:%i' /proc/1/root 2>/dev/null) &&
        [ "$host_root" = "$(stat -Lc '%d:%i' /)" ]
}

# Rename within the destination directory so readers never see partial files.
replace_file() {
    stage=$(mktemp -d "${2%/*}/.chonkos.XXXXXX") || return 1
    cp -a -- "$1" "$stage/file" || return 1
    mv -fT -- "$stage/file" "$2" || return 1
    rmdir -- "$stage" || return 1
    stage=
}

save_and_replace() {
    if [ -f "$2" ] && cmp -s -- "$1" "$2"; then
        return 0
    fi
    if [ -e "$2" ] || [ -L "$2" ]; then
        if [ ! -f "$2" ] && [ ! -L "$2" ]; then
            fail "Refusing to replace $2: expected a file or a symbolic link."
        fi
        cp -a -- "$2" "$tmp/$3.backup"
    fi
    cp -a -- "$1" "$tmp/$3.changed"
    replace_file "$1" "$2"
}

restore_file() {
    [ -f "$tmp/$2.changed" ] || return 0
    if [ -L "$1" ] || [ ! -f "$1" ] || ! cmp -s -- "$1" "$tmp/$2.changed" ||
        [ "$(stat -c '%a:%u:%g' -- "$1")" != "$(stat -c '%a:%u:%g' -- "$tmp/$2.changed")" ]; then
        printf 'Keeping %s because it differs from the installer version.\n' "$1" >&2
        return 1
    fi
    if [ -e "$tmp/$2.backup" ] || [ -L "$tmp/$2.backup" ]; then
        replace_file "$tmp/$2.backup" "$1"
    else
        rm -f -- "$1"
    fi
}

cleanup() {
    status=$?
    trap - 0
    trap '' INT TERM
    if [ -n "$stage" ]; then
        rm -f -- "$stage/file"
        rmdir -- "$stage" || true
    fi
    restored=true
    if [ "$bootstrap_pending" = true ]; then
        restore_file "$SOURCES_PATH" sources || restored=false
        restore_file "$KEYRING_PATH" keyring || restored=false
    fi
    if [ "$firewall_pending" = true ]; then
        if [ "$firewall_start_attempted" = true ]; then
            # The live ruleset was empty before activation. Remove only our table.
            nft delete table inet chonkos_filter >/dev/null 2>&1 || true
        fi
        restore_file "$NFT_CONFIG" nftables || restored=false
        if [ "$firewall_enable_attempted" = true ] && [ "$firewall_was_enabled" = false ]; then
            systemctl disable nftables.service >/dev/null 2>&1 || restored=false
        fi
    fi
    if [ "$restored" = true ]; then
        rm -rf -- "$tmp"
    else
        printf 'Rollback was incomplete. Backups are in %s.\n' "$tmp" >&2
        status=1
    fi
    exit "$status"
}

check_ssh() {
    connection_port=22
    if [ -n "${SSH_CONNECTION:-}" ]; then
        connection_port=$(printf '%s\n' "$SSH_CONNECTION" | awk 'NF == 4 { print $4 }')
    elif [ -n "${SSH_CLIENT:-}" ]; then
        connection_port=$(printf '%s\n' "$SSH_CLIENT" | awk 'NF == 3 { print $3 }')
    fi
    [ "$connection_port" = 22 ] || fail 'Cannot verify port 22 for the current SSH session. Configure nftables from a console.'
    if command -v sshd >/dev/null 2>&1; then
        ssh_config=$(sshd -T) || fail 'Cannot verify the OpenSSH configuration. Configure nftables from a console.'
        printf '%s\n' "$ssh_config" | awk '$1 == "port" { if ($2 != 22) exit 1; found=1 } END { if (!found) exit 1 }' ||
            fail 'OpenSSH is configured for a custom port. Configure nftables from a console.'
    fi
    listeners=$(ss -H -ltnp) || fail 'Cannot inspect SSH listeners.'
    printf '%s\n' "$listeners" | awk '/"(sshd(-session)?|dropbear)"/ && $4 !~ /:22$/ { exit 1 }' ||
        fail 'An SSH listener uses a custom port. Configure nftables from a console.'
    if systemctl is-active --quiet ssh.socket; then
        endpoints=$(systemctl show -p Listen --value ssh.socket) || fail 'Cannot verify the SSH socket.'
        printf '%s\n' "$endpoints" | awk '
            {
                for (i=1; i<=NF; i+=2) {
                    if ($i !~ /:22$/ || $(i+1) != "(Stream)") exit 1
                    found=1
                }
            }
            END { if (!found) exit 1 }
        ' || fail 'Cannot verify port 22 for every SSH socket listener. Configure nftables from a console.'
    fi
}

enable_firewall() {
    cat > "$tmp/nftables.conf" <<EOF
#!/usr/sbin/nft -f
include "$NFT_RULES"
EOF
    chmod 0644 "$tmp/nftables.conf"
    # Only the shipped port 22 rule is safe to enable without reviewing local rules.
    if [ ! -f "$SSH_RULE" ] || [ -L "$SSH_RULE" ] ||
        ! printf '%s\n' 'add rule inet chonkos_filter input tcp dport 22 accept' | cmp -s -- - "$SSH_RULE"; then
        fail "Cannot verify the administrative SSH rule in $SSH_RULE."
    fi
    for rule in /etc/nftables.d/*.nft; do
        [ "$rule" = "$SSH_RULE" ] || fail "Review local nftables rules before activation: $rule"
    done
    check_ssh
    unit=$(systemctl show -p FragmentPath --value nftables.service)
    case "$unit" in
        /usr/lib/systemd/system/nftables.service|/lib/systemd/system/nftables.service) ;;
        *) fail 'Cannot verify the packaged nftables service.' ;;
    esac
    drop_ins=$(systemctl show -p DropInPaths --value nftables.service)
    [ -z "$drop_ins" ] || fail 'Review the nftables service drop-ins before activation.'

    nft -c -f "$NFT_RULES"
    nft -c -f "$tmp/nftables.conf"

    if systemctl is-active --quiet nftables.service; then
        if cmp -s -- "$tmp/nftables.conf" "$NFT_CONFIG" &&
            systemctl is-enabled --quiet nftables.service; then
            return 0
        fi
        fail 'An existing nftables service is active. Review its configuration before applying ChonkOS rules.'
    fi
    tables=$(nft list tables) || fail 'Cannot inspect the active nftables ruleset.'
    [ -z "$tables" ] || fail 'The current nftables ruleset contains tables. Integrate ChonkOS rules manually.'
    [ ! -L "$NFT_CONFIG" ] || fail "Review the symbolic link $NFT_CONFIG before activation."
    if [ -e "$NFT_CONFIG" ] && ! cmp -s -- "$tmp/nftables.conf" "$NFT_CONFIG"; then
        conffiles=$(dpkg-query -W -f='${Conffiles}' nftables)
        stock_hash=$(printf '%s\n' "$conffiles" | awk '$1 == "/etc/nftables.conf" && NF == 2 { print $2 }')
        current_hash=$(md5sum -- "$NFT_CONFIG")
        [ "$stock_hash" = "${current_hash%% *}" ] ||
            fail "Review the local $NFT_CONFIG before activation."
    fi

    firewall_pending=true
    save_and_replace "$tmp/nftables.conf" "$NFT_CONFIG" nftables
    if systemctl is-enabled --quiet nftables.service; then firewall_was_enabled=true; fi
    firewall_enable_attempted=true
    systemctl enable nftables.service
    firewall_start_attempted=true
    systemctl start nftables.service
    firewall_pending=false
    echo 'ChonkOS nftables firewall enabled. New SSH connections are allowed on TCP port 22.'
}

dry=false
force=false
firewall=false
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry=true ;;
        --force) force=true ;;
        --with-firewall) firewall=true ;;
        -h|--help) echo 'Usage: install.sh [--dry-run] [--force] [--with-firewall]'; exit 0 ;;
        *) echo "Unknown option: $arg" >&2; exit 2 ;;
    esac
done
if [ "$dry" = false ] && [ "$(id -u)" -ne 0 ]; then
    fail 'Run as root or use --dry-run.'
fi
if [ "$force" = false ]; then
    # shellcheck source=/dev/null
    if [ -r /etc/os-release ]; then . /etc/os-release; fi
    if [ "${ID:-}" != chonkos ] && { [ "${ID:-}" != debian ] || [ "${VERSION_CODENAME:-}" != trixie ]; }; then
        fail 'Expected Debian trixie or ChonkOS. Use --force to override.'
    fi
    [ "$(dpkg --print-architecture)" = amd64 ] ||
        fail 'ChonkOS packages are built for amd64 only. Use --force to override.'
fi
if [ "$dry" = true ]; then
    echo "Would install $KEYRING_PATH, update $SOURCES_PATH if needed, update APT, install chonkos-core and run chonk doctor."
    if [ "$firewall" = true ]; then
        echo 'Would install nftables, verify SSH access on TCP port 22, and validate and enable the ChonkOS rules.'
    fi
    exit 0
fi

if [ "$firewall" = true ]; then
    live_systemd || fail 'Firewall activation requires the running host systemd instance.'
fi
mkdir -p /run/lock
exec 9>/run/lock/chonkos-install.lock
flock -n 9 || fail 'Another ChonkOS installer is running.'
tmp=$(mktemp -d)
stage=
bootstrap_pending=true
firewall_pending=false
firewall_start_attempted=false
firewall_enable_attempted=false
firewall_was_enabled=false
trap cleanup 0
trap 'exit 130' INT
trap 'exit 143' TERM

curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --connect-timeout 15 \
    "$REPO_URL/chonkos-archive-keyring.asc" -o "$tmp/key.asc"
gpg --batch --dearmor --output "$tmp/key.gpg" "$tmp/key.asc"
(cd "$tmp" && printf '%s  key.gpg\n' '14e1ad3fe4d8e5c60f2b961f8583e4bd175f50768b0a3b14b4c242084062edf4' | sha256sum --check --status) ||
    fail 'Unexpected ChonkOS repository key.'

cat > "$tmp/chonkos.sources" <<EOF
Types: deb
URIs: $REPO_URL
Suites: trixie
Components: main
Architectures: amd64
Signed-By: $KEYRING_PATH
EOF
chmod 0644 "$tmp/key.gpg" "$tmp/chonkos.sources"
mkdir -p "${KEYRING_PATH%/*}" "${SOURCES_PATH%/*}"
save_and_replace "$tmp/key.gpg" "$KEYRING_PATH" keyring
save_and_replace "$tmp/chonkos.sources" "$SOURCES_PATH" sources
apt-get -o APT::Update::Error-Mode=any update || fail 'APT update failed. Restoring the previous bootstrap files.'
apt-get install -y chonkos-core || fail 'Package installation failed. Restoring the previous bootstrap files.'
if [ "$firewall" = true ]; then
    if [ "$(dpkg-query -W -f='${Status}' nftables 2>/dev/null || true)" != 'install ok installed' ] ||
        ! command -v ss >/dev/null 2>&1; then
        apt-get install -y --no-upgrade --no-install-recommends nftables iproute2 ||
            fail 'Firewall package installation failed. Restoring the previous bootstrap files.'
    fi
fi
bootstrap_pending=false
if [ "$firewall" = true ]; then enable_firewall; fi
chonk doctor || echo 'chonk doctor reported a problem; run it manually for details.' >&2
echo 'ChonkOS installed. Log in again to load chonkos-shell.'
} </dev/null
