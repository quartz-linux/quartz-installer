#!/usr/bin/python3
# end to end tests in an emulated aarch64 machine, booted from the real stick
# image with a made-up stock disk as its nvme. nothing on the workstation is
# written outside installer/work/test, and nothing needs root.
#   run-tests.py prepare      make the test disks (20 GiB sparse stock disk, a copy of the stick grown by 8 GiB)
#   run-tests.py install      boot the stick, probe, install with a full backup, check the disk, damage and re-check the backup
#   run-tests.py boot         boot the installed system from its own kernel, initramfs and boot entry, log in
#   run-tests.py restore      boot the stick again, restore the backup, compare the disk with the original
#   run-tests.py file-target  boot the stick, install to an image file with --target, no firmware, no backup
#   run-tests.py loader       boot the stick through its own loader: menu, default entry, live system
#   run-tests.py shots [dir]  one install through the front end on the machine's screen, a png per screen (after prepare)
# each stage prints what it saw and ends with a line saying how many checks failed.
import json, os, re, shutil, subprocess, sys, time

here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, here)
import vm as vmlib

top = os.path.abspath(os.path.join(here, "../../.."))
out = os.path.join(top, "work/out")
# QUARTZ_VM_DIR: another place for the test disks, so two payloads can be tested side by side
t = os.environ.get("QUARTZ_VM_DIR") or os.path.join(top, "work/test")
variant = os.environ.get("VARIANT", "tui")
payload = os.environ.get("PAYLOAD", "minimal")
PASSWORD = "test-only-password"
LIVE = "root=live:/squashfs.img rd.live.overlay.overlayfs=1 selinux=0 console=ttyAMA0"
BOARD = "clk_ignore_unused pd_ignore_unused mem_sleep_default=s2idle reboot=warm"
failed = 0


def check(what, ok, detail=""):
    global failed
    print("%s %s%s" % ("PASS" if ok else "FAIL", what, "" if ok or not detail else "\n     " + detail))
    failed += not ok


def sh(*args, **kw):
    return subprocess.run(args, check=True, **kw)


def answers(**changes):
    hashed = subprocess.run(["openssl", "passwd", "-6", "-stdin"], input=PASSWORD, capture_output=True, text=True, check=True).stdout.strip()
    a = {"disk": "/dev/nvme0n1", "confirm_erase": True, "hostname": "testbook", "timezone": "Australia/Sydney",
         "locale": "en_AU.UTF-8", "keymap": "us",
         "user": {"name": "sam", "fullname": "Sam Example", "password_hash": hashed, "admin": True},
         "root_password_hash": None, "speaker_profile": "loud", "firmware_source": "stock:/dev/nvme0n1", "backup": "full",
         "encrypt": False}
    a.update(changes)
    return a


def prepare():
    os.makedirs(t, exist_ok=True)
    sh(sys.executable, os.path.join(here, "../make-stock-disk.py"), os.path.join(t, "stock.img"), "20")
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(t, "stock.img"), os.path.join(t, "target.img"))
    stick = os.path.join(t, "stick.img")
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(out, "quartz-install-%s-%s.img" % (variant, payload)), stick)
    # as if the image had been written to a bigger stick
    sh("truncate", "-s", "+8G", stick)
    # the stick's first stage, for the loader test: the loader's kernel as its
    # build left it, and the initramfs make-stick.sh put in the stick's init_boot
    sh("cp", os.path.join(top, "../../ref/hp-googlebook-linux/src/build-arm64/arch/arm64/boot/Image"), os.path.join(t, "loader-Image"))
    sh("cp", os.path.join(out, "stick-loader.cpio"), os.path.join(t, "loader-initrd"))
    vmlib.unpack_zboot(os.path.join(out, "live-%s-vmlinuz" % variant), os.path.join(t, "live-Image"))
    with open(os.path.join(t, "live-initrd"), "wb") as f:
        for name in ("live-%s-initramfs.img" % variant, "live-%s-root.cpio" % variant):
            with open(os.path.join(out, name), "rb") as src:
                shutil.copyfileobj(src, f)
    share = os.path.join(t, "share")
    shutil.rmtree(share, ignore_errors=True)
    os.makedirs(share)
    shutil.copy(os.path.join(here, "verify-install.sh"), share)
    for name, a in (("answers.json", answers()),
                    ("answers-file.json", answers(firmware_source="none", backup="none", speaker_profile="quiet", hostname="filebook")),
                    ("answers-unconfirmed.json", answers(confirm_erase=False)),
                    ("answers-stick.json", answers(disk="/dev/sda"))):
        with open(os.path.join(share, name), "w") as f:
            json.dump(a, f, indent=1)
    sh("mke2fs", "-q", "-F", "-t", "ext4", "-L", "gb-share", "-d", share, os.path.join(t, "share.img"), "64M")
    with open(os.path.join(t, "scratch.img"), "wb") as f:
        f.truncate(24 * 2 ** 30)
    sh("du", "-sh", "--apparent-size", t)
    sh("du", "-sh", t)


