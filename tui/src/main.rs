use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, SystemTime};

use quartz_tui::app::{App, Cmd, KeymapResult, Msg};
use quartz_tui::backend::{self, Answers, Backend};
use quartz_tui::ui::{self, Theme};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event};

const USAGE: &str = "usage: quartz-install-tui [--ascii]

front end for quartz-install. the backend is taken from QUARTZ_INSTALL,
or found as quartz-install on the path.

  --ascii   draw borders with + - | (also QUARTZ_TUI_ASCII=1, and the
            default when the locale isn't utf-8)
";

enum Exit {
    Quit,
    Shell,
    Restart,
    PowerOff,
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and can't fail
    unsafe { libc::geteuid() == 0 }
}

/// loadkeys changes the layout of the virtual consoles, which only root may do
/// and which means nothing in a terminal emulator or over ssh
fn on_console_as_root() -> bool {
    let tty = fs::read_link("/proc/self/fd/0").unwrap_or_default();
    let vt = tty
        .to_str()
        .and_then(|t| t.strip_prefix("/dev/tty"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    is_root() && vt
}

/// a directory only this user can read, for the answers file
fn private_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ if is_root() => "/run".into(),
        _ => std::env::temp_dir(),
    }
}

fn answers_path() -> PathBuf {
    private_dir().join(format!(
        "quartz-install-answers-{}.json",
        std::process::id()
    ))
}

/// the hashes in here are worth protecting like /etc/shadow, so the file is
/// created private rather than written and then chmodded
fn write_answers(path: &Path, answers: &Answers) -> io::Result<()> {
    let _ = fs::remove_file(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    serde_json::to_writer_pretty(&mut file, answers)?;
    file.write_all(b"\n")
}

/// where the backend left its log, if it wrote one during this job. the
/// backend owns the log file, so this only reports it.
fn find_log(since: SystemTime) -> Option<PathBuf> {
    let written = |path: &PathBuf| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|at| at >= since)
    };
    let named = std::env::var_os("QUARTZ_INSTALL_LOG")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    [Some(PathBuf::from("/var/log/quartz-install.log")), named]
        .into_iter()
        .flatten()
        .find(written)
}

fn ascii_wanted(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--ascii")
        || std::env::var_os("QUARTZ_TUI_ASCII").is_some_and(|v| v == "1")
    {
        return true;
    }
    // the first of these that's set decides the character set, as in libc
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()));
    match locale {
        Some(locale) => {
            let locale = locale.to_lowercase();
            !(locale.contains("utf-8") || locale.contains("utf8"))
        }
        // nothing set: the linux console is utf-8 unless someone turned that off
        None => false,
    }
}

struct Runner {
    backend: Backend,
    tx: Sender<Msg>,
    answers: PathBuf,
    /// pid of the running backend command, 0 when there is none
    child: Arc<AtomicI32>,
    started: SystemTime,
}

impl Runner {
    fn load(&self) {
        let (backend, tx) = (self.backend.clone(), self.tx.clone());
        thread::spawn(move || tx.send(Msg::Loaded(backend.load().map(Box::new))));
    }

    fn validate(&self, seq: u32, answers: Answers) {
        let (backend, tx, path) = (self.backend.clone(), self.tx.clone(), self.answers.clone());
        thread::spawn(move || {
            let result = write_answers(&path, &answers)
                .map_err(|e| format!("{}: {e}", path.display()))
                .and_then(|()| backend.validate(&path, answers.passphrase.as_ref()));
            let _ = fs::remove_file(&path);
            tx.send(Msg::Validated(seq, result))
        });
    }

    fn install(&mut self, answers: Answers) {
        let path = self.answers.clone().into_os_string();
        self.start(vec!["run".into(), "--answers".into(), path], Some(answers));
    }

    /// runs a command that reports json lines and feeds them to the app
    fn start(&mut self, args: Vec<OsString>, answers: Option<Answers>) {
        // a second back from now, since file times can be coarser than the clock
        self.started = SystemTime::now() - Duration::from_secs(1);
        let (backend, tx, path, pid) = (
            self.backend.clone(),
            self.tx.clone(),
            self.answers.clone(),
            self.child.clone(),
        );
        thread::spawn(move || {
            let written = answers
                .as_ref()
                .map_or(Ok(()), |answers| write_answers(&path, answers));
            let passphrase = answers.as_ref().and_then(|a| a.passphrase.as_ref());
            let mut child = match written.and_then(|()| backend.start(&args, passphrase)) {
                Ok(child) => child,
                Err(e) => {
                    let _ = fs::remove_file(&path);
                    let _ = tx.send(Msg::Stderr(format!("could not start the backend: {e}")));
                    return tx.send(Msg::Exited(None));
                }
            };
            pid.store(child.id() as i32, Ordering::SeqCst);
            let stderr = child.stderr.take().map(|stderr| {
                let tx = tx.clone();
                thread::spawn(move || {
                    for line in backend::lines(stderr) {
                        let _ = tx.send(Msg::Stderr(line));
                    }
                })
            });
            if let Some(stdout) = child.stdout.take() {
                for event in backend::lines(stdout).filter_map(|line| backend::parse_event(&line)) {
                    let _ = tx.send(Msg::Event(event));
                }
            }
            // so the last stderr lines are in the log before the end is announced
            if let Some(stderr) = stderr {
                let _ = stderr.join();
            }
            let code = child.wait().ok().and_then(|status| status.code());
            pid.store(0, Ordering::SeqCst);
            let _ = fs::remove_file(&path);
            tx.send(Msg::Exited(code))
        });
    }

