#!/usr/bin/python3
# unit tests for the parts of the backend that need no root and no laptop:
# disk classification, the answers rules, probe against recorded machines, and
# the backup format (backup, verify, damage, restore) on an image file.
#   python3 installer/backend/tests/test_backend.py
import contextlib, copy, importlib.machinery, importlib.util, io, json, os, shutil, subprocess, sys, tempfile, unittest
from unittest import mock

here = os.path.dirname(os.path.abspath(__file__))
loader = importlib.machinery.SourceFileLoader("gbi", os.path.join(here, "..", "quartz-install"))
spec = importlib.util.spec_from_loader("gbi", loader)
gbi = importlib.util.module_from_spec(spec)
loader.exec_module(gbi)

FIX = os.path.join(here, "fixtures")


def fixture(name):
    os.environ["QUARTZ_INSTALL_FIXTURE"] = os.path.join(FIX, name)


def good():
    with open(os.path.join(FIX, "answers-good.json")) as f:
        return json.load(f)


class Classify(unittest.TestCase):
    def disk(self, labels, pttype="gpt", fstype=None):
        return {"type": "disk", "pttype": pttype, "fstype": fstype,
                "children": [{"type": "part", "partlabel": l} for l in labels]}

    def test_contents(self):
        boot = ["vbmeta_a", "init_boot_a", "vendor_boot_a", "boot_a", "dtbo_a", "misc"]
        self.assertEqual(gbi.classify(self.disk(["userdata", "super", "modem_a", "boot_a"])), "stock")
        self.assertEqual(gbi.classify(self.disk(boot + ["boot", "root"])), "quartz")
        # the community port's layout keeps the stock partitions, so it counts as stock
        self.assertEqual(gbi.classify(self.disk(boot + ["boot", "root", "super", "modem_a"])), "stock")
        self.assertEqual(gbi.classify(self.disk(boot + ["gb-install", "gb-store"])), "other")
        self.assertEqual(gbi.classify(self.disk(["EFI System Partition", "root"])), "other")
        self.assertEqual(gbi.classify(self.disk(["super", "modem_a"], pttype="dos")), "other")
        self.assertEqual(gbi.classify(self.disk([], pttype=None)), "empty")
        self.assertEqual(gbi.classify(self.disk([], pttype="gpt")), "empty")
        self.assertEqual(gbi.classify(self.disk([], pttype=None, fstype="ext4")), "other")

    def test_fixtures(self):
        fixture("stock-laptop")
        disks = {d["path"]: d for d in gbi.disk_list()}
        self.assertEqual(sorted(disks), ["/dev/nvme0n1", "/dev/sda"])     # zram left out
        self.assertEqual(disks["/dev/nvme0n1"]["contents"], "stock")
        self.assertFalse(disks["/dev/nvme0n1"]["is_install_media"])
        self.assertTrue(disks["/dev/sda"]["is_install_media"])
        self.assertTrue(disks["/dev/sda"]["mounted"])
        fixture("workstation")
        disks = {d["path"]: d for d in gbi.disk_list()}
        self.assertTrue(disks["/dev/nvme0n1"]["is_install_media"])        # the running root
        self.assertEqual(disks["/dev/sdc"]["contents"], "empty")


class Probe(unittest.TestCase):
    def test_shape(self):
        for name in ("stock-laptop", "reinstall", "workstation"):
            fixture(name)
            p = gbi.probe()
            self.assertEqual(set(p), {"disks", "firmware_sources", "network", "defaults", "machine", "payload", "backup"})
            for d in p["disks"]:
                self.assertEqual(set(d), {"path", "size_bytes", "model", "transport", "removable", "is_install_media", "contents", "mounted",
                                          "encrypted"})
                self.assertIs(d["encrypted"], False)
            self.assertEqual(set(p["defaults"]), {"disk", "timezone", "locale", "keymap", "hostname"})
            json.dumps(p)

    def test_backup_levels(self):
        fixture("stock-laptop")
        b = gbi.probe()["backup"]
        self.assertEqual(b["disk"], "/dev/nvme0n1")
        levels = {l["id"]: l for l in b["levels"]}
        self.assertLess(levels["required"]["estimate_bytes"], 3 * 2 ** 30)
        self.assertGreater(levels["full"]["estimate_bytes"], 12 * 2 ** 30)
        self.assertTrue(levels["full"]["fits"])
        fixture("reinstall")
        b = gbi.probe()["backup"]
        self.assertEqual((b["disk"], b["levels"]), (None, []))
        self.assertEqual(b["existing"][0]["level"], "full")

    def test_fits_keeps_headroom(self):
        self.assertTrue(gbi.backup_fits(900 * gbi.MIB, 1000 * gbi.MIB))
        self.assertFalse(gbi.backup_fits(960 * gbi.MIB, 1000 * gbi.MIB))
        self.assertFalse(gbi.backup_fits(10 * gbi.MIB, 70 * gbi.MIB))


