//! runs the real binary against the mock backend in a pty, walks every screen
//! and saves what the terminal showed as text under shots/.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::num::NonZero;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ENTER: &str = "\r";
const ESC: &str = "\x1b";
const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const TAB: &str = "\t";
const BACKTAB: &str = "\x1b[Z";
const CTRL_C: &str = "\x03";

const PASSWORD: &str = "not-a-real-secret";
const PASSPHRASE: &str = "not a real passphrase 9";

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct Term {
    master: File,
    child: Child,
    parser: vt100::Parser,
    size: (u16, u16),
    dir: PathBuf,
}

impl Term {
    /// `name` keeps each run's scratch files apart, since tests run side by side
    fn start(name: &str, size: (u16, u16), scenario: &str, args: &[&str]) -> Term {
        Self::start_with(name, size, scenario, args, None)
    }

    fn start_with(
        name: &str,
        size: (u16, u16),
        scenario: &str,
        args: &[&str],
        backend: Option<&str>,
    ) -> Term {
        let (cols, rows) = size;
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{cols}x{rows}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("run")).unwrap();

        let winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut master, mut slave) = (0, 0);
        // SAFETY: both out pointers are valid, and the fds are owned right after
        let (master, slave) = unsafe {
            let rc = libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &winsize,
            );
            assert_eq!(rc, 0, "openpty failed");
            libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK);
            (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };

        // the mock is found on the path, as the real backend will be, which also
        // keeps this checkout's location out of the saved screens
        let path = format!(
            "{}:{}",
            crate_dir().join("mock").display(),
            std::env::var("PATH").unwrap()
        );
        // QUARTZ_TUI_E2E_BIN runs another build through the same walk, for
        // example the aarch64 one under qemu
        let bin =
            std::env::var("QUARTZ_TUI_E2E_BIN").unwrap_or(env!("CARGO_BIN_EXE_quartz-tui").into());
        let mut command = Command::new(bin);
        command
            .args(args)
            .current_dir(&dir)
            .env("PATH", path)
            .env_remove("QUARTZ_INSTALL")
            .env("QUARTZ_MOCK", scenario)
            .env("QUARTZ_MOCK_DELAY", "0.12")
            .env("QUARTZ_MOCK_KEEP", &dir)
            .env("QUARTZ_MOCK_PASSPHRASE", PASSPHRASE)
            .env("QUARTZ_INSTALL_LOG", "quartz-install.log")
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("TERM", "linux")
            .env("LANG", "C.UTF-8")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        if let Some(backend) = backend {
            command.env("QUARTZ_INSTALL", backend);
        }
        // SAFETY: only async-signal-safe calls between fork and exec
        unsafe {
            command.pre_exec(|| {
                // a session of its own with the pty as controlling terminal, like a login on a console
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        Term {
            master,
            child,
            parser: vt100::Parser::new(NonZero::new(rows).unwrap(), NonZero::new(cols).unwrap(), 0),
            size,
            dir,
        }
    }

    fn pump(&mut self) -> bool {
        let mut buf = [0u8; 65536];
        let mut any = false;
        while let Ok(n) = self.master.read(&mut buf) {
            if n == 0 {
                break;
            }
            self.parser.process(&buf[..n]);
            any = true;
        }
        any
    }

    fn screen(&self) -> String {
        let text = self.parser.screen().contents();
        text.lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    fn wait_for(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.pump();
            if self.screen().contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "never saw {text:?}. the screen was:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// waits for output to stop, or long enough that a screen which keeps
    /// updating (the progress bar) has been drawn at least once more
    fn settle(&mut self) {
        let start = Instant::now();
        let mut quiet = Instant::now();
        while quiet.elapsed() < Duration::from_millis(90)
            && start.elapsed() < Duration::from_millis(400)
        {
            if self.pump() {
                quiet = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn keys(&mut self, keys: &[&str]) {
        for key in keys {
            self.master.write_all(key.as_bytes()).unwrap();
            // one at a time, so a lone esc isn't read as the start of an arrow key
            self.settle();
        }
    }

    fn typed(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).unwrap();
        self.settle();
    }

    fn shot(&mut self, name: &str) {
        self.settle();
        let (cols, rows) = self.size;
        let dir = crate_dir().join("shots").join(format!("{cols}x{rows}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{name}.txt")), self.screen()).unwrap();
    }

    fn exit_code(&mut self) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            if let Some(status) = self.child.try_wait().unwrap() {
                self.pump();
                return status.code().expect("ended by a signal");
            }
            assert!(
                Instant::now() < deadline,
                "still running. the screen was:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// from the first screen to the summary with the same answers each time.
    /// `stock` says whether the backup screen is on the way.
    fn walk_to_summary(&mut self, stock: bool) {
        self.wait_for("Install media");
        self.keys(&[ENTER]);
        self.wait_for("Contents");
        self.keys(&[ENTER]);
        if stock {
            self.wait_for("Backup store");
            self.keys(&[ENTER]);
        }
        self.wait_for("signed for this laptop");
        self.keys(&[ENTER]);
        self.wait_for("amplifier limit");
        self.keys(&[ENTER]);
        self.wait_for("Filter:");
        self.keys(&[ENTER]);
        self.wait_for("Full name");
        self.fill_user();
        self.keys(&[ENTER]);
        self.wait_for("Encrypt the disk");
        self.keys(&[ENTER]);
        self.wait_for("Root account");
    }

    /// on the encryption screen: turns it on and types the passphrase twice
    fn fill_passphrase(&mut self) {
        self.typed(" ");
        self.wait_for("Passphrase again");
        self.keys(&[TAB]);
        self.typed(PASSPHRASE);
        self.keys(&[TAB]);
        self.typed(PASSPHRASE);
    }

    fn fill_user(&mut self) {
        self.typed("Sam Example");
        self.keys(&[TAB, TAB]);
        self.typed(PASSWORD);
        self.keys(&[TAB]);
        self.typed(PASSWORD);
    }

    fn kept(&self, name: &str) -> Option<serde_json::Value> {
        let text = fs::read_to_string(self.dir.join(name)).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn quit(&mut self) {
        self.keys(&[CTRL_C]);
        assert_eq!(self.exit_code(), 0);
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const SIZES: [(u16, u16); 2] = [(180, 56), (80, 25)];

fn every_screen(size: (u16, u16)) {
    let mut t = Term::start("walk", size, "normal", &[]);

    t.wait_for("Install media");
    t.shot("01-machine");
    t.keys(&[ENTER]);

    t.wait_for("Everything on /dev/nvme0n1 is erased.");
    t.shot("02-disk");
    t.keys(&[DOWN]);
    t.wait_for("Everything on /dev/sdb is erased.");
    // the install media is listed and can't be reached
    t.keys(&[DOWN, DOWN]);
    assert!(!t.screen().contains("Everything on /dev/sda is erased."));
    t.keys(&[UP, ENTER]);

    // no backup screen: this disk doesn't hold the stock os
    t.wait_for("Every part is in this source.");
    t.shot("04-firmware");
    t.keys(&[DOWN]);
    t.wait_for("Missing from this source.");
    t.shot("04-firmware-incomplete");
    t.keys(&[DOWN]);
    t.wait_for("Without the firmware these don't work");
    t.shot("04-firmware-none");
    t.keys(&[UP, UP, ENTER]);

    t.wait_for("amplifier limit");
    t.shot("05-speakers");
    t.keys(&[ENTER]);

    t.wait_for("Filter:");
    t.shot("06-region");
    t.typed("melb");
    t.wait_for("> Australia/Melbourne");
    t.shot("06-region-filtered");
    t.typed("zzz");
    t.wait_for("No matches");
    // esc drops the filter and stays on the screen
    t.keys(&[ESC]);
    t.wait_for("Australia/Lord_Howe");
    // leaving the keyboard list loads the layout. the tests aren't root on a
    // console, so it says what it would have run.
    t.keys(&[TAB, TAB]);
    t.typed("colemak");
    t.wait_for("> us-colemak");
    t.keys(&[TAB]);
    t.wait_for("Would run: loadkeys us-colemak");
    t.typed("arstdhneio");
    t.wait_for("[arstdhneio");
    t.shot("06-region-layout-test");
    t.keys(&[BACKTAB, ESC, UP, UP]);
    t.wait_for("> us ");
    t.keys(&[ENTER]);
    t.wait_for("Full name");
    t.wait_for("Would run: loadkeys us ");

    t.wait_for("Full name");
    t.shot("07-user");
    t.keys(&[ENTER]);
    t.wait_for("Enter a username.");
    t.shot("07-user-errors");
    // the failed enter left the focus on the first field with an error
    t.keys(&[BACKTAB]);
    t.fill_user();
    assert!(
        !t.screen().contains(PASSWORD),
        "the password is drawn in the clear"
    );
    t.keys(&[TAB]);
    t.wait_for("space change");
    t.shot("07-user-filled");
    // esc and enter: back and next keep what was entered
    t.keys(&[ESC]);
    t.wait_for("Filter:");
    t.keys(&[ENTER]);
    t.wait_for("[sam ");
    t.keys(&[ENTER]);

    // off until asked for, and enter goes on without it
    t.wait_for("[ ] not encrypted");
    assert!(!t.screen().contains("Passphrase"));
    t.shot("08-encryption");
    t.typed(" ");
    t.wait_for("[x] a passphrase is asked for at every start");
    t.wait_for("Passphrase again");
    t.shot("08-encryption-on");
    t.keys(&[ENTER]);
    t.wait_for("Enter a passphrase.");
    t.typed(PASSPHRASE);
    t.keys(&[TAB]);
    t.typed("something else");
    t.keys(&[ENTER]);
    t.wait_for("The passphrases don't match.");
    t.shot("08-encryption-errors");
    for _ in "something else".chars() {
        t.keys(&["\x7f"]);
    }
    t.typed(PASSPHRASE);
    assert!(
        !t.screen().contains(PASSPHRASE),
        "the passphrase is drawn in the clear"
    );
    t.shot("08-encryption-filled");
    // esc and enter: back and next keep what was entered
    t.keys(&[ESC]);
    t.wait_for("Full name");
    t.keys(&[ENTER]);
    t.wait_for("Passphrase again");
    t.keys(&[ENTER]);

    t.wait_for("Type erase and press enter to start:");
    let screen = t.screen();
    assert!(screen.contains("Australia/Melbourne"));
    assert!(
        screen.contains("On: the passphrase is needed at every start"),
        "{screen}"
    );
    assert!(!screen.contains(PASSPHRASE));
    t.shot("08-summary");
    t.keys(&[ENTER]);
    t.wait_for("Type the word erase to start.");
    t.shot("08-summary-not-confirmed");
    assert!(
        t.kept("answers.json").is_none(),
        "the backend ran before the confirm"
    );
    t.typed("erase");
    t.keys(&[ENTER]);

    t.wait_for("Installing on /dev/nvme0n1");
    t.wait_for("[>]  4  Partitioning");
    t.shot("09-progress");
    t.keys(&[CTRL_C]);
    t.wait_for("ctrl+c is ignored");
    t.shot("09-progress-ctrl-c");
    t.typed("l");
    t.wait_for("mock: ");
    t.shot("09-progress-log");
    t.typed("l");

    t.wait_for("Fedora is installed on /dev/nvme0n1.");
    t.shot("10-done");
    t.keys(&[DOWN, DOWN, ENTER]);
    assert_eq!(t.exit_code(), 0);

    let seen = t.kept("answers.json").unwrap();
    assert_eq!(seen["disk"], "/dev/nvme0n1");
    assert_eq!(seen["confirm_erase"], true);
    assert_eq!(seen["timezone"], "Australia/Melbourne");
    assert_eq!(seen["locale"], "en_AU.UTF-8");
    assert_eq!(seen["keymap"], "us");
    assert_eq!(seen["hostname"], "quartz");
    assert_eq!(seen["speaker_profile"], "quiet");
    assert_eq!(seen["firmware_source"], "installed:/dev/nvme0n1");
    assert_eq!(seen["backup"], "none");
    assert_eq!(seen["user"]["name"], "sam");
    assert_eq!(seen["user"]["fullname"], "Sam Example");
    assert_eq!(seen["user"]["admin"], true);
    assert!(
        seen["user"]["password_hash"]
            .as_str()
            .unwrap()
            .starts_with("$6$")
    );
    assert!(seen["root_password_hash"].is_null());
    assert!(!seen.to_string().contains(PASSWORD));
    // the passphrase went to the backend's standard input and isn't in the answers
    assert_eq!(seen["encrypt"], true);
    assert!(!seen.to_string().contains(PASSPHRASE));
    let stdin = t.kept("stdin.json").unwrap();
    assert_eq!(stdin["length"], PASSPHRASE.len());
    assert_eq!(stdin["expected"], true);

    let log = fs::read_to_string(t.dir.join("quartz-install.log")).unwrap();
    assert!(!log.contains(PASSWORD));
    assert!(!log.contains(PASSPHRASE));
    // the answers file holds password hashes and isn't left behind
    assert_eq!(fs::read_dir(t.dir.join("run")).unwrap().count(), 0);
}

#[test]
fn every_screen_at_both_sizes() {
    for size in SIZES {
        every_screen(size);
    }
}

#[test]
fn a_failed_install_offers_the_way_back() {
    for size in SIZES {
        let mut t = Term::start("fail", size, "fail", &[]);
        t.walk_to_summary(false);
        t.wait_for("Type erase");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("unsquashfs ended with status 1");
        t.wait_for("Back to summary");
        assert!(t.screen().contains("/dev/nvme0n1 has been written to."));
        t.shot("11-failed");
        t.keys(&[ENTER]);
        t.wait_for("Type erase and press enter to start:");
        // back on the summary nothing is confirmed any more
        t.keys(&[ENTER]);
        t.wait_for("Type the word erase to start.");
        t.quit();
    }
}

#[test]
fn another_machine_is_a_hard_stop() {
    for size in SIZES {
        let mut t = Term::start("other-machine", size, "not-quartz,offline,backups", &[]);
        t.wait_for("This machine is not an HP Googlebook 14");
        let screen = t.screen();
        assert!(screen.contains("Lenovo ThinkPad X13s Gen 1"), "{screen}");
        // the attribution the licence notice asks for, on the first screen at both sizes
        assert!(
            screen.contains("Quartz Linux by Charlie Hamazato (chardidathing)"),
            "{screen}"
        );
        assert!(screen.contains("https://chardidath.ing"), "{screen}");
        assert!(!screen.contains("Install Fedora"), "{screen}");
        assert!(!screen.contains("Restore a backup"), "{screen}");
        t.shot("01-machine-not-quartz");
        // nothing leads on: the only choices leave the installer
        t.keys(&[TAB, ESC, UP]);
        t.typed("iv ");
        t.keys(&[ENTER]);
        assert_eq!(t.exit_code(), 0);
        t.wait_for("run quartz-install-tui to open the installer again");
        assert!(t.kept("answers.json").is_none());
        assert!(t.kept("restore.json").is_none());
    }
    // SAFETY: no preconditions
    if unsafe { libc::geteuid() } != 0 {
        let mut t = Term::start("other-machine-off", (80, 25), "not-quartz", &[]);
        t.wait_for("This machine is not an HP Googlebook 14");
        t.keys(&[DOWN, ENTER]);
        assert_eq!(t.exit_code(), 0);
        t.wait_for("not root, so not running: systemctl poweroff");
    }
}

#[test]
fn stock_disk_with_a_backup() {
    for size in SIZES {
        let mut t = Term::start("stock", size, "stock,backups", &[]);
        t.wait_for("Install media");
        t.keys(&[ENTER]);
        t.wait_for("holds the stock OS");
        t.shot("02-disk-stock");
        t.keys(&[ENTER]);
        t.wait_for("(*) Required");
        assert!(
            t.screen()
                .contains("2 backups are already on the install media.")
        );
        t.shot("03-backup");
        t.keys(&[DOWN]);
        t.wait_for("(*) Full");
        t.keys(&[ENTER]);
        t.wait_for("Stock system on /dev/nvme0n1");
        t.shot("04-firmware-stock");
        // back and next pass through the backup screen and keep the choice
        t.keys(&[ESC]);
        t.wait_for("(*) Full");
        t.keys(&[ENTER, ENTER, ENTER, ENTER]);
        t.wait_for("Full name");
        t.fill_user();
        t.keys(&[ENTER, ENTER]);
        t.wait_for("Type erase and press enter to start:");
        let screen = t.screen();
        assert!(
            screen.contains("Full, up to 24 GB, to the install media"),
            "{screen}"
        );
        assert!(
            screen.contains("None: the disk is not encrypted"),
            "{screen}"
        );
        t.shot("08-summary-stock-backup");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("[>]  3  Backing up the stock system");
        t.shot("09-progress-backup");
        t.wait_for("Fedora is installed on /dev/nvme0n1.");
        let seen = t.kept("answers.json").unwrap();
        assert_eq!(seen["backup"], "full");
        assert_eq!(seen["firmware_source"], "stock:/dev/nvme0n1");
        assert_eq!(seen["encrypt"], false);
        assert!(
            t.kept("stdin.json").is_none(),
            "nothing is sent when the disk isn't encrypted"
        );
        t.quit();
    }
}

#[test]
fn a_backup_that_fails_its_check_stops_the_install() {
    for size in SIZES {
        let mut t = Term::start("backup-fail", size, "stock,backup-fail", &[]);
        t.walk_to_summary(true);
        t.wait_for("Required, up to 2.1 GB, to the install media");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("The backup doesn't match the disk");
        t.wait_for("/dev/nvme0n1 was not changed.");
        t.shot("11-failed-backup");
        t.quit();
    }
}

#[test]
fn a_full_backup_that_does_not_fit() {
    for size in SIZES {
        let mut t = Term::start("too-big", size, "stock,full-too-big", &[]);
        t.wait_for("Install media");
        t.keys(&[ENTER, ENTER]);
        t.wait_for("(-) Full");
        assert!(t.screen().contains("up to 71 GB, 33 GB more than is free"));
        t.shot("03-backup-full-too-big");
        // down skips the level that doesn't fit
        t.keys(&[DOWN]);
        t.wait_for("(*) None");
        t.shot("03-backup-none");
        t.quit();
    }
}

#[test]
fn stock_disk_with_no_store_and_no_firmware_source() {
    for size in SIZES {
        let mut t = Term::start("bare", size, "stock,no-store,no-firmware", &[]);
        t.wait_for("No source found");
        t.keys(&[ENTER, ENTER]);
        t.wait_for("None on the install media, so no backup can be made");
        t.wait_for("(*) None");
        t.shot("03-backup-no-store");
        t.keys(&[UP, ENTER]);
        t.wait_for("The disk chosen for the install holds the stock OS.");
        t.shot("04-firmware-none-stock");
        t.keys(&[ENTER]);
        t.wait_for("amplifier limit");
        t.keys(&[DOWN]);
        t.shot("05-speakers-loud");
        t.keys(&[ENTER, ENTER]);
        t.wait_for("Full name");
        t.fill_user();
        // not an administrator, which brings the root password fields in
        t.keys(&[TAB]);
        t.typed(" ");
        t.wait_for("Root password again");
        t.keys(&[TAB]);
        t.typed(PASSWORD);
        t.keys(&[TAB]);
        t.typed(PASSWORD);
        t.shot("07-user-not-admin");
        t.keys(&[ENTER]);
        t.wait_for("Encrypt the disk");
        // the longest summary there is: every warning, and encryption on
        t.fill_passphrase();
        t.keys(&[ENTER]);
        t.wait_for("Type erase and press enter to start:");
        let screen = t.screen();
        assert!(screen.contains("No firmware source is chosen"), "{screen}");
        assert!(
            screen.contains("None: the stock OS is not saved"),
            "{screen}"
        );
        t.shot("08-summary-stock-nothing-saved");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("Fedora is installed on /dev/nvme0n1.");
        t.wait_for("No device firmware was installed");
        t.shot("10-done-warnings");
        let seen = t.kept("answers.json").unwrap();
        assert_eq!(seen["backup"], "none");
        assert_eq!(seen["firmware_source"], "none");
        assert_eq!(seen["speaker_profile"], "loud");
        assert_eq!(seen["user"]["admin"], false);
        assert!(
            seen["root_password_hash"]
                .as_str()
                .unwrap()
                .starts_with("$6$")
        );
        t.quit();
    }
}

#[test]
fn backend_validation_errors_land_on_their_screen() {
    for size in SIZES {
        let mut t = Term::start("validate", size, "validate-error", &[]);
        t.walk_to_summary(false);
        t.wait_for("quartz is already used on this network.");
        t.shot("08-summary-backend-error");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("Full name");
        assert!(
            t.screen()
                .contains("quartz is already used on this network.")
        );
        t.shot("07-user-backend-error");
        t.quit();
        assert!(
            t.kept("answers.json").is_none(),
            "an install started despite the errors"
        );
    }
}

#[test]
fn a_passphrase_the_backend_refuses_leads_back_to_its_screen() {
    for size in SIZES {
        let mut t = Term::start("passphrase", size, "passphrase-error", &[]);
        t.wait_for("Install media");
        t.keys(&[ENTER, ENTER, ENTER, ENTER, ENTER]);
        t.wait_for("Full name");
        t.fill_user();
        t.keys(&[ENTER]);
        t.wait_for("Encrypt the disk");
        t.fill_passphrase();
        t.keys(&[ENTER]);
        t.wait_for("can't be typed at start-up.");
        t.wait_for("Enter goes to the screen with the first one.");
        t.keys(&[ENTER]);
        t.wait_for("Passphrase again");
        assert!(t.screen().contains("can't be typed at start-up."));
        t.shot("08-encryption-backend-error");
        t.quit();
        assert!(
            t.kept("answers.json").is_none(),
            "an install started despite the errors"
        );
    }
}

#[test]
fn an_encrypted_earlier_install_is_no_firmware_source() {
    for size in SIZES {
        let mut t = Term::start("encrypted", size, "encrypted", &[]);
        t.wait_for("Install media");
        t.keys(&[ENTER, ENTER]);
        t.wait_for("The install on /dev/nvme0n1 is encrypted");
        let screen = t.screen();
        assert!(!screen.contains("install already on"), "{screen}");
        assert!(screen.contains("quartz-firmware.tar"), "{screen}");
        t.shot("04-firmware-encrypted-install");
        t.quit();
    }
}

#[test]
fn a_missing_backend_is_reported() {
    for size in SIZES {
        let mut t = Term::start_with(
            "no-backend",
            size,
            "normal",
            &[],
            Some("/nonexistent/quartz-install"),
        );
        t.wait_for("The installer backend could not be run.");
        t.shot("00-backend-missing");
        t.keys(&[ENTER]);
        t.wait_for("The installer backend could not be run.");
        t.quit();
    }
}

#[test]
fn checking_and_restoring_a_backup() {
    for size in SIZES {
        let mut t = Term::start("restore", size, "backups", &[]);
        t.wait_for("2 on the install media");
        t.keys(&[DOWN]);
        t.wait_for("A backup made by this installer is written back");
        t.shot("01-machine-restore");
        t.keys(&[ENTER]);
        t.wait_for("20261228-091452-full");
        t.shot("20-backups");
        t.keys(&[DOWN]);
        t.wait_for("Not checked since it was made.");
        t.typed("v");
        t.wait_for("Checking 20261230-140211-required");
        t.wait_for("[>]  1  Checking the backup");
        t.shot("21-check-progress");
        t.wait_for("20261230-140211-required was checked and is intact.");
        t.shot("20-backups-after-check");
        assert_eq!(
            t.kept("verify.json").unwrap()["backup"],
            "20261230-140211-required"
        );

        t.keys(&[UP, ENTER]);
        t.wait_for("Everything on /dev/nvme0n1 is erased and replaced with the backup.");
        t.shot("22-restore-confirm");
        t.keys(&[ENTER]);
        t.wait_for("Type the word erase to start.");
        assert!(
            t.kept("restore.json").is_none(),
            "the restore ran before the confirm"
        );
        // esc and enter again: the word has to be typed afresh
        t.typed("erase");
        t.keys(&[ESC]);
        t.wait_for("Made");
        t.keys(&[ENTER]);
        t.wait_for("Restore to");
        t.keys(&[ENTER]);
        t.wait_for("Type the word erase to start.");
        assert!(t.kept("restore.json").is_none());
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("Restoring 20261228-091452-full to /dev/nvme0n1");
        t.wait_for("[>]  4  Writing the partitions");
        t.keys(&[CTRL_C, ESC]);
        t.shot("23-restore-progress");
        t.wait_for("20261228-091452-full is restored to /dev/nvme0n1.");
        t.shot("24-restore-done");
        let sent = t.kept("restore.json").unwrap();
        assert_eq!(sent["backup"], "20261228-091452-full");
        assert_eq!(sent["disk"], "/dev/nvme0n1");
        t.keys(&[DOWN, DOWN, ENTER]);
        assert_eq!(t.exit_code(), 0);
    }
}

#[test]
fn restoring_a_required_backup_says_what_is_missing() {
    for size in SIZES {
        let mut t = Term::start("restore-partial", size, "backups", &[]);
        t.wait_for("Install media");
        t.keys(&[DOWN, ENTER]);
        t.wait_for("20261228-091452-full");
        t.keys(&[DOWN, ENTER]);
        t.wait_for("A required backup is not a complete copy of the disk.");
        t.shot("22-restore-confirm-required");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("20261230-140211-required is restored to /dev/nvme0n1.");
        let screen = t.screen();
        assert!(screen.contains("super, userdata"), "{screen}");
        assert!(screen.contains("was not in this"), "{screen}");
        t.shot("24-restore-done-required");
        t.quit();
    }
}

#[test]
fn a_damaged_backup_and_a_failed_restore() {
    for size in SIZES {
        let mut t = Term::start("damaged", size, "backups,backup-fail,restore-fail", &[]);
        t.wait_for("Install media");
        t.keys(&[DOWN, ENTER]);
        t.wait_for("20261228-091452-full");
        t.typed("v");
        t.wait_for("modem_a.img doesn't match its checksum");
        t.wait_for("Back to backups");
        t.shot("25-check-failed");
        t.keys(&[ENTER]);
        t.wait_for("Made");
        t.keys(&[ENTER]);
        t.wait_for("Restore to");
        t.typed("erase");
        t.keys(&[ENTER]);
        t.wait_for("input/output error at 11.2 GiB");
        t.wait_for("/dev/nvme0n1 has been written to.");
        t.shot("26-restore-failed");
        t.quit();
    }
}

#[test]
fn a_check_can_be_stopped() {
    let mut t = Term::start("stop-check", (80, 25), "backups,slow", &[]);
    t.wait_for("Install media");
    t.keys(&[DOWN, ENTER]);
    t.wait_for("20261228-091452-full");
    t.typed("v");
    t.wait_for("[>]  1  Checking the backup");
    t.keys(&[ESC]);
    t.wait_for("Stopped on request.");
    t.quit();
}

#[test]
fn no_backups_to_restore() {
    for size in SIZES {
        let mut t = Term::start("no-backups", size, "normal", &[]);
        t.wait_for("Install media");
        t.keys(&[DOWN, ENTER]);
        t.wait_for("No backups on the install media.");
        t.shot("20-backups-none");
        t.keys(&[ENTER]);
        t.typed("v");
        t.keys(&[ESC]);
        t.wait_for("Install media");
        t.quit();
    }
}

#[test]
fn ascii_borders_and_a_small_screen() {
    let mut t = Term::start("ascii", (80, 25), "normal", &["--ascii"]);
    t.wait_for("Install media");
    let screen = t.screen();
    assert!(screen.contains("+ Machine -"), "{screen}");
    assert!(screen.is_ascii(), "{screen}");
    t.shot("01-machine-ascii");
    t.quit();

    let mut t = Term::start("tiny", (60, 20), "normal", &[]);
    t.wait_for("The screen is too small");
    t.quit();
}

#[test]
fn restart_is_only_run_by_root() {
    // SAFETY: no preconditions
    if unsafe { libc::geteuid() } == 0 {
        // as root this would restart the machine running the tests
        return;
    }
    let mut t = Term::start("restart", (80, 25), "normal", &[]);
    t.walk_to_summary(false);
    t.wait_for("Type erase");
    t.typed("erase");
    t.keys(&[ENTER]);
    t.wait_for("Fedora is installed on /dev/nvme0n1.");
    t.keys(&[ENTER]);
    assert_eq!(t.exit_code(), 0);
    t.wait_for("not root, so not running: systemctl reboot");
}
