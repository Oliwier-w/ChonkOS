#!/bin/sh
set -e

export DEBIAN_FRONTEND=noninteractive
mode=${1:-}
core='chonkos-core chonkos-system chonkos-shell chonkos-tools chonkos-branding chonkos-archive-keyring'
set --
for package in $core; do
    count=0
    for deb in /debs/"${package}"_*.deb; do
        test -f "$deb"
        count=$((count + 1))
        set -- "$@" "$deb"
    done
    test "$count" -eq 1
done
apt-get update
purge() {
    for package in $core; do set -- "$@" "$package"; done
    apt-get purge -y "$@"
    apt-get autoremove --purge -y
    diversions=$(dpkg-divert --list)
    if printf '%s\n' "$diversions" | grep -qi chonkos; then
        echo "$diversions" >&2
        exit 1
    fi
    grep -Fxq ID=debian /etc/os-release
}

case "$mode" in
core)
    # The normal installer provisions this source. These tests use local packages.
    cat > /etc/apt/sources.list.d/chonkos.sources <<'EOF'
Types: deb
URIs: https://oliwier-w.github.io/ChonkOS
Suites: trixie
Components: main
Architectures: amd64
Signed-By: /usr/share/keyrings/chonkos.gpg
Enabled: no
EOF
    apt-get install -y --no-install-recommends "$@"
    ! dpkg -s python3 >/dev/null 2>&1 || { echo 'Unexpected python3 installation' >&2; exit 1; }
    ! dpkg -s perl >/dev/null 2>&1 || { echo 'Unexpected perl installation' >&2; exit 1; }
    for field in ID=chonkos ID_LIKE=debian VERSION_CODENAME=trixie; do
        grep -Fxq "$field" /etc/os-release
    done
    for tool in chonk scale nap whisker seal; do
        "$tool" --version
    done
    apt-get install -y --no-install-recommends dpkg-dev jq nftables
    dpkg-vendor --derives-from Debian
    dpkg-vendor --vendor ChonkOS --derives-from Debian
    # A container can lack host services and swap, which doctor reports with exit 1.
    status=0
    chonk doctor --json >/tmp/doctor.json || status=$?
    test "$status" -le 1
    jq -es 'length == 1 and (.[0] | .chonkos and .apt_sources and .keyring and .dpkg_parent_debian and .id_like_debian and has("failed_units"))' /tmp/doctor.json
    chonk mood --waybar > /tmp/mood.json
    test "$(wc -l < /tmp/mood.json)" -eq 1
    jq -es 'length == 1 and (.[0] | .text == "CHONK" and (.tooltip | type == "string") and (.alt as $state | .class == ["chonky", "state-\($state)"]))' /tmp/mood.json
    chonk card --json | jq -e '.schema_version == 1 and has("timestamp")'
    whisker drift --json | jq -e '.status == "uninitialized"'
    nap dive status --json | jq -e '.status == "disabled"'
    rules=/usr/share/chonkos/nftables/default.nft
    for proto in tcp udp; do
        grep -Eq "^[[:space:]]*set chonkos_leases_${proto}[[:space:]]*[{]" "$rules"
    done
    mkdir -p /etc/nftables.d
    nft -c -f "$rules"
    nft -f "$rules"
    nft add element inet chonkos_filter chonkos_leases_tcp '{ 54321 timeout 1h }'
    nft -f "$rules"
    nft get element inet chonkos_filter chonkos_leases_tcp '{ 54321 }'
    chain=$(nft -j -n list chain inet chonkos_filter input)
    printf '%s\n' "$chain" | jq -e '
        any(.nftables[]; .chain.policy == "drop") and
        ([.nftables[].rule.expr[]? | .match? | select(.left.payload.field == "dport" and .right == 22)] | length == 1)
    '
    nft delete table inet chonkos_filter
    HOME=$(mktemp -d)
    export HOME
    unset XDG_CONFIG_HOME
    config=$HOME/.config/chonkos
    override=$config/overrides/sway/99-test.conf
    mkdir -p "${override%/*}"
    printf '# Preserve this override\n' > "$override"
    sha256sum "$override" >/tmp/override.sha256
    chonk apply --dry-run --json | jq -e '.dry_run and (.files | length == 8)'
    test ! -e "$config/generated"
    chonk init --json | jq -e '(.dry_run | not) and (.files | length == 8)'
    test -f "$config/chonk.toml"
    test -f "$config/generated/sway-colors.conf"
    sha256sum -c /tmp/override.sha256
    purge
    ;;
