#!/usr/bin/python3
# makes a disk image laid out like the laptop's stock nvme, for tests: the
# same partition names, numbers and physical order, sizes scaled down, the
# stock type guids and attribute bits on the vbmeta entries. contents are
# made up here: random bytes in some partitions, nothing in others, a fat
# modem_a and an erofs vendor_a inside a super with android's logical
# partition metadata, both holding placeholder files under the firmware
# names. nothing in it comes from a real laptop.
#   make-stock-disk.py <out.img> [size in GiB, default 20]
import os, random, shutil, struct, subprocess, sys, tempfile

out = sys.argv[1]
gib = int(sys.argv[2]) if len(sys.argv) > 2 else 20
MIB = 1024 * 1024
LINUX = "0FC63DAF-8483-4772-8E79-3D69D8477DE4"
VBMETA = "88434509-D9D1-487D-B82C-15EF964CBD4B"
KERNEL = "FE3A2A5D-4F32-41A7-B725-ACCC3285A309"
rng = random.Random(16702)

# number, name, size in MiB (0: one sector), what to fill it with
parts = [
    (1, "userdata", None, "head"), (2, "KERN-A", 0, "random"), (3, "super", 96, "super"), (4, "KERN-B", 0, "random"),
    (5, "ROOT-B", 0, "empty"), (6, "vbmeta_a", 4, "random"), (7, "vbmeta_b", 4, "random"), (8, "init_boot_a", 8, "random"),
    (9, "init_boot_b", 8, "empty"), (10, "vendor_boot_a", 16, "random"), (11, "vendor_boot_b", 16, "empty"),
    (12, "boot_a", 32, "random"), (13, "boot_b", 32, "random"), (14, "pvmfw_a", 4, "random"), (15, "pvmfw_b", 4, "empty"),
    (16, "dtb_a", 2, "random"), (17, "dtbo_a", 8, "random"), (18, "dtb_b", 2, "empty"), (19, "dtbo_b", 8, "random"),
    (20, "desktop_security_persist", 16, "random"), (21, "desktop_security_storage", 32, "empty"), (22, "misc", 4, "random"),
    (23, "metadata", 16, "random"), (24, "recovery_a", 16, "random"), (25, "recovery_b", 16, "empty"),
    (26, "frp_persist", 2, "random"), (27, "modem_a", 24, "modem"), (28, "modem_b", 24, "empty"), (29, "bluetooth_a", 8, "random"),
    (30, "bluetooth_b", 8, "empty"), (31, "dsp_a", 16, "random"), (32, "dsp_b", 16, "empty"), (33, "keymaster_a", 10, "random"),
    (34, "keymaster_b", 10, "random"), (35, "persist", 32, "random"), (36, "rawdump", 16, "empty"),
    (37, "ota_recovery_a", 8, "random"), (38, "ota_recovery_b", 8, "random"),
]
# where they sit on the stock disk, first to last
order = ["ota_recovery_a", "KERN-A", "KERN-B", "ROOT-B", "vbmeta_a", "vbmeta_b", "init_boot_a", "init_boot_b", "vendor_boot_a",
         "vendor_boot_b", "boot_a", "boot_b", "pvmfw_a", "pvmfw_b", "dtb_a", "dtbo_a", "dtb_b", "dtbo_b",
         "desktop_security_persist", "desktop_security_storage", "misc", "metadata", "recovery_a", "recovery_b", "frp_persist",
         "modem_a", "modem_b", "bluetooth_a", "bluetooth_b", "dsp_a", "dsp_b", "keymaster_a", "keymaster_b", "persist", "super",
         "rawdump", "userdata", "ota_recovery_b"]
by_name = {p[1]: p for p in parts}
total = gib * 1024 * 2048
tail = 8 * 2048 + 2048          # ota_recovery_b, then room for the backup table
start, at = {}, 4096
size = {}
for name in order:
    mib = by_name[name][2]
    if name == "userdata":
        # deliberately not on a MiB boundary, like the real one
        sectors = total - tail - at - 1000
    else:
        sectors = mib * 2048 if mib else 1
    start[name], size[name] = at, sectors
    at += sectors
    if name == "userdata":
        at = total - tail

with open(out, "wb") as f:
    f.truncate(total * 512)