    fn keymap(&self, name: String) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = if on_console_as_root() {
                match Command::new("loadkeys").arg(&name).output() {
                    Ok(out) if out.status.success() => KeymapResult::Loaded,
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        let reason = stderr.lines().last().unwrap_or("").trim().to_string();
                        KeymapResult::Failed(if reason.is_empty() {
                            out.status.to_string()
                        } else {
                            reason
                        })
                    }
                    Err(e) => KeymapResult::Failed(e.to_string()),
                }
            } else {
                KeymapResult::Skipped
            };
            tx.send(Msg::Keymap(name, result))
        });
    }

    fn cancel(&self) {
        let pid = self.child.load(Ordering::SeqCst);
        if pid > 0 {
            // the backend tidies up and reports "cancelled" on sigint
            // SAFETY: plain kill(2) on a child that hasn't been waited for yet
            unsafe { libc::kill(pid, libc::SIGINT) };
        }
    }
}

fn run(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    theme: &Theme,
    backend: Backend,
) -> io::Result<Exit> {
    let (tx, rx) = mpsc::channel();
    let mut runner = Runner {
        backend,
        tx,
        answers: answers_path(),
        child: Arc::new(AtomicI32::new(0)),
        started: SystemTime::now(),
    };
    runner.load();
    loop {
        terminal.draw(|f| ui::draw(f, app, theme))?;

        let mut cmds = Vec::new();
        // short enough that progress lines show up as they arrive
        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
        {
            cmds.extend(app.on_key(key));
        }
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, Msg::Exited(_)) {
                app.log_path = find_log(runner.started);
            }
            cmds.extend(app.on_msg(msg));
        }

        for cmd in cmds {
            match cmd {
                Cmd::Quit => return Ok(Exit::Quit),
                Cmd::Shell => return Ok(Exit::Shell),
                Cmd::Restart => return Ok(Exit::Restart),
                Cmd::PowerOff => return Ok(Exit::PowerOff),
                Cmd::Load => runner.load(),
                Cmd::Validate(seq, answers) => runner.validate(seq, answers),
                Cmd::Install(answers) => runner.install(answers),
                Cmd::Verify(id) => {
                    runner.start(vec!["verify".into(), "--backup".into(), id.into()], None)
                }
                Cmd::Restore { backup, disk } => runner.start(
                    vec![
                        "restore".into(),
                        "--backup".into(),
                        backup.into(),
                        "--disk".into(),
                        disk.into(),
                        "--confirm".into(),
                    ],
                    None,
                ),
                Cmd::Cancel => runner.cancel(),
                Cmd::Keymap(name) => runner.keymap(name),
            }
        }
    }
}

fn power(action: &str) -> ExitCode {
    // only root on the live system gets to do this for real. it keeps a run
    // against the mock on a workstation from restarting the workstation.
    if !is_root() {
        println!("not root, so not running: systemctl {action}");
        return ExitCode::SUCCESS;
    }
    let error = Command::new("systemctl").arg(action).exec();
    eprintln!("systemctl {action}: {error}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if let Some(unknown) = args.iter().find(|a| *a != "--ascii") {
        eprintln!("unknown argument: {unknown}\n{USAGE}");
        return ExitCode::FAILURE;
    }
    let theme = Theme {
        ascii: ascii_wanted(&args),
    };
    let backend = Backend::locate();
    let mut app = App::new(backend.program.to_string_lossy().into_owned());

    let mut terminal = ratatui::init();
    let outcome = run(&mut terminal, &mut app, &theme, backend);
    ratatui::restore();

    match outcome {
        Ok(Exit::Quit) => ExitCode::SUCCESS,
        Ok(Exit::Shell) => {
            if let Some(path) = &app.log_path {
                println!("install log: {}", path.display());
            }
            println!("run quartz-install-tui to open the installer again");
            ExitCode::SUCCESS
        }
        Ok(Exit::Restart) => power("reboot"),
        Ok(Exit::PowerOff) => power("poweroff"),
        Err(e) => {
            eprintln!("quartz-tui: {e}");
            ExitCode::FAILURE
        }
    }
}