class Validate(unittest.TestCase):
    def check(self, change, field=None, target=False, passphrase=None):
        fixture("stock-laptop")
        a = good()
        change(a)
        errors = gbi.validate(a, gbi.disk_list(), gbi.get_lists(), check_disk=not target, passphrase=passphrase)
        fields = [e["field"] for e in errors]
        if field is None:
            self.assertEqual(errors, [])
        else:
            self.assertIn(field, fields)

    def test_good(self):
        self.check(lambda a: None)
        self.check(lambda a: a.update(confirm_erase=False))
        self.check(lambda a: a.update(root_password_hash=a["user"]["password_hash"]))
        self.check(lambda a: a["user"].update(fullname=""))
        self.check(lambda a: a.update(firmware_source="none", backup="none"))

    def test_disk(self):
        self.check(lambda a: a.update(disk="/dev/nvme9n1"), "disk")
        self.check(lambda a: a.update(disk="/dev/sda"), "disk")           # the stick
        self.check(lambda a: a.update(disk="/dev/nvme9n1"), None, target=True)

    def test_names(self):
        for bad in ["", "Sam", "9sam", "sam smith", "root", "systemd-x", "a" * 33, "sam!"]:
            self.check(lambda a: a["user"].update(name=bad), "user.name")
        for ok in ["sam", "_svc", "sam-2", "a" * 32]:
            self.check(lambda a: a["user"].update(name=ok))
        for bad in ["", "-a", "a-", "Laptop", "a.b", "a" * 64, "a_b"]:
            self.check(lambda a: a.update(hostname=bad), "hostname")
        self.check(lambda a: a.update(hostname="a" * 63))
        self.check(lambda a: a["user"].update(fullname="Sam: Example"), "user.fullname")
        self.check(lambda a: a["user"].update(fullname="x" * 101), "user.fullname")

    def test_hashes(self):
        for bad in ["", "hunter2", "!", "$y$j9T$abc$def", "$6$salt$short", None]:
            self.check(lambda a: a["user"].update(password_hash=bad), "user.password_hash")
        self.check(lambda a: a.update(root_password_hash="plain"), "root_password_hash")
        self.check(lambda a: a["user"].update(password_hash=a["user"]["password_hash"].replace("$6$", "$6$rounds=5000$")))

    def test_choices(self):
        self.check(lambda a: a.update(timezone="Mars/Olympus"), "timezone")
        self.check(lambda a: a.update(locale="en_AU"), "locale")
        self.check(lambda a: a.update(keymap="qwerty"), "keymap")
        self.check(lambda a: a.update(speaker_profile="medium"), "speaker_profile")
        self.check(lambda a: a.update(backup="everything"), "backup")
        self.check(lambda a: a.update(firmware_source="usb"), "firmware_source")
        self.check(lambda a: a.update(firmware_source="stock:/dev/nvme9n1"), "firmware_source")

    def test_encrypt(self):
        on = lambda a: a.update(encrypt=True)
        self.check(on, passphrase="correct horse battery staple")
        self.check(on, passphrase="päßwörd " + "x" * 400)
        # the backend refuses to encrypt with nothing, whatever the front end checked
        self.check(on, "passphrase")
        self.check(on, "passphrase", passphrase="")
        self.check(on, "passphrase", passphrase="x" * 513)
        self.check(on, "passphrase", passphrase="two\nlines")
        self.check(on, "passphrase", passphrase="not utf-8 \udcff")
        self.check(lambda a: a.update(encrypt="yes"), "encrypt", passphrase="x")
        self.check(lambda a: a.pop("encrypt"), "encrypt")
        # without encryption a passphrase is neither needed nor looked at
        self.check(lambda a: None, passphrase="")

    def test_passphrase_comes_from_stdin(self):
        def read(data, **answers):
            with mock.patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(data))):
                return gbi.read_passphrase(dict(good(), **answers)), sys.stdin.buffer.tell()
        self.assertEqual(read(b"open sesame\n", encrypt=True), ("open sesame", 12))
        self.assertEqual(read(b"open sesame", encrypt=True)[0], "open sesame")
        self.assertEqual(read(b" spaces kept \n\n", encrypt=True)[0], " spaces kept \n")
        self.assertEqual(read(b"", encrypt=True)[0], "")
        self.assertEqual(read(b"\xff", encrypt=True)[0], "\udcff")
        # nothing is read when the disk isn't to be encrypted
        self.assertEqual(read(b"left alone\n"), (None, 0))

    def test_shape(self):
        self.check(lambda a: a.pop("keymap"), "keymap")
        self.check(lambda a: a.pop("backup"), "backup")
        self.check(lambda a: a.update(colour="blue"), "colour")
        self.check(lambda a: a["user"].update(shell="/bin/zsh"), "user.shell")
        self.check(lambda a: a.update(user="sam"), "user")
        self.check(lambda a: a["user"].update(admin=False), "user.admin")   # nobody could administer
        self.assertEqual(gbi.validate([], [], {})[0]["field"], "")

    def test_hash_never_printed(self):
        h = good()["user"]["password_hash"]
        self.assertNotIn(h, gbi.mask("chpasswd: %s then root:%s" % (h, h)))