def live(log, extra_disks=(), quartz=True):
    m = vmlib.VM(os.path.join(t, "live-Image"), os.path.join(t, "live-initrd"), LIVE,
                 [os.path.join(t, "target.img")], os.path.join(t, log), usb_disks=[os.path.join(t, "stick.img")],
                 virtio_disks=[os.path.join(t, "share.img"), *extra_disks], quartz=quartz)
    m.shell(900)
    m.run("mkdir -p /mnt/share && mount LABEL=gb-share /mnt/share")
    return m


def front_end(m):
    rc, text = m.run("systemctl is-active quartz-installer.service; systemctl is-enabled getty@tty1.service; ls /usr/share/quartz-installer/tui/dist; "
                     "ls /usr/lib/kbd/consolefonts | grep -c ter-132b; loadkeys de && loadkeys us && echo keymaps-ok")
    words = text.split()
    check("the front end's service is running on tty1 and tty1 has no login", "active" in words and "masked" in words, text)
    check("the front end's binary and the 16x32 console font are on the live system", "-tui-aarch64" in text and "1" in words, text)
    check("loadkeys works on the live system", "keymaps-ok" in text)


def events(text):
    found = []
    for line in text.splitlines():
        with_json = line[line.find("{"):] if "{" in line else ""
        try:
            found.append(json.loads(with_json))
        except ValueError:
            pass
    return found


