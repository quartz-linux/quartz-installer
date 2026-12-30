# drives a qemu aarch64 virtual machine over its serial console. used by the
# test scripts next to it. emulated (tcg) unless QUARTZ_TEST_KVM is set, so
# everything is slow but nothing needs root, kvm or an arm machine.
import atexit, json, os, re, select, socket, struct, subprocess, sys, time


def unpack_zboot(vmlinuz, out):
    """fedora's vmlinuz is an efi zboot image. qemu's -kernel wants the arm64 Image inside."""
    with open(vmlinuz, "rb") as f:
        head = f.read(64)
        if head[:8] != b"MZ\0\0zimg":
            with open(out, "wb") as o:
                o.write(head + f.read())
            return
        offset, size = struct.unpack_from("<II", head, 8)
        f.seek(offset)
        payload = f.read(size)
    with open(out, "wb") as o:
        subprocess.run(["zstd", "-dc"], input=payload, stdout=o, check=True)


class VM:
    def __init__(self, kernel, initrd, append, disks, log, memory="6G", usb_disks=(), virtio_disks=(), quartz=True, screen=None):
        # emulated by default, so it runs anywhere. on an arm64 machine with kvm
        # (QUARTZ_TEST_KVM=1) the same tests take minutes instead of an hour.
        self.kvm = bool(os.environ.get("QUARTZ_TEST_KVM"))
        if self.kvm:
            machine, accel, cpu = "virt,gic-version=host", "kvm", "host"
        else:
            machine, accel, cpu = "virt,gic-version=3", "tcg,thread=multi", "cortex-a76"
        args = ["qemu-system-aarch64", "-M", machine, "-accel", accel, "-cpu", cpu,
                "-smp", "8", "-m", memory, "-kernel", kernel, "-append", append,
                "-display", "none", "-monitor", "none", "-serial", "stdio", "-no-reboot", "-nic", "none"]
        if initrd:
            args += ["-initrd", initrd]
        for i, path in enumerate(disks):
            args += ["-drive", "if=none,id=nvme%d,format=raw,file=%s" % (i, path), "-device", "nvme,drive=nvme%d,serial=test%d" % (i, i)]
        # helper disks go on virtio, so the one nvme disk is always nvme0n1 like the laptop's
        for i, path in enumerate(virtio_disks):
            args += ["-drive", "if=none,id=vd%d,format=raw,file=%s" % (i, path), "-device", "virtio-blk-pci,drive=vd%d" % i]
        if usb_disks:
            args += ["-device", "qemu-xhci"]
        for i, path in enumerate(usb_disks):
            args += ["-drive", "if=none,id=usb%d,format=raw,file=%s" % (i, path), "-device", "usb-storage,drive=usb%d,removable=on" % i]
        self.qmp = None
        if screen:
            # a display and keyboard like the laptop's, for driving what's on tty1:
            # the panel's resolution, keys and screen dumps over qmp
            self.qmp_path = log + ".qmp"
            if os.path.exists(self.qmp_path):
                os.remove(self.qmp_path)
            if "qemu-xhci" not in args:
                args += ["-device", "qemu-xhci"]
            args += ["-device", "virtio-gpu-pci,xres=%d,yres=%d" % screen, "-device", "usb-kbd",
                     "-qmp", "unix:%s,server=on,wait=off" % self.qmp_path]
        if quartz:
            # the backend only installs on the laptop, which it knows by its
            # devicetree. give the virtual machine the laptop's board name on
            # top of its own, so the tests go down the same path the laptop does.
            dtb = log + ".dtb"
            dump = [a + ",dumpdtb=" + dtb if a == machine else a for a in args]
            subprocess.run(dump, check=True, stdin=subprocess.DEVNULL, capture_output=True)
            subprocess.run(["fdtput", "-t", "s", dtb, "/", "compatible", "google,quartz", "linux,dummy-virt"], check=True)
            subprocess.run(["fdtput", "-t", "s", dtb, "/", "model", "Google Quartz (test machine)"], check=True)
            args += ["-dtb", dtb]
        self.log = open(log, "wb")
        self.proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0)
        # a test that dies must not leave its machine running with the disk images locked
        atexit.register(self.proc.kill)
        self.buf = b""

    def expect(self, pattern, timeout):
        # the waits are sized for the emulated machine. with kvm everything is
        # many times faster, and a machine that hangs should fail the stage soon.
        if self.kvm:
            timeout = max(60, timeout / 5)
        end = time.time() + timeout
        rx = re.compile(pattern.encode() if isinstance(pattern, str) else pattern)
        while True:
            m = rx.search(self.buf)
            if m:
                before = self.buf[:m.end()]
                self.buf = self.buf[m.end():]
                return m, before.decode(errors="replace")
            left = end - time.time()
            if left <= 0 or self.proc.poll() is not None:
                raise TimeoutError("no %r within %ds. last output:\n%s" % (pattern, timeout, self.buf[-1500:].decode(errors="replace")))
            if select.select([self.proc.stdout], [], [], min(left, 5))[0]:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                self.log.write(chunk)
                self.log.flush()
                self.buf += chunk

    def send(self, text):
        self.proc.stdin.write(text.encode())

    def shell(self, timeout=600):
        """waits for the root prompt and makes the console easy to parse."""
        self.expect(r"\]# $", timeout)
        self.send("stty -echo cols 250; dmesg -n 1; export TERM=dumb; PS1=''\n")
        time.sleep(1)
        self.run("true")

    def run(self, command, timeout=120, quiet=False):
        self.send("%s; echo \"@@RC=$?@@\"\n" % command)
        m, out = self.expect(r"@@RC=(\d+)@@\r?\n", timeout)
        out = out[:out.rfind("@@RC=")].replace("\r", "")
        # the shell marks each command with terminal control sequences
        out = re.sub(r"\x1b\][^\x1b\x07]*(\x1b\\|\x07)|\x1b\[[0-9;?]*[A-Za-z]", "", out)
        if not quiet:
            sys.stdout.write("vm$ %s\n%s" % (command, out))
            sys.stdout.flush()
        return int(m.group(1)), out

    def poweroff(self):
        self.send("poweroff\n")
        try:
            self.proc.wait(180)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log.close()

    # the display side, when the machine was started with screen=(width, height)

    def command(self, name, **arguments):
        if self.qmp is None:
            for _ in range(50):
                try:
                    sock = socket.socket(socket.AF_UNIX)
                    sock.connect(self.qmp_path)
                    break
                except OSError:
                    time.sleep(0.2)
            self.qmp = sock.makefile("rw")
            self.qmp.readline()
            self.command("qmp_capabilities")
        self.qmp.write(json.dumps({"execute": name, "arguments": arguments}) + "\n")
        self.qmp.flush()
        while True:
            reply = json.loads(self.qmp.readline())
            if "return" in reply or "error" in reply:
                return reply

    def key(self, *names, hold=80):
        """one key press, or a chord: key("shift", "a")."""
        self.command("send-key", keys=[{"type": "qcode", "data": n} for n in names], **{"hold-time": hold})
        time.sleep(0.25)

    KEYS = {" ": ("spc",), "-": ("minus",), "_": ("shift", "minus"), ".": ("dot",), "/": ("slash",), ",": ("comma",),
            "=": ("equal",), "!": ("shift", "1"), "@": ("shift", "2"), "#": ("shift", "3")}

    def type(self, text):
        for ch in text:
            if ch in self.KEYS:
                self.key(*self.KEYS[ch])
            elif ch.isupper():
                self.key("shift", ch.lower())
            else:
                self.key(ch)

    def shot(self, path):
        time.sleep(1.5)
        self.command("screendump", filename=path, format="png")
        time.sleep(0.5)