script = "label: gpt\nfirst-lba: 34\n"
for num, name, _, _ in parts:
    kind = VBMETA if name.startswith("vbmeta") else KERNEL if name.startswith(("boot", "KERN")) else LINUX
    attrs = {"vbmeta_a": ', attrs="GUID:48,49,50,51,56"', "vbmeta_b": ', attrs="GUID:48,49"'}.get(name, "")
    script += f'{num} : start={start[name]}, size={size[name]}, type={kind}, name="{name}"{attrs}\n'
subprocess.run(["sfdisk", "-q", "--no-reread", out], input=script.encode(), check=True)

tmp = tempfile.mkdtemp()

def placeholder(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(("test placeholder for %s, not firmware\n" % text).encode() + rng.randbytes(3000))

def modem_image():
    img = os.path.join(tmp, "modem.img")
    with open(img, "wb") as f:
        f.truncate(24 * MIB)
    subprocess.run(["mkfs.vfat", "-n", "MODEM", img], check=True, capture_output=True)
    tree = os.path.join(tmp, "image")
    names = ["adsp.mdt", "adsp.b00", "adsp.b01", "adsp_dtb.mdt", "adsp_dtb.b00", "adspr.jsn", "adsps.jsn", "adspua.jsn",
             "battmgr.jsn", "cdsp.mdt", "cdsp.b00", "cdsp_dtb.mdt", "cdspr.jsn", "kiwi/amss.bin", "kiwi/bdwlan01.e01",
             "widevine.mbn", "hdcp1.mbn"]
    for n in names:
        placeholder(os.path.join(tree, n), n)
    subprocess.run(["mcopy", "-s", "-i", img, tree, "::image"], check=True)
    return open(img, "rb").read()

def super_image():
    # vendor_a: an erofs filesystem, then android's logical partition table
    # around it. vendor_b exists with no extents, as on a laptop that never
    # took an update.
    tree = os.path.join(tmp, "vendor")
    for n in ["firmware/gen70500_zap.mbn", "firmware/vpu30_4v.mbn", "firmware/wlan_pci_subsys_bdf_map.ini", "etc/build.prop"]:
        placeholder(os.path.join(tree, n), n)
    vendor = os.path.join(tmp, "vendor.erofs")
    subprocess.run(["mkfs.erofs", vendor, tree], check=True, capture_output=True)
    data = open(vendor, "rb").read()
    data += bytes(-len(data) % 4096)
    first = 2048                     # sectors into super
    extents = [struct.pack("<QIQI", len(data) // 512, 0, first, 0)]
    def entry(name, first_extent, count):
        return name.encode().ljust(36, b"\0") + struct.pack("<IIII", 1, first_extent, count, 0)
    partitions = [entry("vendor_a", 0, 1), entry("vendor_b", 1, 0), entry("system_dlkm_a", 1, 0)]
    tables = b"".join(partitions) + b"".join(extents)
    header_size = 128
    desc = struct.pack("<III", 0, len(partitions), 52) + struct.pack("<III", len(partitions) * 52, len(extents), 24)
    desc += struct.pack("<III", len(tables), 0, 48) * 2
    header = struct.pack("<IHHI", 0x414C5030, 10, 0, header_size) + bytes(32) + struct.pack("<I", len(tables)) + bytes(32) + desc
    header = header.ljust(header_size, b"\0")
    geometry = struct.pack("<II", 0x616C4467, 52) + bytes(32) + struct.pack("<III", 65536, 2, 4096)
    img = bytearray(96 * MIB)
    img[4096:4096 + len(geometry)] = geometry
    img[8192:8192 + len(geometry)] = geometry
    img[12288:12288 + len(header) + len(tables)] = header + tables
    img[first * 512:first * 512 + len(data)] = data
    return bytes(img)

with open(out, "r+b") as f:
    for num, name, mib, fill in parts:
        f.seek(start[name] * 512)
        nbytes = size[name] * 512
        if fill == "random":
            # half random, half zeros: a used partition with free space in it
            f.write(rng.randbytes(max(512, nbytes // 2)))
        elif fill == "head":
            f.write(rng.randbytes(4 * MIB))
        elif fill == "modem":
            f.write(modem_image())
        elif fill == "super":
            f.write(super_image())
shutil.rmtree(tmp)
print(out, gib, "GiB,", len(parts), "partitions")