def install():
    m = live("install-serial.log")
    rc, text = m.run("quartz-install probe | python3 -c \"import json,sys; print(json.load(sys.stdin)['machine'])\"")
    check("the test machine's devicetree names the laptop's board", "'is_quartz': True" in text, text)
    front_end(m)
    m.run("uname -r; cat /proc/cmdline; findmnt -no SOURCE,FSTYPE /; free -m | head -2; lsblk -o NAME,SIZE,TRAN,LABEL,PARTLABEL | head -70")
    rc, text = m.run("quartz-install probe", quiet=True)
    probe = json.loads(text[text.find("{"):])
    with open(os.path.join(t, "probe.json"), "w") as f:
        json.dump(probe, f, indent=1)
    disks = {d["path"]: d for d in probe["disks"]}
    print(json.dumps({k: probe[k] for k in ("disks", "firmware_sources", "defaults", "machine", "payload", "backup")}, indent=1))
    check("probe: the nvme is stock, the usb stick is the install media", disks["/dev/nvme0n1"]["contents"] == "stock"
          and disks["/dev/sda"]["is_install_media"] and disks["/dev/sda"]["transport"] == "usb" and not disks["/dev/nvme0n1"]["is_install_media"])
    check("probe: default disk is the nvme", probe["defaults"]["disk"] == "/dev/nvme0n1")
    check("probe: stock firmware source found and complete", probe["firmware_sources"][:1] == [
        {"id": "stock:/dev/nvme0n1", "description": "stock system on /dev/nvme0n1", "complete": True, "missing": []}])
    b = probe["backup"]
    check("probe: store on the stick, free space counts the room it can grow into (8 GiB)",
          b["store"] and b["store"]["path"] == "/dev/sda8" and b["store"]["free_bytes"] > 7 * 2 ** 30, str(b["store"]))
    check("probe: both backup levels offered and fit", [(l["id"], l["fits"]) for l in b["levels"]] == [("required", True), ("full", True)])
    check("probe: payload found", probe["payload"].get("found") is True)

    rc, text = m.run("quartz-install validate --answers /mnt/share/answers.json")
    check("validate accepts the answers", rc == 0)
    rc, text = m.run("quartz-install run --answers /mnt/share/answers-unconfirmed.json")
    check("run refuses without confirm_erase", rc == 2 and '"not-confirmed"' in text)
    rc, text = m.run("quartz-install run --answers /mnt/share/answers-stick.json")
    check("run refuses the install media", rc == 2 and "install media" in text)
    rc, text = m.run("mkdir -p /mnt/x && mount -o ro /dev/nvme0n1p27 /mnt/x && quartz-install run --answers /mnt/share/answers.json; umount /mnt/x")
    check("run refuses a mounted disk", '"disk-mounted"' in text)
    rc, text = m.run("quartz-install run --answers /mnt/share/answers.json --target /dev/nvme0n1")
    check("--target refuses a real disk", rc == 2 and '"target-refused"' in text)
    rc, text = m.run("cmp -n 1048576 /dev/nvme0n1 /dev/zero; sfdisk --dump /dev/nvme0n1 | grep -c name=")
    check("the disk still has its 38 stock partitions after the refusals", text.strip().endswith("38"))

    rc, text = m.run("quartz-install run --answers /mnt/share/answers.json > /mnt/share/run.jsonl; echo exit=$?; "
                     "grep -v '\"type\": \"log\"' /mnt/share/run.jsonl | awk 'NR<=40 || /step|done|error/' | cut -c1-300; tail -3 /mnt/share/run.jsonl | cut -c1-600", timeout=7200)
    check("install run exits 0", "exit=0" in text)
    ev = events(text)
    steps = [e["id"] for e in ev if e.get("type") == "step"]
    check("ten steps in order", steps == ["check", "firmware-harvest", "backup", "partition", "format", "system", "configure",
                                          "firmware-install", "boot", "finish"], str(steps))
    done = [e for e in ev if e.get("type") == "done"]
    check("done event with the backup id", bool(done) and done[-1].get("reboot_needed") is True and "backup_id" in done[-1], str(done))
    rc, text = m.run("python3 -c \"import json; p=[json.loads(l)['percent'] for l in open('/mnt/share/run.jsonl') if '\\\"progress\\\"' in l]; "
                     "print(len(p), p[0], p[-1], all(a<=b for a,b in zip(p,p[1:])))\"")
    check("progress never goes down and ends at 100", text.strip().endswith("100 True"), text.strip())

    rc, held = m.run("grep -l -e quartz-install/target -e nvme0n1 /proc/*/mountinfo | wc -l")
    check("nothing still has the new system mounted after the run", held.split() == ["0"], held)
    rc, text = m.run("bash /mnt/share/verify-install.sh /dev/nvme0n1 sam testbook loud yes", timeout=900)
    check("the installed disk passes every check", "verify-install: 0 failed" in text)

    rc, text = m.run("quartz-install backups")
    backups = json.loads(text[text.find("["):])
    check("the new full backup is listed as verified", bool(backups) and backups[-1]["level"] == "full" and backups[-1]["verified"], text)
    bid = backups[-1]["id"]
    m.run("lsblk -o NAME,SIZE,LABEL /dev/sda | tail -3; df -h /run/quartz-install/store | tail -1; "
          "ls -la /run/quartz-install/store/backups/%s | head; du -sh /run/quartz-install/store/backups/%s; "
          "python3 -c \"import json; m=json.load(open('/run/quartz-install/store/backups/%s/manifest.json')); "
          "print(m['level'], m['machine_model'], m['not_included'], m['firmware'], len(m['partitions']))\"" % (bid, bid, bid))
    rc, text = m.run("quartz-install probe | python3 -c \"import json,sys; p=json.load(sys.stdin); print([s['id'] for s in p['firmware_sources']], p['disks'][0]['contents'])\"")
    check("after the install: the disk is quartz, the backup's bundle and the install are firmware sources",
          "bundle:" in text and "installed:/dev/nvme0n1" in text and text.strip().endswith("quartz"), text)
    rc, text = m.run("quartz-install verify --backup %s | tail -1" % bid, timeout=1800)
    check("verify passes on the untouched backup", '"ok": true' in text, text)
    flip = ("mount -o remount,rw /run/quartz-install/store && python3 -c \"import glob; p=glob.glob('/run/quartz-install/store/backups/%s/parts/*-persist.img.zst')[0]; "
            "f=open(p,'r+b'); f.seek(4096); b=f.read(1); f.seek(4096); f.write(bytes([b[0]^1])); f.close(); print('flipped one bit in', p)\" && sync" % bid)
    m.run(flip)
    rc, text = m.run("quartz-install verify --backup %s | tail -1; echo exit=${PIPESTATUS[0]}" % bid, timeout=1800)
    check("verify fails after one flipped bit, naming the partition", "backup-corrupt" in text and "persist" in text and "exit=1" in text, text)
    rc, text = m.run("quartz-install backups | grep verified")
    check("the damaged backup is listed as not verified", "false" in text)
    rc, text = m.run("quartz-install restore --backup %s --disk /dev/nvme0n1 --confirm | tail -1; sfdisk --dump /dev/nvme0n1 | grep -c name=" % bid, timeout=1800)
    check("restore refuses a damaged backup and leaves the disk alone", "backup-corrupt" in text and '"disk_changed": false' in text and text.strip().endswith("8"), text)
    m.run(flip)
    rc, text = m.run("quartz-install verify --backup %s | tail -1" % bid, timeout=1800)
    check("verify passes again once the bit is put back", '"ok": true' in text, text)
    m.run("cp /var/log/quartz-install.log /mnt/share/; sync; umount /mnt/share")
    m.poweroff()
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(t, "target.img"), os.path.join(t, "installed.img"))