class QuartzOnly(unittest.TestCase):
    def dry_run(self, name, passphrase=None):
        fixture(name)
        os.environ["QUARTZ_INSTALL_DRY_RUN_DELAY"] = "0"
        job = gbi.Installer(dict(good(), encrypt=passphrase is not None), "/nowhere" if name == "workstation" else None, True, passphrase)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = job.run()
        return status, [json.loads(l) for l in out.getvalue().splitlines()]

    def test_refused_elsewhere(self):
        status, events = self.dry_run("workstation")
        self.assertEqual((status, events[-1]["id"], events[-1]["disk_changed"]), (2, "not-quartz", False))

    def test_dry_run_events(self):
        status, events = self.dry_run("stock-laptop")
        self.assertEqual(status, 0)
        self.assertEqual([e["id"] for e in events if e["type"] == "step"], [s[0] for s in gbi.STEPS])
        percents = [e["percent"] for e in events if e["type"] == "progress"]
        self.assertEqual(percents, sorted(percents))
        self.assertEqual(events[-1]["type"], "done")

    def test_dry_run_encrypted(self):
        status, events = self.dry_run("stock-laptop", "zebra-crossing-42")
        self.assertEqual(status, 0)
        self.assertEqual([e["id"] for e in events if e["type"] == "step"], [s[0] for s in gbi.STEPS])
        self.assertIn("would encrypt the root partition", " ".join(e.get("message", "") for e in events))
        self.assertNotIn("zebra-crossing-42", json.dumps(events))
        status, events = self.dry_run("stock-laptop", "")
        self.assertEqual((status, events[-1]["id"]), (2, "invalid-answers"))
        self.assertIn("passphrase", events[-1]["message"])


