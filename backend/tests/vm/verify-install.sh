#!/bin/bash
# run on the live system after an install: looks at what's on the disk and
# prints one PASS or FAIL line per fact.
#   verify-install.sh <disk> <user> <hostname> <quiet|loud> <firmware: yes|no>
disk=$1 user=$2 host=$3 profile=$4 fw=$5
fails=0
check() { if eval "$2" > /tmp/check.out 2>&1; then echo "PASS $1"; else echo "FAIL $1"; sed 's/^/     /' /tmp/check.out | head -5; fails=$((fails + 1)); fi; }
part() { lsblk -nrpo PATH,PARTLABEL "$disk" | awk -v l="$1" '$2 == l {print $1}'; }
xattr() { python3 -c 'import os,sys; print(os.getxattr(sys.argv[1], "security.selinux", follow_symlinks=False).decode().strip("\0"))' "$1"; }

t=/mnt/t
# the kernel the stick's system image was built with, whatever its release tag is
media=$(findmnt -rno TARGET LABEL=gb-install | head -1)
[ -n "$media" ] || { media=/mnt/media; mkdir -p $media; mount -o ro,noload LABEL=gb-install $media; }
want=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["kernel"])' $media/payload/payload.json)
mkdir -p $t
sfdisk --dump "$disk" | sed 's/uuid=[^,]*, //'
# a loop device attached a moment ago may not have its labels in udev yet
udevadm settle
names=$(sfdisk --dump "$disk" | sed -n 's/.*name="\([^"]*\)".*/\1/p' | tr '\n' ' ')
check "partition names and order" '[ "$names" = "vbmeta_a init_boot_a vendor_boot_a boot_a dtbo_a misc boot root " ]'
check "partition sizes (4 8 32 64 8 4 2048 MiB)" 's=$(for n in 1 2 3 4 5 6 7; do echo $(($(blockdev --getsize64 ${disk}p$n) / 1048576)); done | tr "\n" " "); echo "$s"; [ "$s" = "4 8 32 64 8 4 2048 " ]'
check "vbmeta_a type and slot attributes" 'sfdisk --dump "$disk" | grep vbmeta_a | grep -q "type=88434509-D9D1-487D-B82C-15EF964CBD4B.*GUID:48,49,50,51,56"'
check "boot_a type" 'sfdisk --dump "$disk" | grep "name=\"boot_a\"" | grep -q FE3A2A5D-4F32-41A7-B725-ACCC3285A309'
check "/boot is ext4, root is btrfs" '[ "$(blkid -s TYPE -o value $(part boot))" = ext4 ] && [ "$(blkid -s TYPE -o value $(part root))" = btrfs ]'
mount -o subvol=root "$(part root)" $t && mount "$(part boot)" $t/boot && mount -o subvol=home "$(part root)" $t/home
check "btrfs subvolumes root and home" '[ "$(btrfs subvolume list $t | awk "{print \$NF}" | sort | tr "\n" " ")" = "home root " ]'
ru=$(blkid -s UUID -o value "$(part root)") bu=$(blkid -s UUID -o value "$(part boot)")
cat $t/etc/fstab
check "fstab names the new filesystems" 'grep -q "^UUID=$ru / btrfs subvol=root" $t/etc/fstab && grep -q "^UUID=$bu /boot ext4" $t/etc/fstab && grep -q "^UUID=$ru /home btrfs subvol=home" $t/etc/fstab'
mid=$(cat $t/etc/machine-id)
kver=$(ls $t/usr/lib/modules | head -1)
check "machine-id is set" '[ ${#mid} = 32 ]'
ls -la $t/boot $t/boot/loader/entries
entry=$t/boot/loader/entries/$mid-$kver.conf
cat "$entry"
check "boot entry for $kver" '[ -f "$entry" ] && grep -q "^linux /vmlinuz-$kver" "$entry" && [ -s $t/boot/vmlinuz-$kver ]'
check "entry options: root by uuid, subvol=root, nothing from the stick" 'grep "^options" "$entry" | grep -q "root=UUID=$ru ro rootflags=subvol=root" && ! grep -q -e "live:" -e "selinux=0" "$entry"'
check "initramfs is there" '[ -s $t/boot/initramfs-$kver.img ]'
check "initramfs leaves out the adsp loader (quartz dracut config)" '! chroot $t lsinitrd /boot/initramfs-$kver.img | grep -q "qcom_q6v5_pas.ko"'
check "initramfs has the nvme driver and the board's pcie phy (btrfs is built in)" 'chroot $t lsinitrd /boot/initramfs-$kver.img > /tmp/lsinitrd.out; grep -q "/nvme.ko" /tmp/lsinitrd.out && grep -q "phy-qcom-qmp-pcie.ko" /tmp/lsinitrd.out'
grep -a -v '^#*$' $t/boot/grub2/grubenv | head -4
check "grubenv: 1024 bytes, saved_entry is the new kernel" '[ "$(stat -c %s $t/boot/grub2/grubenv)" = 1024 ] && grep -q "^saved_entry=$mid-$kver$" $t/boot/grub2/grubenv'
check "installer's dracut override is gone" '[ ! -e $t/etc/dracut.conf.d/99-quartz-install.conf ]'
for p in boot init_boot vendor_boot dtbo; do
    check "${p}_a holds the quartz-boot image" 'cmp -n $(stat -c %s $t/usr/share/quartz-boot/$p.img) $t/usr/share/quartz-boot/$p.img $(part ${p}_a)'