def boot_part(image):
    dump = subprocess.run(["sfdisk", "--dump", image], capture_output=True, text=True, check=True).stdout
    m = re.search(r'start=\s*(\d+), size=\s*(\d+),[^\n]*name="boot"', dump)
    part = os.path.join(t, "boot-part.img")
    sh("dd", "if=" + image, "of=" + part, "bs=1M", "skip=%d" % (int(m.group(1)) // 2048), "count=%d" % (int(m.group(2)) // 2048),
       "conv=sparse", "status=none")
    return part


def debugfs(part, command):
    return subprocess.run(["debugfs", "-R", command, part], capture_output=True, text=True).stdout


def boot():
    image = os.path.join(t, "installed.img")
    part = boot_part(image)
    grubenv = debugfs(part, "cat /grub2/grubenv")
    saved = re.search(r"^saved_entry=(.+)$", grubenv, re.M).group(1)
    entry = debugfs(part, "cat /loader/entries/%s.conf" % saved)
    print(entry)
    fields = dict(line.split(None, 1) for line in entry.splitlines() if " " in line)
    initrd = fields["initrd"].split()[0]
    options = " ".join(o for o in fields["options"].split() if not o.startswith("$"))
    debugfs(part, "dump %s %s" % (fields["linux"], os.path.join(t, "installed-vmlinuz")))
    debugfs(part, "dump %s %s" % (initrd, os.path.join(t, "installed-initrd")))
    vmlib.unpack_zboot(os.path.join(t, "installed-vmlinuz"), os.path.join(t, "installed-Image"))
    # what u-boot does with the default entry: its kernel, its initrd, its
    # options plus the board's. the serial console is the test's addition.
    m = vmlib.VM(os.path.join(t, "installed-Image"), os.path.join(t, "installed-initrd"), "%s %s console=ttyAMA0" % (options, BOARD),
                 [image], os.path.join(t, "boot-serial.log"),
                 screen=(1920, 1200) if os.environ.get("QUARTZ_TEST_SHOT") else None)
    _, before = m.expect(r"testbook login: $", 1800)
    if os.environ.get("QUARTZ_TEST_SHOT"):
        # QUARTZ_TEST_SHOT=<file.png>: what the installed system's screen shows once it's up
        time.sleep(45)
        shot = os.environ["QUARTZ_TEST_SHOT"]
        m.shot(shot)
        if payload == "kde":
            # and the desktop behind the login screen
            m.key("ret")
            time.sleep(5)
            m.type(PASSWORD)
            m.key("ret")
            time.sleep(90)
            m.shot(shot.replace(".png", "-desktop.png"))
    check("the installed system reaches a login prompt with its own hostname", True)
    check("no relabel or emergency shell on the way", "autorelabel" not in before.lower() and "emergency mode" not in before.lower())
    m.send("sam\n")
    m.expect(r"Password: $", 120)
    m.send(PASSWORD + "\n")
    m.expect(r"\$ $", 300)
    m.send("stty -echo cols 250; export TERM=dumb; PS1=''\n")
    m.run("true")
    check("the user's password works", True)
    rc, text = m.run("id; getenforce; uname -r; cat /proc/cmdline; for m in / /home /boot; do findmnt -no SOURCE,FSTYPE,OPTIONS $m; done; localectl status | head -3; timedatectl show -p Timezone")
    check("user is in wheel", "(wheel)" in text)
    check("selinux is enforcing", "Enforcing" in text)
    with open(os.path.join(out, "payload-%s.json" % payload)) as f:
        kernel = json.load(f)["kernel"]
    check("running the repository's kernel (%s) from the btrfs root subvolume" % kernel, ("\n%s\n" % kernel) in text and "subvol=/root" in text and "subvol=/home" in text and "ext4" in text, text)
    check("locale and time zone applied", "en_AU.UTF-8" in text and "Australia/Sydney" in text)
    rc, text = m.run("echo %s | sudo -S -p '' sh -c 'id -u; systemctl is-enabled alloyd quartz-thermal quartz-usb-power.timer; "
                     "systemctl --failed --no-legend | head -20; ausearch -m avc -ts boot 2>/dev/null | grep -c denied; "
                     "journalctl -b -p err --no-pager | tail -15 | cut -c1-200; dnf repolist --all 2>/dev/null | grep -i quartz; quartz-speaker-profile'" % PASSWORD, timeout=600)
    check("sudo works for the admin user", text.startswith("0") or "\n0\n" in text)
    check("quartz services are enabled", text.count("enabled") >= 3, text[:300])
    rc, text = m.run("echo %s | sudo -S -p '' sh -c 'systemctl --failed --no-legend --plain; echo units-end; "
                     "restorecon -Rnv /var/log /var/cache 2>&1 | head -20'" % PASSWORD, timeout=600)
    failed, _, labels = text.partition("units-end")
    check("no unit failed on the first boot", ".service" not in failed and ".mount" not in failed and ".socket" not in failed, failed)
    check("everything under /var/log and /var/cache has the label the policy gives it", "elabel" not in labels, labels)
    if payload == "kde":
        rc, text = m.run("systemctl get-default; systemctl is-active display-manager.service; readlink /etc/systemd/system/display-manager.service; "
                         "rpm -q plasma-desktop alloy-manager | head -3; journalctl -b -u display-manager --no-pager | tail -5 | cut -c1-200", timeout=300)
        check("the desktop payload boots to the graphical target with a login manager running",
              "graphical.target" in text and "\nactive" in "\n" + text and "not installed" not in text, text)
    m.send("echo %s | sudo -S -p '' poweroff\n" % PASSWORD)
    try:
        m.proc.wait(300)
    except subprocess.TimeoutExpired:
        m.proc.kill()


def uboot():
    """the boot loader's view of the installed /boot: the test build of u-boot
    from uboot/test reads a disk that qemu puts in ram, 72 MiB at most. so the
    installed boot entries, grubenv and kernel go onto a small disk laid out
    like uboot/test/mkdisk.py's, with stand-ins for the initramfs files, which
    are too big for it. what's tested is that u-boot lists what the installer
    wrote and picks its default."""
    part = boot_part(os.path.join(t, "installed.img"))
    stage = os.path.join(t, "uboot-boot")
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage + "/loader/entries")
    os.makedirs(stage + "/grub2")
    names = re.findall(r"/([^/\n]+\.conf)/", debugfs(part, "ls -p /loader/entries"))
    cpio = subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], input=b"", capture_output=True).stdout
    for name in names:
        text = debugfs(part, "cat /loader/entries/" + name)
        with open(os.path.join(stage, "loader/entries", name), "w") as f:
            f.write(text)
        fields = dict(line.split(None, 1) for line in text.splitlines() if " " in line)
        kernel = os.path.join(stage, fields["linux"].lstrip("/"))
        if "rescue" in name:
            with open(kernel, "wb") as f:      # same kernel as the main entry, a stand-in saves the room
                f.write(b"stand-in")
        else:
            debugfs(part, "dump %s %s" % (fields["linux"], kernel))
        with open(os.path.join(stage, fields["initrd"].split()[0].lstrip("/")), "wb") as f:
            f.write(cpio)
    debugfs(part, "dump /grub2/grubenv %s/grub2/grubenv" % stage)
    ext4 = os.path.join(t, "uboot-boot.ext4")
    sh("mke2fs", "-q", "-F", "-t", "ext4", "-L", "boot", "-d", stage, ext4, "56M")
    disk = os.path.join(t, "uboot-disk.img")
    with open(disk, "wb") as f:
        f.truncate(72 * 2 ** 20)
    script, at = "label: gpt\n", 2048
    for name, mib in [("vbmeta_a", 1), ("init_boot_a", 1), ("vendor_boot_a", 1), ("boot_a", 2), ("dtbo_a", 1), ("misc", 1), ("boot", 56), ("root", 4)]:
        script += 'start=%d, size=%d, name="%s"\n' % (at, mib * 2048, name)
        if name == "boot":
            sh("dd", "if=" + ext4, "of=" + disk, "bs=1M", "seek=%d" % (at // 2048), "conv=notrunc", "status=none")
        at += mib * 2048
    subprocess.run(["sfdisk", "-q", disk], input=script.encode(), check=True)
    r = subprocess.run([os.path.join(top, "../quartz-uboot/test/run-virt.sh"), disk, "60"], input=b"", capture_output=True)
    text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "\n", r.stdout.decode(errors="replace"))
    with open(os.path.join(t, "uboot.log"), "w") as f:
        f.write(text)
    lines = [l.strip() for l in text.splitlines() if l.strip()]
    print("\n".join(l for l in lines if re.search(r"Fedora|entries|default|saved|rescue|Starting|starting|kernel|initrd|boot", l))[:3000])
    saved = re.search(r"^saved_entry=(.+)$", open(stage + "/grub2/grubenv", errors="replace").read(), re.M).group(1)
    kver = saved.split("-", 1)[1]
    check("u-boot's menu lists the installed kernel's entry", any(kver in l and "Fedora" in l for l in lines))
    check("u-boot's menu lists the rescue entry", any("rescue" in l for l in lines))


def loader():
    """the stick's own way up: the rescue loader's kernel and the initramfs
    from the stick's init_boot, started directly because the laptop's firmware
    can't be emulated, with the stick as the only disk. the loader has to find
    the installer's entry, have it as the default, and start the live system
    from it. the entry's console is the screen, so the serial console is added
    through the loader's own option editor."""
    stick = os.path.join(t, "loader-stick.img")
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(t, "stick.img"), stick)
    m = vmlib.VM(os.path.join(t, "loader-Image"), os.path.join(t, "loader-initrd"), "console=ttyAMA0 rdinit=/init",
                 [stick], os.path.join(t, "loader-serial.log"))
    _, text = m.expect(r"Install Fedora \(with the display driver\)", 600)
    # the menu is drawn with cursor moves and colours between the words
    text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", " ", text)
    check("the loader lists both installer entries from the stick", len(re.findall(r"Install Fedora", text)) == 2, text[-600:])
    check("the plain installer entry is the default", re.search(r"9999\.2\s+on \S+p7\s+\(default\)", text) is not None, text[-600:])
    m.expect(r"power off", 60)
    # the first key only stops the countdown
    m.send("x")
    time.sleep(2)
    m.send("e")
    m.expect(r"extra options for this boot: ", 60)
    m.send("console=ttyAMA0\n")
    m.expect(r"power off", 60)
    m.send("\n")
    m.expect(r"loading Install Fedora", 120)
    m.shell(1800)
    rc, text = m.run("cat /proc/cmdline; uname -r; systemctl is-active quartz-installer.service; quartz-install probe | grep -E 'is_quartz|is_install_media'")
    with open(os.path.join(out, "payload-%s.json" % payload)) as f:
        kernel = json.load(f)["kernel"]
    check("the loader started the stick's kernel with the entry's options and the board's",
          "root=live:/squashfs.img" in text and "modprobe.blacklist=msm" in text and "clk_ignore_unused" in text and kernel in text, text[:500])
    check("the live system came up with the front end's service running", "\nactive\n" in text, text[:500])
    check("the backend sees the laptop's board and the stick", '"is_quartz": true' in text and '"is_install_media": true' in text, text[-400:])
    m.poweroff()


