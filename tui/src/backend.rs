//! the contract with `quartz-install`: its json shapes and how it's run.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Contents {
    Stock,
    Quartz,
    Empty,
    // anything the backend adds later is treated as data nobody recognised
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Disk {
    pub path: String,
    pub size_bytes: u64,
    pub model: String,
    pub transport: String,
    pub removable: bool,
    pub is_install_media: bool,
    pub contents: Contents,
    pub mounted: bool,
    /// an earlier install whose root is encrypted, so nothing can be read from it
    pub encrypted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FirmwareSource {
    pub id: String,
    pub description: String,
    pub complete: bool,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Network {
    pub online: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub disk: Option<String>,
    pub timezone: String,
    pub locale: String,
    pub keymap: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub model: String,
    pub is_quartz: bool,
}

/// the system image on the stick
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Payload {
    pub found: bool,
    pub name: String,
    pub kernel: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct BackupStore {
    pub path: String,
    pub free_bytes: u64,
    pub filesystem: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct BackupLevel {
    pub id: String,
    pub estimate_bytes: u64,
    pub fits: bool,
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ExistingBackup {
    pub id: String,
    // shown as it comes. a string is expected, but a timestamp number shouldn't
    // make the whole probe unreadable.
    pub created: serde_json::Value,
    pub level: String,
    pub source_disk_model: String,
    pub size_bytes: u64,
    pub verified: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Backup {
    /// the disk the levels were worked out for
    pub disk: Option<String>,
    /// the backend's line about what a backup holds, to show with the levels
    pub privacy: String,
    pub store: Option<BackupStore>,
    pub levels: Vec<BackupLevel>,
    pub existing: Vec<ExistingBackup>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Probe {
    pub disks: Vec<Disk>,
    pub firmware_sources: Vec<FirmwareSource>,
    pub network: Network,
    pub defaults: Defaults,
    pub machine: Machine,
    pub payload: Option<Payload>,
    pub backup: Backup,
}

/// everything fetched from the backend before the first screen
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub probe: Probe,
    pub timezones: Vec<String>,
    pub locales: Vec<String>,
    pub keymaps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub name: String,
    pub fullname: String,
    pub password_hash: String,
    pub admin: bool,
}

/// the passphrase for the disk. the backend takes it on standard input, so it
/// stays out of the answers file, and out of anything printed for debugging.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answers {
    pub disk: String,
    pub confirm_erase: bool,
    pub hostname: String,
    pub timezone: String,
    pub locale: String,
    pub keymap: String,
    pub user: User,
    pub root_password_hash: Option<String>,
    pub speaker_profile: String,
    pub firmware_source: String,
    pub backup: String,
    pub encrypt: bool,
    /// there exactly when `encrypt` is set
    #[serde(skip)]
    pub passphrase: Option<Secret>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Validation {
    pub ok: bool,
    pub errors: Vec<FieldError>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Step {
        #[serde(default)]
        index: u32,
        #[serde(default)]
        total: u32,
        #[serde(default)]
        id: String,
        #[serde(default)]
        title: String,
    },
    Progress {
        #[serde(default)]
        percent: f64,
        #[serde(default)]
        message: String,
    },
    Log {
        #[serde(default)]
        message: String,
    },
    Error {
        #[serde(default)]
        id: String,
        #[serde(default)]
        message: String,
        /// whether the disk was written to before the failure, when the backend says
        #[serde(default)]
        disk_changed: Option<bool>,
    },
    Done {
        #[serde(default)]
        reboot_needed: bool,
        #[serde(default)]
        warnings: Vec<String>,
        /// from a restore: partitions the backup didn't hold
        #[serde(default)]
        not_restored: Vec<String>,
    },
}

/// one line of `run` output. a line that isn't a known event still carries
/// information (a stray tool message, say), so it's kept as a log line.
pub fn parse_event(line: &str) -> Option<Event> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    Some(serde_json::from_str(line).unwrap_or_else(|_| Event::Log {
        message: line.to_string(),
    }))
}

#[derive(Debug, Clone)]
pub struct Backend {
    pub program: OsString,
}

impl Backend {
    /// `QUARTZ_INSTALL` if set, otherwise whatever `quartz-install` is on the path
    pub fn locate() -> Self {
        let program = std::env::var_os("QUARTZ_INSTALL")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "quartz-install".into());
        Self { program }
    }

    /// runs the backend with its output piped. a passphrase is written to its
    /// standard input, which is otherwise empty.
    fn spawn<S: AsRef<OsStr>>(&self, args: &[S], passphrase: Option<&Secret>) -> io::Result<Child> {
        let mut child = Command::new(&self.program)
            .args(args)
            .stdin(if passphrase.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(secret), Some(mut stdin)) = (passphrase, child.stdin.take()) {
            // a backend that ended before reading it says why through its own output
            let _ = stdin.write_all(secret.0.as_bytes());
        }
        Ok(child)
    }

    fn output(&self, args: &[&str], passphrase: Option<&Secret>) -> Result<String, String> {
        let name = self.program.to_string_lossy();
        let out = self
            .spawn(args, passphrase)
            .and_then(Child::wait_with_output)
            .map_err(|e| format!("{name}: {e}"))?;
        // validate reports its findings on stdout and may still exit non-zero,
        // so only an empty stdout counts as the command itself failing
        if out.stdout.iter().all(u8::is_ascii_whitespace) {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let reason = stderr.lines().last().unwrap_or("no output").to_string();
            return Err(format!("{name} {}: {reason} ({})", args[0], out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn json<T: for<'de> Deserialize<'de>>(
        &self,
        args: &[&str],
        passphrase: Option<&Secret>,
    ) -> Result<T, String> {
        let text = self.output(args, passphrase)?;
        serde_json::from_str(&text).map_err(|e| {
            format!(
                "{} {}: unexpected output: {e}",
                self.program.to_string_lossy(),
                args[0]
            )
        })
    }

    pub fn load(&self) -> Result<Loaded, String> {
        Ok(Loaded {
            probe: self.json(&["probe"], None)?,
            timezones: self.json(&["lists", "timezones"], None)?,
            locales: self.json(&["lists", "locales"], None)?,
            keymaps: self.json(&["lists", "keymaps"], None)?,
        })
    }

    pub fn validate(
        &self,
        answers: &Path,
        passphrase: Option<&Secret>,
    ) -> Result<Validation, String> {
        self.json(
            &["validate", "--answers", &answers.to_string_lossy()],
            passphrase,
        )
    }

    /// starts one of the commands that report progress as json lines: run, verify, restore
    pub fn start(&self, args: &[OsString], passphrase: Option<&Secret>) -> io::Result<Child> {
        self.spawn(args, passphrase)
    }
}

pub fn lines(reader: impl io::Read) -> impl Iterator<Item = String> {
    // lossy, so one bad byte from a tool's output doesn't end the stream
    BufReader::new(reader)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_event() {
        assert_eq!(
            parse_event(
                r#"{"type":"step","index":2,"total":8,"id":"format","title":"Create the filesystems"}"#
            ),
            Some(Event::Step {
                index: 2,
                total: 8,
                id: "format".into(),
                title: "Create the filesystems".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"progress","percent":41.5,"message":"copying"}"#),
            Some(Event::Progress {
                percent: 41.5,
                message: "copying".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"progress","percent":7}"#),
            Some(Event::Progress {
                percent: 7.0,
                message: String::new()
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"log","message":"mkfs.ext4"}"#),
            Some(Event::Log {
                message: "mkfs.ext4".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"error","id":"packages","message":"dnf failed"}"#),
            Some(Event::Error {
                id: "packages".into(),
                message: "dnf failed".into(),
                disk_changed: None
            })
        );
        assert_eq!(
            parse_event(
                r#"{"type":"error","id":"harvest-failed","message":"x","disk_changed":false}"#
            ),
            Some(Event::Error {
                id: "harvest-failed".into(),
                message: "x".into(),
                disk_changed: Some(false)
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"done","reboot_needed":true}"#),
            Some(Event::Done {
                reboot_needed: true,
                warnings: vec![],
                not_restored: vec![]
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"done","reboot_needed":true,"warnings":["no firmware"]}"#),
            Some(Event::Done {
                reboot_needed: true,
                warnings: vec!["no firmware".into()],
                not_restored: vec![]
            })
        );
    }

    #[test]
    fn extra_fields_are_ignored() {
        assert_eq!(
            parse_event(r#"{"type":"log","message":"x","time":12}"#),
            Some(Event::Log {
                message: "x".into()
            })
        );
    }

    #[test]
    fn anything_else_becomes_a_log_line() {
        assert_eq!(
            parse_event("mke2fs 1.47.2"),
            Some(Event::Log {
                message: "mke2fs 1.47.2".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"type":"heartbeat"}"#),
            Some(Event::Log {
                message: r#"{"type":"heartbeat"}"#.into()
            })
        );
        assert_eq!(parse_event("   "), None);
    }

    #[test]
    fn probe_tolerates_missing_and_unknown_parts() {
        let probe: Probe = serde_json::from_str(
            r#"{"disks":[{"path":"/dev/sda","size_bytes":5,"contents":"zfs","extra":1}],"machine":{"is_quartz":true}}"#,
        )
        .unwrap();
        assert_eq!(probe.disks[0].contents, Contents::Other);
        assert!(!probe.disks[0].encrypted);
        assert!(probe.machine.is_quartz);
        assert!(probe.firmware_sources.is_empty());
        assert!(probe.defaults.disk.is_none());
        assert!(probe.backup.store.is_none());
        assert!(probe.payload.is_none());
    }

    #[test]
    fn probe_reads_the_documented_example() {
        let probe: Probe = serde_json::from_str(
            r#"{"disks":[{"path":"/dev/nvme0n1","size_bytes":512110190592,"model":"KINGSTON SNV3S500G",
                 "transport":"nvme","removable":false,"is_install_media":false,"contents":"stock","mounted":false}],
               "firmware_sources":[{"id":"stock:/dev/nvme0n1","description":"stock system on /dev/nvme0n1",
                 "complete":true,"missing":[]}],
               "network":{"online":false,"interfaces":[{"name":"enx00e04c680001","type":"ethernet","state":"up",
                 "addresses":["192.168.1.20"]}]},
               "defaults":{"disk":null,"timezone":"UTC","locale":"en_US.UTF-8","keymap":"us","hostname":"quartz"},
               "machine":{"model":"Google Quartz (HP Googlebook)","is_quartz":true},
               "payload":{"found":true,"name":"kde","kernel":"7.3.11","size_bytes":3000000000},
               "backup":{"disk":"/dev/nvme0n1","privacy":"p","store":{"path":"/dev/sda8","free_bytes":38000000000,"filesystem":"ext4"},
                 "levels":[{"id":"required","estimate_bytes":2100000000,"fits":true,"description":"d"}],
                 "existing":[{"id":"b1","created":"2026-12-30T14:02:11+11:00","level":"full",
                   "source_disk_model":"KINGSTON","size_bytes":5,"verified":true}]}}"#,
        )
        .unwrap();
        assert_eq!(probe.disks[0].contents, Contents::Stock);
        assert!(probe.defaults.disk.is_none());
        assert!(probe.payload.unwrap().found);
        assert_eq!(probe.backup.store.unwrap().free_bytes, 38_000_000_000);
        assert!(probe.backup.existing[0].verified);
    }

    #[test]
    fn answers_match_the_contract() {
        let answers = Answers {
            disk: "/dev/nvme0n1".into(),
            confirm_erase: true,
            hostname: "quartz".into(),
            timezone: "UTC".into(),
            locale: "en_AU.UTF-8".into(),
            keymap: "us".into(),
            user: User {
                name: "c".into(),
                fullname: "C".into(),
                password_hash: "$6$x".into(),
                admin: true,
            },
            root_password_hash: None,
            speaker_profile: "quiet".into(),
            firmware_source: "none".into(),
            backup: "none".into(),
            encrypt: true,
            passphrase: Some(Secret("open sesame".into())),
        };
        let value = serde_json::to_value(&answers).unwrap();
        assert_eq!(value["confirm_erase"], true);
        assert!(value["root_password_hash"].is_null());
        assert_eq!(value["user"]["password_hash"], "$6$x");
        assert_eq!(value["backup"], "none");
        assert_eq!(value["encrypt"], true);
        assert_eq!(value.as_object().unwrap().len(), 12);
        // the passphrase goes to the backend's standard input and nowhere else
        assert!(!value.to_string().contains("sesame"));
        assert!(!format!("{answers:?}").contains("sesame"));
    }
}
