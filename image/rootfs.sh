#!/bin/bash
# runs inside the build container (see build.sh). installs an aarch64 fedora
# root with dnf and turns it into the files the stick carries.
#   rootfs.sh payload <minimal|kde>
#   rootfs.sh live tui
set -euo pipefail

kind=$1 variant=$2
src=/src/installer
out=/work/out
root=/work/roots/$kind-$variant
excl='kernel,kernel-core,kernel-modules,kernel-modules-core,kernel-modules-extra,kernel-modules-internal,kernel-devel,kernel-devel-matched,kernel-uki-virt,kernel-uki-virt-addons,libfprint,libfprint-devel'

# binfmt_misc is per user namespace since linux 6.7, so this registration is
# private to the container and goes away with it. the F flag keeps qemu open,
# which is what makes it work inside the chroot dnf uses.
mountpoint -q /proc/sys/fs/binfmt_misc || mount -t binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] || printf '%s' ':qemu-aarch64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-aarch64-static:F' > /proc/sys/fs/binfmt_misc/register

pkgs() { grep -v -e '^#' -e '^$' "$@"; }

mount_api() {
    mkdir -p "$root"/{proc,sys,dev}
    mount -t proc proc "$root/proc"
    mount --rbind /sys "$root/sys"
    mount --rbind /dev "$root/dev"
}
umount_api() {
    umount -R "$root/proc" "$root/sys" "$root/dev" 2> /dev/null || true
}
trap umount_api EXIT

in_root() { chroot "$root" "$@"; }

dnf_root() {
    dnf -y --installroot="$root" --forcearch=aarch64 --releasever=45 --use-host-config \
        --repofrompath=quartz,file:///repo/fedora-45/aarch64 \
        --setopt=quartz.gpgcheck=0 --setopt=quartz.priority=90 \
        --setopt=fedora.excludepkgs="$excl" --setopt=updates.excludepkgs="$excl" \
        --setopt=keepcache=1 --setopt=cachedir=/work/dnf-cache "$@"
}

# things a root built here shouldn't carry onto someone's disk
clean_root() {
    umount_api
    # files only under /var/log and /var/cache: the directories there belong to
    # packages. a service that has to make its own again gets it with /var/log's
    # selinux label, and the next one to need it is refused (tuned-ppd was).
    find "$root"/var/cache "$root"/var/log -mindepth 1 ! -type d -delete
    rm -rf "$root"/tmp/* "$root"/run/* "$root"/var/tmp/*
    rm -f "$root"/etc/resolv.conf "$root"/var/lib/systemd/random-seed "$root"/etc/ssh/ssh_host_*
    : > "$root/etc/machine-id"
}

kver() { ls "$root/usr/lib/modules" | head -1; }

mkdir -p "$out" /work/roots
rm -rf "$root"
mkdir -p "$root"

case "$kind" in
payload)
    mount_api
    dnf_root install $(pkgs "$src/image/packages-payload-$variant.txt")
    k=$(kver)

    # the lists the front ends offer have to match what this system has
    in_root localedef --list-archive | sed -n 's/\.utf8$/.UTF-8/p' | sort -u > /work/locales.txt
    python3 "$src/backend/quartz-install" make-lists --root "$root" --locales /work/locales.txt > "$out/lists-$variant.json"

    # the tool stays on the installed system for adding firmware later
    install -D -m 755 "$src/backend/quartz-install" "$root/usr/local/sbin/quartz-install"
    install -D -m 644 /ref/gentoo/usr/local/lib/googlebook/ath12k-board2.py "$root/usr/local/share/quartz-installer/ath12k-board2.py"

    # the installer runs kernel-install on the target, which makes the boot
    # entry, the initramfs and the copies in /boot for that machine's id.
    # what the package scripts made here belongs to no machine.
    rm -rf "$root"/boot/* "$root"/boot/.vmlinuz* 2> /dev/null || true
    clean_root

    size=$(du -sxb "$root" | cut -f1)
    rm -f "$out/payload-$variant.squashfs"
    mksquashfs "$root" "$out/payload-$variant.squashfs" -comp zstd -Xcompression-level 15 -b 1M -noappend -quiet
    cat > "$out/payload-$variant.json" <<EOT
{"name": "$variant", "kernel": "$k", "size_bytes": $size, "fedora": "45"}
EOT
    ;;
live)
    mount_api
    dnf_root --setopt=install_weak_deps=False install $(pkgs "$src/image/packages-live.txt")
    k=$(kver)

    cp -a "$src/image/live-files/." "$root/"
    install -D -m 755 "$src/backend/quartz-install" "$root/usr/bin/quartz-install"
    install -D -m 644 /ref/gentoo/usr/local/lib/googlebook/ath12k-board2.py "$root/usr/share/quartz-installer/ath12k-board2.py"
    install -D -m 644 /ref/out/vbmeta.img "$root/usr/share/quartz-installer/vbmeta.img"
    if [ -x "$src/tui/quartz-install-tui" ]; then
        mkdir -p "$root/usr/share/quartz-installer/tui"
        # build trees and screenshots stay behind
        tar -C "$src/tui" --exclude=./target --exclude=./shots --exclude=./src --exclude=./tests --exclude=./mock -cf - . |
            tar -C "$root/usr/share/quartz-installer/tui" --no-same-owner -xf -
        ln -sf ../share/quartz-installer/tui/quartz-install-tui "$root/usr/bin/quartz-install-tui"
    fi
    in_root systemctl enable NetworkManager.service quartz-installer.service > /dev/null
    # the front end has the laptop's screen. the other consoles keep a login prompt.
    in_root systemctl mask systemd-firstboot.service getty@tty1.service > /dev/null
    # root has no password: it's an installer, and the shell is the way out when something goes wrong
    sed -i 's/^root:[^:]*:/root::/' "$root/etc/shadow"

    # not hostonly: this is built in a container and has to start on the laptop
    # and in a virtual machine
    in_root dracut --force --no-hostonly --no-hostonly-cmdline --add dmsquash-live \
        --omit "plymouth nfs iscsi lunmask multipath" --zstd --kver "$k" /boot/initramfs-live.img
    install -m 644 "$root/usr/lib/modules/$k/vmlinuz" "$out/live-$variant-vmlinuz"
    install -m 644 "$root/boot/initramfs-live.img" "$out/live-$variant-initramfs.img"
    # the live root follows this file as a second archive, and the kernel only
    # recognises an uncompressed cpio that starts on a 4 byte boundary
    truncate -s %4 "$out/live-$variant-initramfs.img"
    echo "$k" > "$out/live-$variant-kver"
    rm -rf "$root"/boot/* "$root"/boot/.vmlinuz* 2> /dev/null || true
    clean_root

    # the whole live root travels as a second initrd, so the running installer
    # never depends on the stick staying readable
    stage=/work/live-stage-$variant
    rm -rf "$stage"; mkdir -p "$stage"
    mksquashfs "$root" "$stage/squashfs.img" -comp zstd -Xcompression-level 15 -b 1M -noappend -quiet
    (cd "$stage" && echo squashfs.img | cpio -o -H newc --quiet > "$out/live-$variant-root.cpio")
    rm -rf "$stage"
    ;;
esac
ls -l "$out"