def shots():
    """one install driven through the real front end on the machine's screen,
    the way someone at the laptop would: keys go in over qmp, and each screen
    is saved as a png. the display is the laptop panel's size, so with the
    stick's console font the text grid is the laptop's 180 by 56."""
    where = sys.argv[2] if len(sys.argv) > 2 else os.path.join(t, "shots")
    os.makedirs(where, exist_ok=True)
    cmdline = LIVE.replace("console=ttyAMA0", "console=ttyAMA0 console=tty0 fbcon=font:TER16x32 quiet loglevel=3 audit=0")

    def machine(quartz, log):
        m = vmlib.VM(os.path.join(t, "live-Image"), os.path.join(t, "live-initrd"), cmdline, [os.path.join(t, "target.img")],
                     os.path.join(t, log), usb_disks=[os.path.join(t, "stick.img")], quartz=quartz, screen=(2880, 1800))
        m.shell(900)
        # the front end probes the machine when it starts
        time.sleep(30)
        return m

    def shot(m, name):
        m.shot(os.path.join(where, name + ".png"))
        print("saved", name)

    # the stock disk again, whatever an earlier stage left on the target
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(t, "stock.img"), os.path.join(t, "target.img"))
    m = machine(False, "shots-other-serial.log")
    shot(m, "01-not-a-googlebook")
    # "Shell" has to leave a root shell on the screen
    m.key("ret")
    time.sleep(3)
    m.type("ls /")
    m.key("ret")
    shot(m, "13-shell")
    rc, text = m.run("pgrep -t tty1 -a", quiet=True)
    check("the front end's Shell choice leaves a root shell on tty1", "bash" in text and "quartz" not in text, text)
    m.type("exit")
    m.key("ret")
    time.sleep(6)
    rc, text = m.run("pgrep -t tty1 -a", quiet=True)
    check("leaving that shell brings the front end back", "quartz-tui" in text, text)
    m.key("ctrl", "c")
    time.sleep(3)
    rc, text = m.run("pgrep -t tty1 -a", quiet=True)
    check("ctrl+c in the front end ends in the root shell too", "bash" in text and "quartz" not in text, text)
    m.proc.kill()

    m = machine(True, "shots-serial.log")
    shot(m, "02-machine")
    m.key("ret")
    shot(m, "03-disk")
    m.key("ret")
    m.key("down")
    shot(m, "04-backup")
    m.key("ret")
    shot(m, "05-firmware")
    m.key("ret")
    shot(m, "06-speakers")
    m.key("ret")
    m.type("sydney")
    m.key("tab")
    m.type("en_AU")
    shot(m, "07-region")
    m.key("ret")
    m.type("Sam Example")
    m.key("down")
    m.key("down")
    m.type(PASSWORD)
    m.key("down")
    m.type(PASSWORD)
    # the boot stage looks for this hostname, so it can follow this one
    m.key("down")
    m.key("down")
    for _ in "quartz":
        m.key("backspace")
    m.type("testbook")
    shot(m, "08-user")
    m.key("ret")
    time.sleep(5)
    shot(m, "09-summary")
    m.type("erase")
    shot(m, "10-confirm-erase")
    m.key("ret")
    # one picture each from the backup, the copy and the boot setup
    wanted = [3, 6, 9]
    while True:
        time.sleep(2)
        rc, text = m.run("grep -c '\"type\": \"step\"' /var/log/quartz-install.log; pgrep -f 'quartz-install run' > /dev/null && echo running", quiet=True)
        if "running" not in text:
            break
        step = int(text.split()[0]) if text.split()[0].isdigit() else 0
        if wanted and step >= wanted[0]:
            shot(m, "11-progress-%d" % (4 - len(wanted)))
            wanted.pop(0)
    time.sleep(5)
    shot(m, "12-finished")
    rc, text = m.run("tail -1 /var/log/quartz-install.log | cut -c1-120")
    check("the install driven through the front end finished", '"type": "done"' in text, text)
    m.poweroff()
    sh("cp", "--reflink=auto", "--sparse=always", os.path.join(t, "target.img"), os.path.join(t, "installed.img"))