desktop)
    apt-get install -y "$@" /debs/chonkos-desktop_*.deb
    dpkg-query -S /etc/greetd/config.toml | grep -Fx 'greetd: /etc/greetd/config.toml'
    for file in /etc/greetd/chonkos.toml /usr/lib/tmpfiles.d/chonkos-tuigreet.conf /usr/lib/systemd/system/greetd.service.d/90-chonkos.conf; do
        test -f "$file"
    done
    grep -F 'ChonkOS ' /etc/greetd/chonkos.toml
    for wrapper in sway-session waybar-launch foot-launch fuzzel-launch mako-launch file-view; do
        test -x "/usr/libexec/chonkos/$wrapper"
    done
    /var/lib/dpkg/info/chonkos-desktop.postinst configure
    purge chonkos-desktop
    ;;
x11)
    apt-get install --dry-run "$@" /debs/chonkos-desktop-x11_*.deb
    ;;
upgrade)
    apt-get install -y --no-install-recommends ca-certificates dpkg-dev jq
    install -m 0644 /chonkos.gpg /usr/share/keyrings/chonkos-upgrade.gpg
    cat > /etc/apt/sources.list.d/chonkos.sources <<'EOF'
Types: deb
URIs: https://oliwier-w.github.io/ChonkOS
Suites: trixie
Components: main
Architectures: amd64
Signed-By: /usr/share/keyrings/chonkos-upgrade.gpg
EOF
    apt-get update -o APT::Update::Error-Mode=any

    install_baseline() {
        set --
        for package in $core; do set -- "$@" "$package=0.5.1"; done
        apt-get install -y --no-install-recommends "$@"
        for package in $core; do
            test "$(dpkg-query -W -f='${Version}' "$package")" = 0.5.1
        done
    }
    install_baseline
    export HOME
    HOME=$(mktemp -d)
    unset XDG_CONFIG_HOME
    override=$HOME/.config/chonkos/overrides/sway/99-upgrade.conf
    mkdir -p "${override%/*}"
    printf '# Preserve this override across upgrades\n' > "$override"
    sha256sum "$override" > /tmp/upgrade-override.sha256
    expected_version=$(dpkg-deb -f "$1" Version)
    dpkg --compare-versions "$expected_version" gt 0.5.1
    for archive do
        test "$(dpkg-deb -f "$archive" Version)" = "$expected_version"
    done
    # Use the local archives even when their version is already published.
    printf 'Enabled: no\n' >> /etc/apt/sources.list.d/chonkos.sources
    apt-get update -o APT::Update::Error-Mode=any
    apt-get install -y --no-install-recommends "$@"
    sha256sum -c /tmp/upgrade-override.sha256
    for tool in chonk scale nap whisker seal; do
        test "$("$tool" --version)" = "$tool $expected_version"
    done

    json_contract() {
        jq -es 'length == 1 and (.[0] |
            type == "object" and .schema_version == 1 and
            (.timestamp | sub("\\.[0-9]+Z$"; "Z") | fromdateiso8601 | type == "number"))' "$1"
    }
    doctor_status=0
    chonk doctor --json > /tmp/doctor.json || doctor_status=$?
    test "$doctor_status" -le 1
    scale pkg --weight --json > /tmp/weight.json
    whisker shield status --json > /tmp/shield.json
    # This container has no systemd manager. Supply the read-only status calls.
    mkdir /tmp/status-bin
    cat > /tmp/status-bin/systemctl <<'EOF'
#!/bin/sh
set -e
case "$*" in
    get-default) echo multi-user.target ;;
    'is-active --quiet greetd.service'|'is-active --quiet chonkos-tty-dash@tty1.service') exit 3 ;;
    *) exit 2 ;;
esac
EOF
    chmod 0755 /tmp/status-bin/systemctl
    PATH="/tmp/status-bin:$PATH" chonk mode status --json > /tmp/mode.json
    for report in doctor weight shield mode; do json_contract "/tmp/$report.json"; done
    jq -e 'has("failed_units") and has("shield_pending")' /tmp/doctor.json
    jq -e '(.packages | length > 0) and (.total_installed_bytes > 0)' /tmp/weight.json
    jq -e 'has("pending") and .pending == null' /tmp/shield.json
    jq -e '.default_target == "multi-user.target" and (.drift | type == "boolean")' /tmp/mode.json
    chonk mood --waybar > /tmp/mood.json
    jq -es 'length == 1 and (.[0] | .text == "CHONK" and (.tooltip | type == "string"))' /tmp/mood.json
    ;;
*)
    echo 'Expected core, desktop, x11, or upgrade' >&2
    exit 2
    ;;
esac