class Encrypted(unittest.TestCase):
    """an earlier install whose root is a luks container."""

    def disk(self, fstype):
        boot = ["vbmeta_a", "init_boot_a", "vendor_boot_a", "boot_a", "dtbo_a", "misc", "boot"]
        parts = [{"type": "part", "name": "nvme0n1p%d" % n, "path": "/dev/nvme0n1p%d" % n, "partlabel": l}
                 for n, l in enumerate(boot, 1)]
        parts.append({"type": "part", "name": "nvme0n1p8", "path": "/dev/nvme0n1p8", "partlabel": "root", "fstype": fstype})
        return {"type": "disk", "name": "nvme0n1", "path": "/dev/nvme0n1", "size": 512110190592, "pttype": "gpt",
                "tran": "nvme", "children": parts}

    def test_probe_says_so_and_offers_no_source(self):
        os.environ.pop("QUARTZ_INSTALL_FIXTURE", None)
        for fstype, encrypted in (("crypto_LUKS", True), ("btrfs", False)):
            with mock.patch.object(gbi, "lsblk", lambda device=None: [self.disk(fstype)]):
                disks = gbi.disk_list()
                self.assertEqual((disks[0]["contents"], disks[0]["encrypted"]), ("quartz", encrypted))
                with mock.patch.object(gbi, "find_bundles", lambda: []):
                    sources = gbi.firmware_sources(disks)
                self.assertEqual([s["id"] for s in sources], [] if encrypted else ["installed:/dev/nvme0n1"])

    def test_asked_for_anyway_it_reads_nothing_and_says_why(self):
        with mock.patch.object(gbi, "lsblk", lambda device=None: [self.disk("crypto_LUKS")]):
            source = gbi.source_from_id("installed:/dev/nvme0n1")
            self.assertEqual(source.files(None), {})
            self.assertIn("is encrypted", source.notes[0])

    def test_a_luks_partition_elsewhere_is_not_an_encrypted_install(self):
        other = {"type": "disk", "name": "sdb", "path": "/dev/sdb", "pttype": "gpt",
                 "children": [{"type": "part", "partlabel": "root", "fstype": "crypto_LUKS"}]}
        with mock.patch.object(gbi, "lsblk", lambda device=None: [other]):
            self.assertEqual([(d["contents"], d["encrypted"]) for d in gbi.disk_list()], [("other", False)])


class Firmware(unittest.TestCase):
    def test_missing(self):
        self.assertEqual(gbi.firmware_missing(["adsp.mdt", "cdsp.mdt", "gen70500_zap.mbn", "vpu30_4v.mbn"]), [])
        self.assertEqual(gbi.firmware_missing(["adsp.mdt", "cdsp.mdt", "battmgr.jsn"]), ["gpu", "video"])
        self.assertEqual(gbi.firmware_missing([]), ["adsp", "cdsp", "gpu", "video"])

    def test_bundle_round_trip(self):
        with tempfile.TemporaryDirectory() as d:
            staging = os.path.join(d, "staging")
            os.makedirs(os.path.join(staging, gbi.FW_SUBDIR, "kiwi"))
            for name in ("adsp.mdt", "cdsp.mdt", "kiwi/amss.bin"):
                with open(os.path.join(staging, gbi.FW_SUBDIR, name), "w") as f:
                    f.write(name)
            tar = os.path.join(d, "quartz-firmware.tar")
            gbi.write_bundle(staging, tar)
            src = gbi.source_from_id("bundle:" + tar)
            self.assertEqual(gbi.firmware_missing(src.files(None)), ["gpu", "video"])
            out = os.path.join(d, "out")
            missing, count = gbi.harvest(src, out, lambda line: None)
            self.assertEqual((missing, count), (["gpu", "video"], 3))
            self.assertTrue(os.path.exists(os.path.join(out, gbi.FW_SUBDIR, "kiwi/amss.bin")))