def compare(original, restored, skip):
    """partition tables and every partition but the skipped ones, byte for byte."""
    sys.path.insert(0, os.path.join(here, ".."))
    import importlib.machinery, importlib.util
    loader = importlib.machinery.SourceFileLoader("gbi", os.path.join(here, "../../quartz-install"))
    gbi = importlib.util.module_from_spec(importlib.util.spec_from_loader("gbi", loader))
    loader.exec_module(gbi)
    with open(original, "rb") as a, open(restored, "rb") as b:
        ga, gb = gbi.read_gpt(a), gbi.read_gpt(b)
        check("restored partition table parses to the same entries (names, type and partition guids, attributes, positions)", ga == gb)
        ss = ga["sector_size"]
        regions = [("primary partition table area", 0, ga["first_usable_lba"] * ss),
                   ("backup partition table area", (ga["last_usable_lba"] + 1) * ss, ga["disk_bytes"] - (ga["last_usable_lba"] + 1) * ss)]
        regions += [(p["name"], p["first_lba"] * ss, p["size_bytes"]) for p in ga["partitions"] if p["name"] not in skip]
        different = []
        total = 0
        for name, offset, length in regions:
            a.seek(offset); b.seek(offset)
            left = length
            while left:
                n = min(left, 8 * 2 ** 20)
                if a.read(n) != b.read(n):
                    different.append(name)
                    break
                left -= n
            total += length
        check("%d regions, %d MiB, identical byte for byte to the original (all but %s)" % (len(regions), total // 2 ** 20, ", ".join(sorted(skip))),
              not different, "differ: " + " ".join(different))
        head = {}
        for p in ga["partitions"]:
            if p["name"] in skip:
                b.seek(p["first_lba"] * ss)
                head[p["name"]] = b.read(16 * 2 ** 20).count(0) == min(16 * 2 ** 20, p["size_bytes"])
        check("the partitions not in the backup start with 16 MiB of zeros", all(head.values()), str(head))


def restore():
    m = live("restore-serial.log")
    front_end(m)
    rc, text = m.run("quartz-install backups")
    bid = json.loads(text[text.find("["):])[-1]["id"]
    rc, text = m.run("quartz-install restore --backup %s --disk /dev/nvme0n1 | tail -1" % bid)
    check("restore refuses without --confirm", '"not-confirmed"' in text)
    # through --target and a loop device, which is the path tests are meant to use
    rc, text = m.run("losetup --show -f -P /dev/nvme0n1")
    loop = text.strip().splitlines()[-1]
    rc, text = m.run("quartz-install restore --backup %s --disk /dev/nvme0n1 --target %s --confirm > /mnt/share/restore.jsonl; echo exit=$?; "
                     "grep -v '\"type\": \"log\"' /mnt/share/restore.jsonl | awk '/step|done|error/' | cut -c1-900; losetup -d %s" % (bid, loop, loop), timeout=3600)
    check("restore exits 0", "exit=0" in text)
    ev = events(text)
    check("restore steps", [e["id"] for e in ev if e.get("type") == "step"] == ["check", "verify-backup", "partition-table", "partitions", "verify", "finish"])
    done = [e for e in ev if e.get("type") == "done"]
    check("a full restore says it's complete apart from user data", bool(done) and done[-1]["complete"] is True and done[-1]["not_restored"] == ["userdata"], str(done))
    m.run("partx -u /dev/nvme0n1; quartz-install probe | python3 -c \"import json,sys; p=json.load(sys.stdin); print(p['disks'][0]['contents'], p['firmware_sources'][0])\"")
    m.run("sync; umount /mnt/share")
    m.poweroff()
    compare(os.path.join(t, "stock.img"), os.path.join(t, "target.img"), {"userdata"})


def file_target():
    # this one boots as what it is, a generic virtual machine, not as the laptop
    m = live("file-target-serial.log", extra_disks=[os.path.join(t, "scratch.img")], quartz=False)
    rc, text = m.run("quartz-install probe | python3 -c \"import json,sys; print(json.load(sys.stdin)['machine'])\"")
    check("probe says this machine isn't a googlebook", "'is_quartz': False" in text, text)
    rc, text = m.run("quartz-install run --answers /mnt/share/answers.json | tail -1")
    check("run refuses on a machine that isn't a googlebook", '"not-quartz"' in text, text)
    rc, text = m.run("L=$(losetup --show -f /dev/nvme0n1); quartz-install run --answers /mnt/share/answers.json --target $L | tail -1; losetup -d $L")
    check("a loop device as --target doesn't get past that", '"not-quartz"' in text, text)
    rc, text = m.run("quartz-install restore --backup $(quartz-install backups | python3 -c \"import json,sys; print(json.load(sys.stdin)[0]['id'])\") --disk /dev/nvme0n1 --confirm | tail -1")
    check("restore refuses too", '"not-quartz"' in text, text)
    m.run("S=$(lsblk -dnbo PATH,SIZE | awk '$2 == 25769803776 {print $1}'); echo scratch disk: $S; mkfs.ext4 -q -F $S && mkdir -p /mnt/scratch && mount $S /mnt/scratch && truncate -s 17G /mnt/scratch/target.img && ls -las /mnt/scratch")
    rc, text = m.run("quartz-install run --answers /mnt/share/answers-file.json --target /mnt/scratch/target.img > /mnt/share/run-file.jsonl; echo exit=$?; "
                     "grep -v '\"type\": \"log\"' /mnt/share/run-file.jsonl | awk '/step|done|error/' | cut -c1-700", timeout=7200)
    check("install to an image file exits 0", "exit=0" in text)
    rc, held = m.run("losetup -a | grep -c target.img; grep -l quartz-install/target /proc/*/mountinfo | wc -l")
    check("afterwards the loop device is released and nothing still has the target mounted", held.split() == ["0", "0"], held)
    done = [e for e in events(text) if e.get("type") == "done"]
    check("done lists what won't work without the firmware", bool(done) and len([w for w in done[-1]["warnings"] if w.startswith("Without the")]) == 4, str(done))
    rc, text = m.run("sfdisk --dump /dev/nvme0n1 | grep -c name=")
    check("the machine's own disk wasn't touched (still 38 stock partitions)", text.strip().endswith("38"), text)
    rc, text = m.run("L=$(losetup --show -f -P /mnt/scratch/target.img) && bash /mnt/share/verify-install.sh $L sam filebook quiet no; losetup -d $L", timeout=900)
    check("the image file passes every check", "verify-install: 0 failed" in text)
    m.run("sync; umount /mnt/scratch /mnt/share")
    m.poweroff()


stage = sys.argv[1] if len(sys.argv) > 1 else ""
{"prepare": prepare, "install": install, "boot": boot, "restore": restore, "file-target": file_target, "uboot": uboot, "shots": shots, "loader": loader}[stage]()
print("%s: %d failed" % (stage, failed))
sys.exit(1 if failed else 0)
