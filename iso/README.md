# ChonkOS amd64 live ISO

On an amd64 Linux host with Docker, extract the `checked-packages` workflow artifact from the same revision into `debs/` at the repository root. The build selects the seven Sway stack packages from that directory. It fetches Debian dependencies from a dated trixie snapshot. Use the same package bytes, builder image, revision and source timestamp for repeat builds.

```sh
mkdir -p output
docker run --rm --privileged \
  -e SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" \
  -v "$PWD/iso:/iso:ro" -v "$PWD/debs:/debs:ro" -v "$PWD/output:/output" \
  -w /output debian:trixie bash -euc '
    apt-get update
    apt-get install -y live-build
    bash /iso/build.sh --debs-dir /debs
    sha256sum --strict -c SHA256SUMS
  '
```

## QEMU smoke test

On Debian 13, run these Bash commands from the repository root. The temporary directory holds a disposable installation disk and writable UEFI variables.

```bash
sudo apt-get install qemu-system-x86 qemu-system-gui qemu-utils ovmf
vm=$(mktemp -d)
cp /usr/share/OVMF/OVMF_VARS_4M.fd "$vm/vars.fd"
qemu-img create -f qcow2 "$vm/disk.qcow2" 32G
guest=(qemu-system-x86_64 -machine q35,accel=kvm:tcg -m 4096 -smp 2
  -display gtk,gl=on -device virtio-vga-gl -nic user,model=virtio-net-pci
  -drive "if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd"
  -drive "if=pflash,format=raw,file=$vm/vars.fd"
  -drive "if=virtio,format=qcow2,file=$vm/disk.qcow2")
"${guest[@]}" -boot once=d -cdrom output/chonkos-1.0.0-amd64.iso
```

Confirm Sway starts as `live`. Press Super+D to open the application launcher, select **Install ChonkOS**, install to the virtual disk and shut down. Run `"${guest[@]}"` to boot the installed disk. Log in through tuigreet with the account created during installation and check that Sway starts. Run `dpkg-query -W live-config calamares` to check package removal.

For a legacy BIOS live boot, run:

```sh
qemu-system-x86_64 -m 4096 -smp 2 -display gtk,gl=on -device virtio-vga-gl -boot d \
  -cdrom output/chonkos-1.0.0-amd64.iso
```