@unittest.skipUnless(shutil.which("sfdisk") and shutil.which("mkfs.erofs") and shutil.which("zstd"), "needs sfdisk, mkfs.erofs and zstd")
class Backup(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        os.environ.pop("QUARTZ_INSTALL_FIXTURE", None)
        cls.dir = tempfile.mkdtemp(dir=os.environ.get("QUARTZ_TEST_DIR"))
        cls.disk = os.path.join(cls.dir, "stock.img")
        subprocess.run([sys.executable, os.path.join(here, "make-stock-disk.py"), cls.disk, "1"], check=True, capture_output=True)
        cls.store = os.path.join(cls.dir, "store")
        os.makedirs(cls.store)
        os.environ["QUARTZ_INSTALL_STORE"] = cls.store

    @classmethod
    def tearDownClass(cls):
        os.environ.pop("QUARTZ_INSTALL_STORE", None)
        shutil.rmtree(cls.dir)

    def backup(self, level):
        return gbi.make_backup(self.disk, level, self.store, None, [], lambda *a: None, lambda line: None)

    def test_gpt_and_lp(self):
        with open(self.disk, "rb") as f:
            gpt = gbi.read_gpt(f)
        parts = {p["name"]: p for p in gpt["partitions"]}
        self.assertEqual(len(parts), 38)
        self.assertEqual(parts["userdata"]["number"], 1)
        self.assertEqual(parts["vbmeta_a"]["attributes"], "0x010f000000000000")
        self.assertEqual(parts["KERN-A"]["size_bytes"], 512)
        with tempfile.NamedTemporaryFile() as sup:
            with open(self.disk, "rb") as f:
                f.seek(parts["super"]["first_lba"] * 512)
                sup.write(f.read(parts["super"]["size_bytes"]))
                sup.flush()
            lp = gbi.lp_partitions(sup.name)
        self.assertEqual(len(lp["vendor_a"]), 1)
        self.assertEqual(lp["vendor_b"], [])

    def test_levels_and_damage(self):
        m = self.backup("required")
        self.assertEqual(m["not_included"], ["super", "userdata"])
        self.assertTrue(m["verified"])
        directory = gbi.backup_dir(self.store, m["id"])
        self.assertEqual(gbi.verify_backup(directory, m, lambda n: None), [])
        listed = gbi.list_backups(self.store)
        self.assertEqual([(b["id"], b["level"], b["verified"]) for b in listed], [(m["id"], "required", True)])
        # one flipped byte in one stream has to be noticed
        victim = os.path.join(directory, [p for p in m["partitions"] if p["name"] == "persist"][0]["file"])
        with open(victim, "r+b") as f:
            f.seek(os.path.getsize(victim) // 2)
            byte = f.read(1)
            f.seek(-1, 1)
            f.write(bytes([byte[0] ^ 1]))
        errors = gbi.verify_backup(directory, m, lambda n: None)
        self.assertEqual(len(errors), 1)
        self.assertIn("persist", errors[0])
        shutil.rmtree(directory)

    def test_full_restore_is_exact(self):
        m = self.backup("full")
        self.assertEqual(m["not_included"], ["userdata"])
        original = self.disk
        work = os.path.join(self.dir, "victim.img")
        shutil.copyfile(original, work)
        # stand in for an install: a new table and noise over the start
        subprocess.run(["sfdisk", "-q", "--no-reread", work], input=b"label: gpt\nsize=64MiB\nsize=128MiB\n", check=True)
        with open(work, "r+b") as f:
            f.seek(2 * gbi.MIB)
            f.write(os.urandom(600 * gbi.MIB))
        r = gbi.Restorer(m["id"], work, None, True)
        r.device, r.dir, r.manifest, r.total = work, gbi.backup_dir(self.store, m["id"]), m, gbi.backup_payload_bytes(m)
        with contextlib.redirect_stdout(io.StringIO()):
            for step in ("verify_backup", "partition_table", "partitions", "verify"):
                getattr(r, "step_" + step)()
        with open(original, "rb") as a, open(work, "rb") as b:
            gpt = gbi.read_gpt(a)
            self.assertEqual(gbi.read_gpt(b), gpt)
            for offset, length in [(0, gpt["first_usable_lba"] * 512),
                                   ((gpt["last_usable_lba"] + 1) * 512, gpt["disk_bytes"] - (gpt["last_usable_lba"] + 1) * 512)]:
                a.seek(offset); b.seek(offset)
                self.assertEqual(a.read(length), b.read(length), "partition table bytes")
            for p in gpt["partitions"]:
                if p["name"] == "userdata":
                    continue
                a.seek(p["first_lba"] * 512); b.seek(p["first_lba"] * 512)
                self.assertEqual(a.read(p["size_bytes"]), b.read(p["size_bytes"]), p["name"])
        shutil.rmtree(gbi.backup_dir(self.store, m["id"]))


if __name__ == "__main__":
    unittest.main()
