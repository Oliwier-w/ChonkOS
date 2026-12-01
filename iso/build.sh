#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 || $1 != --debs-dir || ! -d $2 ]]; then
    echo "Usage: bash iso/build.sh --debs-dir DIRECTORY" >&2
    exit 2
fi
debs=$(realpath "$2")
config=$(dirname "$(realpath "$0")")/config
output=$PWD
version=${VERSION:-1.0.0}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1796083200}
export LC_ALL=C TZ=UTC
snapshot=http://snapshot.debian.org/archive/debian/20261129T000000Z
work=$(mktemp -d)
cd "$work"
cp -R "$config" .
# live-build refreshes APT after its chroot hooks. Enable the branch's
# update source only after that refresh, before the filesystem is packed.
source_file=etc/apt/sources.list.d/chonkos.sources
printf 'Enabled: no\n' >> "config/includes.chroot_after_packages/$source_file"
mkdir -p config/packages.chroot
while IFS= read -r package; do
    [[ $package == chonkos-* ]] || continue
    matches=("$debs/${package}_"*.deb)
    if [[ ${#matches[@]} != 1 || ! -f ${matches[0]} ]]; then
        echo "Expected exactly one $package archive in $debs" >&2
        exit 1
    fi
    [[ $(dpkg-deb -f "${matches[0]}" Package) == "$package" ]]
    cp "${matches[0]}" config/packages.chroot/
done < config/package-lists/chonkos.list.chroot
chmod +x config/hooks/live/*.hook.chroot config/includes.binary/live/config-hooks/*
lb config --distribution trixie --architecture amd64 --binary-image iso-hybrid \
    --bootloaders 'syslinux grub-efi' --debian-installer none \
    --archive-areas 'main non-free-firmware' --apt-recommends false \
    --mirror-bootstrap "$snapshot" --mirror-chroot "$snapshot" \
    --mirror-binary "$snapshot" --security false --updates false --apt-indices false \
    --firmware-chroot false --firmware-binary false \
    --bootappend-live 'boot=live components username=live hostname=chonkos live-config.nottyautologin live-config.hooks=medium'
lb bootstrap
lb chroot
sed -i '/^Enabled: no$/d' "chroot/$source_file"
# Restore the regular Debian mirror for users of the live session.
sed -i "s|$snapshot|http://deb.debian.org/debian|g" chroot/etc/apt/sources.list
lb binary
image="chonkos-$version-amd64.iso"
mv live-image-amd64.hybrid.iso "$output/$image"
cd "$output"
sha256sum "$image" > SHA256SUMS
# A failed build can leave mounts behind. Remove only a completed build tree.
rm -rf -- "$work"