done
check "vbmeta_a holds vbmeta.img" 'cmp -n $(stat -c %s /usr/share/quartz-installer/vbmeta.img) /usr/share/quartz-installer/vbmeta.img $(part vbmeta_a)'
check "misc is empty" 'cmp -n 4194304 /dev/zero $(part misc)'
check "hostname" '[ "$(cat $t/etc/hostname)" = "$host" ]'
check "time zone" '[ "$(readlink $t/etc/localtime)" = ../usr/share/zoneinfo/Australia/Sydney ]'
check "locale and keymap" 'grep -q "^LANG=en_AU.UTF-8" $t/etc/locale.conf && grep -q "^KEYMAP=us" $t/etc/vconsole.conf'
check "user exists, is in wheel, has a home" 'grep -q "^$user:" $t/etc/passwd && grep "^wheel:" $t/etc/group | grep -q "$user" && [ -d $t/home/$user ]'
check "user has the sha512 hash, root is locked" 'grep -q "^$user:[$]6[$]" $t/etc/shadow && grep -q "^root:[!]" $t/etc/shadow'
check "speaker profile: $profile" '[ "$(chroot $t quartz-speaker-profile)" = "$profile" ] && [ "$(cat $t/etc/quartz-speaker-profile 2> /dev/null || echo quiet)" = "$profile" ]'
check "quartz packages and kernel installed" 'chroot $t rpm -q quartz quartz-boot quartz-config quartz-release kernel-core alloyd && [ "$(chroot $t rpm -q kernel-core)" = "kernel-core-$want" ]'
check "repo file and dnf override" '[ -f $t/etc/yum.repos.d/quartz.repo ] && [ -f $t/usr/share/dnf5/repos.override.d/50-quartz.repo ]'
check "preset services enabled" 'for u in alloyd.service quartz-thermal.service; do [ -L $t/etc/systemd/system/multi-user.target.wants/$u ] || exit 1; done; [ -L $t/etc/systemd/system/timers.target.wants/quartz-usb-power.timer ]'
q=$t/usr/lib/firmware/qcom/x1e80100/google/quartz
if [ "$fw" = yes ]; then
    ls $q
    check "device firmware files installed" 'for f in adsp.mdt adsp.b00 cdsp.mdt battmgr.jsn gen70500_zap.mbn vpu30_4v.mbn kiwi/amss.bin; do [ -s $q/$f ] || { echo "$f missing"; exit 1; }; done'
else
    check "no device firmware installed" '[ ! -e $q/adsp.mdt ]'
fi
check "wifi board file made from linux-firmware" '[ -s $t/usr/lib/firmware/updates/ath12k/WCN7850/hw2.0/board.bin ]'
check "selinux labels: shadow, home, kernel" 'a=$(xattr $t/etc/shadow) b=$(xattr $t/home/$user) c=$(xattr $t/boot/vmlinuz-$kver); echo "$a $b $c"; case "$a" in *shadow_t*) ;; *) exit 1;; esac; case "$b" in *user_home_dir_t*) ;; *) exit 1;; esac; case "$c" in *boot_t*) ;; *) exit 1;; esac'
check "no relabel pending" '[ ! -e $t/.autorelabel ]'
check "selinux label on the install log, which is copied in last" 'a=$(xattr $t/var/log/quartz-install.log); echo "$a"; case "$a" in *var_log_t*) ;; *) exit 1;; esac'
check "install log copied, without password hashes" '[ -s $t/var/log/quartz-install.log ] && ! grep -q "[$]6[$]" $t/var/log/quartz-install.log && ! grep -q "[$]6[$]" /var/log/quartz-install.log'
check "the tool is on the installed system" '[ -x $t/usr/local/sbin/quartz-install ]'
umount -R $t
echo "verify-install: $fails failed"
