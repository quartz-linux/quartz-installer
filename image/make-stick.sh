#!/bin/bash
# puts the pieces from installer/work/out together into the stick image:
#   1-6  the android boot partitions the firmware reads, holding the rescue
#        loader (loader/), which lists boot entries and kexecs the chosen one
#   7    gb-install, ext4: the installer's boot entry, kernel, initramfs, live
#        root, and the system image that gets installed. only ever read.
#   8    gb-store, ext4: backups and firmware bundles. 64 MiB here, the
#        backend grows it to the end of whatever stick the image lands on.
# no root needed.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
top=$(cd "$here/../.." && pwd)
work=$top/quartz-installer/work
out=$work/out
PAYLOAD=${PAYLOAD:-minimal}
VARIANT=tui
img=$out/quartz-install-$VARIANT-$PAYLOAD.img
ref=$top/../ref/hp-googlebook-linux
loader=$top/quartz-loader

for f in "$out/payload-$PAYLOAD.squashfs" "$out/live-$VARIANT-root.cpio" "$loader/out/boot.img"; do
    [ -f "$f" ] || { echo "$f is missing: run the earlier build stages (and loader/build.sh)" >&2; exit 1; }
done

stage=$work/stick-stage
rm -rf "$stage"
mkdir -p "$stage"/{boot,media/loader/entries,media/installer,media/payload,store/firmware,store/backups}

# the loader's default is the installed system's saved entry. on this stick it
# has to be the installer, so its init gets one more line. if loader/init
# changes shape this stops rather than build a stick with the wrong default.
[ "$(grep -c $'^\tselected=1$' "$loader/init")" = 1 ] || { echo "loader/init changed, the default-entry line can't be placed" >&2; exit 1; }
sed $'/^\tselected=1$/i\\\t[ -s /etc/loader/default-id ] \\&\\& cp /etc/loader/default-id /run/saved' "$loader/init" > "$stage/boot/init"
echo quartz-installer > "$stage/boot/default-id"
# the two files ride in a second archive after the loader's own initramfs: the
# kernel unpacks them in order and the later /init replaces the earlier one.
# that way the loader's build is used exactly as it is.
cat > "$stage/boot/extra.list" <<EOT
file /init $stage/boot/init 0755 0 0
file /etc/loader/default-id $stage/boot/default-id 0644 0 0
EOT
"$ref/src/build-arm64/usr/gen_init_cpio" "$stage/boot/extra.list" > "$stage/boot/extra.cpio"
cp "$loader/out/loader.cpio" "$stage/boot/loader.cpio"
truncate -s %4 "$stage/boot/loader.cpio"
cat "$stage/boot/extra.cpio" >> "$stage/boot/loader.cpio"
# kept beside the image so the loader step can be tried in an emulator (run-tests.py loader)
cp "$stage/boot/loader.cpio" "$out/stick-loader.cpio"
python3 -I "$ref/tools/mkimages.py" init_boot --ramdisk "$stage/boot/loader.cpio" -o "$stage/boot/init_boot.img" > /dev/null
for p in boot vendor_boot dtbo vbmeta; do cp "$loader/out/$p.img" "$stage/boot/"; done

m=$stage/media
cp "$out/live-$VARIANT-vmlinuz" "$m/installer/vmlinuz"
cp "$out/live-$VARIANT-initramfs.img" "$m/installer/initramfs.img"
cp "$out/live-$VARIANT-root.cpio" "$m/installer/liveroot.cpio"
cp "$out/payload-$PAYLOAD.squashfs" "$m/payload/rootfs.squashfs"
cp "$out/payload-$PAYLOAD.json" "$m/payload/payload.json"
cp "$out/lists-$PAYLOAD.json" "$m/payload/lists.json"
# the package repository, so the owner can add or reinstall its packages offline
cp -r "$top/quartz-support/packaging/repo/fedora-45/aarch64" "$m/payload/repo"

# the live root is inside the initramfs, so nothing has to find the stick
# again after the loader. selinux=0: the live root carries no labels.
# quiet and audit=0: kernel and audit lines printed on the console land on top of
# the front end and scroll it.
live="root=live:/squashfs.img rd.live.overlay.overlayfs=1 selinux=0 console=tty0 fbcon=font:TER16x32 quiet loglevel=3 audit=0"
entry() {
    printf 'title %s\nversion %s\nlinux /installer/vmlinuz\ninitrd /installer/initramfs.img /installer/liveroot.cpio\noptions %s\n' "$2" "$3" "$4" \
        > "$m/loader/entries/$1.conf"
}
# the firmware's framebuffer needs no gpu firmware. the display driver is kept
# away from it, and with no driver holding the panel's supply the regulator
# core has to be told not to switch it off (the loader kernel does the same).
entry quartz-installer "Install Fedora" 9999.2 "$live modprobe.blacklist=msm regulator_ignore_unused"
entry quartz-installer-drm "Install Fedora (with the display driver)" 9999.1 "$live"

mib() { echo $(( ($(du -sb "$1" | cut -f1) + 1048575) / 1048576 )); }
media_mib=$(( $(mib "$m") * 108 / 100 + 64 ))
fakeroot mke2fs -q -t ext4 -L gb-install -m 0 -d "$m" "$stage/media.ext4" "${media_mib}M"
fakeroot mke2fs -q -t ext4 -L gb-store -d "$stage/store" "$stage/store.ext4" 64M

rm -f "$img"
truncate -s $(( 1 + 4 + 8 + 32 + 64 + 8 + 4 + media_mib + 64 + 1 ))M "$img"
# types and the vbmeta attributes as in tools/make-usb-image.sh
linux=0FC63DAF-8483-4772-8E79-3D69D8477DE4
sfdisk --quiet "$img" <<EOT
label: gpt
size=4MiB, type=88434509-D9D1-487D-B82C-15EF964CBD4B, name="vbmeta_a", attrs="GUID:48,49,50,51,56"
size=8MiB, type=$linux, name="init_boot_a"
size=32MiB, type=$linux, name="vendor_boot_a"
size=64MiB, type=FE3A2A5D-4F32-41A7-B725-ACCC3285A309, name="boot_a"
size=8MiB, type=$linux, name="dtbo_a"
size=4MiB, type=$linux, name="misc"
size=${media_mib}MiB, type=$linux, name="gb-install"
size=64MiB, type=$linux, name="gb-store"
EOT
put() {
    start=$(sfdisk --dump "$img" | sed -n "s/.*start= *\([0-9]*\).*name=\"$1\".*/\1/p")
    dd if="$2" of="$img" bs=1M seek=$((start / 2048)) conv=notrunc,sparse status=none
}
put vbmeta_a "$stage/boot/vbmeta.img"
put init_boot_a "$stage/boot/init_boot.img"
put vendor_boot_a "$stage/boot/vendor_boot.img"
put boot_a "$stage/boot/boot.img"
put dtbo_a "$stage/boot/dtbo.img"
put gb-install "$stage/media.ext4"
put gb-store "$stage/store.ext4"
rm -rf "$stage"
sfdisk --dump "$img" | grep name=
ls -l "$img"
