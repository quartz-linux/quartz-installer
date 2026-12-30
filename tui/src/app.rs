//! the installer's state and what each key does to it. nothing here touches the
//! terminal or runs a process: keys and backend messages go in, and commands for
//! main.rs to carry out come back, which is what lets the tests drive it.

use std::io;
use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::backend::{
    Answers, Contents, Disk, Event, ExistingBackup, FieldError, Loaded, Probe, Secret, User,
    Validation,
};
use crate::widgets::{FilterList, TextField};
use crate::{crypt, validate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Loading,
    LoadFailed,
    Machine,
    Disk,
    /// saving the stock system first. only shown when the chosen disk holds it.
    Backup,
    Firmware,
    Speaker,
    Region,
    User,
    /// whether the disk is encrypted, and the passphrase if so
    Encryption,
    Summary,
    /// the backups already on the install media, reached from the first screen
    Backups,
    RestoreConfirm,
    Progress,
    Done,
    Failed,
}

impl Screen {
    pub fn title(self) -> &'static str {
        match self {
            Screen::Loading | Screen::LoadFailed | Screen::Machine => "Machine",
            Screen::Disk => "Disk",
            Screen::Backup => "Backup",
            Screen::Backups => "Backups",
            Screen::RestoreConfirm => "Restore",
            Screen::Firmware => "Device firmware",
            Screen::Speaker => "Speakers",
            Screen::Region => "Region",
            Screen::User => "User",
            Screen::Encryption => "Encryption",
            Screen::Summary => "Summary",
            Screen::Progress => "Progress",
            Screen::Done => "Finished",
            Screen::Failed => "Failed",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Quit,
    Load,
    Validate(u32, Answers),
    Install(Answers),
    /// load this keymap on the console, so what's typed next is in that layout
    Keymap(String),
    Verify(String),
    Restore {
        backup: String,
        disk: String,
    },
    /// stop the running backend command. only offered where stopping is harmless.
    Cancel,
    Restart,
    PowerOff,
    Shell,
}

#[derive(Debug)]
pub enum Msg {
    Loaded(Result<Box<Loaded>, String>),
    Validated(u32, Result<Validation, String>),
    Event(Event),
    Stderr(String),
    /// the backend's exit code, or none if a signal ended it
    Exited(Option<i32>),
    /// what came of loading a keymap on the console
    Keymap(String, KeymapResult),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapResult {
    Loaded,
    /// not root on a linux console, so loadkeys wasn't run
    Skipped,
    Failed(String),
}

/// what the progress screen is showing
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    Install,
    Verify(String),
    Restore { backup: String, disk: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    Quiet,
    Loud,
}

impl Speaker {
    pub fn id(self) -> &'static str {
        match self {
            Speaker::Quiet => "quiet",
            Speaker::Loud => "loud",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    FullName,
    Username,
    Password,
    PasswordRepeat,
    Admin,
    RootPassword,
    RootPasswordRepeat,
    Hostname,
    Encrypt,
    Passphrase,
    PassphraseRepeat,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::FullName => "Full name",
            Field::Username => "Username",
            Field::Password => "Password",
            Field::PasswordRepeat => "Password again",
            Field::Admin => "Administrator",
            Field::RootPassword => "Root password",
            Field::RootPasswordRepeat => "Root password again",
            Field::Hostname => "Hostname",
            Field::Encrypt => "Encrypt the disk",
            Field::Passphrase => "Passphrase",
            Field::PassphraseRepeat => "Passphrase again",
        }
    }

    pub fn secret(self) -> bool {
        matches!(
            self,
            Field::Password
                | Field::PasswordRepeat
                | Field::RootPassword
                | Field::RootPasswordRepeat
                | Field::Passphrase
                | Field::PassphraseRepeat
        )
    }
}

/// what's typed on the user screen and on the encryption screen. the two share
/// one focus, which is always on a field of the screen that's showing.
#[derive(Debug, Clone)]
pub struct UserForm {
    pub full_name: TextField,
    pub username: TextField,
    pub password: TextField,
    pub password_repeat: TextField,
    pub admin: bool,
    pub root_password: TextField,
    pub root_password_repeat: TextField,
    pub hostname: TextField,
    pub encrypt: bool,
    pub passphrase: TextField,
    pub passphrase_repeat: TextField,
    pub focus: Field,
    // the username follows the full name until someone types in it
    username_edited: bool,
    // errors show for fields that have been left, or for all of them once next was tried
    visited: Vec<Field>,
    checked: bool,
}

impl Default for UserForm {
    fn default() -> Self {
        Self {
            full_name: TextField::default(),
            username: TextField::default(),
            password: TextField::default(),
            password_repeat: TextField::default(),
            admin: true,
            root_password: TextField::default(),
            root_password_repeat: TextField::default(),
            hostname: TextField::default(),
            encrypt: false,
            passphrase: TextField::default(),
            passphrase_repeat: TextField::default(),
            focus: Field::FullName,
            username_edited: false,
            visited: Vec::new(),
            checked: false,
        }
    }
}

impl UserForm {
    /// without an administrator the root account is the only way to manage the
    /// system, so it gets a password. with one, root stays locked.
    pub fn fields(&self) -> Vec<Field> {
        let mut fields = vec![
            Field::FullName,
            Field::Username,
            Field::Password,
            Field::PasswordRepeat,
            Field::Admin,
        ];
        if !self.admin {
            fields.extend([Field::RootPassword, Field::RootPasswordRepeat]);
        }
        fields.push(Field::Hostname);
        fields
    }

    /// the encryption screen's fields. the passphrase is only asked for once
    /// encryption is on.
    pub fn encryption_fields(&self) -> Vec<Field> {
        let mut fields = vec![Field::Encrypt];
        if self.encrypt {
            fields.extend([Field::Passphrase, Field::PassphraseRepeat]);
        }
        fields
    }

    /// the fields of whichever screen has the focus
    fn page(&self) -> Vec<Field> {
        let encryption = self.encryption_fields();
        if encryption.contains(&self.focus) {
            encryption
        } else {
            self.fields()
        }
    }

    /// puts the focus on the screen about to be shown, if it's on the other one
    fn turn_to(&mut self, fields: Vec<Field>) {
        if !fields.contains(&self.focus) {
            self.focus = fields[0];
        }
    }

    pub fn text(&self, field: Field) -> Option<&TextField> {
        Some(match field {
            Field::FullName => &self.full_name,
            Field::Username => &self.username,
            Field::Password => &self.password,
            Field::PasswordRepeat => &self.password_repeat,
            Field::RootPassword => &self.root_password,
            Field::RootPasswordRepeat => &self.root_password_repeat,
            Field::Hostname => &self.hostname,
            Field::Passphrase => &self.passphrase,
            Field::PassphraseRepeat => &self.passphrase_repeat,
            Field::Admin | Field::Encrypt => return None,
        })
    }

    fn text_mut(&mut self, field: Field) -> Option<&mut TextField> {
        Some(match field {
            Field::FullName => &mut self.full_name,
            Field::Username => &mut self.username,
            Field::Password => &mut self.password,
            Field::PasswordRepeat => &mut self.password_repeat,
            Field::RootPassword => &mut self.root_password,
            Field::RootPasswordRepeat => &mut self.root_password_repeat,
            Field::Hostname => &mut self.hostname,
            Field::Passphrase => &mut self.passphrase,
            Field::PassphraseRepeat => &mut self.passphrase_repeat,
            Field::Admin | Field::Encrypt => return None,
        })
    }

    pub fn error(&self, field: Field) -> Option<String> {
        match field {
            Field::FullName => validate::full_name(&self.full_name.value),
            Field::Username => validate::username(&self.username.value),
            Field::Password => validate::password(&self.password.value),
            Field::PasswordRepeat => {
                validate::password_repeat(&self.password.value, &self.password_repeat.value)
            }
            Field::Admin => None,
            Field::RootPassword => validate::password(&self.root_password.value),
            Field::RootPasswordRepeat => validate::password_repeat(
                &self.root_password.value,
                &self.root_password_repeat.value,
            ),
            Field::Hostname => validate::hostname(&self.hostname.value),
            Field::Encrypt => None,
            Field::Passphrase => validate::passphrase(&self.passphrase.value),
            Field::PassphraseRepeat => {
                validate::passphrase_repeat(&self.passphrase.value, &self.passphrase_repeat.value)
            }
        }
    }

    /// the error to draw under a field, which waits until the field has had a fair go
    pub fn shown_error(&self, field: Field) -> Option<String> {
        if self.checked || self.visited.contains(&field) {
            self.error(field)
        } else {
            None
        }
    }

    fn first_invalid(&self) -> Option<Field> {
        self.page().into_iter().find(|&f| self.error(f).is_some())
    }

    fn focus_by(&mut self, delta: isize) {
        let fields = self.page();
        let at = fields.iter().position(|&f| f == self.focus).unwrap_or(0);
        let next = (at as isize + delta).rem_euclid(fields.len() as isize) as usize;
        if !self.visited.contains(&self.focus) {
            self.visited.push(self.focus);
        }
        self.focus = fields[next];
    }

    fn edited(&mut self, field: Field) {
        match field {
            Field::Username => self.username_edited = true,
            Field::FullName if !self.username_edited => {
                let suggestion = validate::suggest_username(&self.full_name.value);
                self.username.set(&suggestion);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct Step {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default)]
pub struct Install {
    /// in the order they started. the backend's own index isn't relied on.
    pub steps: Vec<Step>,
    pub total: u32,
    pub percent: f64,
    pub message: String,
    pub log: Vec<String>,
    pub show_log: bool,
    /// lines scrolled back from the end of the log
    pub scroll: usize,
    pub error: Option<String>,
    /// from the error event: false means the failure came before anything was written
    pub disk_changed: Option<bool>,
    pub done: bool,
    pub reboot_needed: bool,
    pub warnings: Vec<String>,
    /// partitions a restore left out because the backup didn't have them
    pub not_restored: Vec<String>,
}

pub const DONE_CHOICES: [&str; 3] = ["Restart", "Power off", "Shell"];
pub const MACHINE_CHOICES: [&str; 2] = ["Install Fedora", "Restore a backup"];
/// all that's offered on a machine the installer isn't for
pub const BLOCKED_CHOICES: [&str; 2] = ["Shell", "Power off"];
/// the region screen's stops for tab: three lists and the field for trying the layout
pub const REGION_STOPS: usize = 4;
pub const REGION_KEYMAP: usize = 2;
pub const REGION_TEST: usize = 3;
pub const CONFIRM_WORD: &str = "erase";
pub const NO_FIRMWARE: &str = "none";
pub const NO_BACKUP: &str = "none";

#[derive(Debug)]
pub struct App {
    pub screen: Screen,
    pub backend_name: String,
    pub probe: Probe,
    pub load_error: Option<String>,
    after_load: Screen,
    loaded_once: bool,

    /// path of the disk to install to
    pub disk: Option<String>,
    disk_picked: bool,
    /// a firmware source id, or "none"
    pub firmware: String,
    firmware_picked: bool,
    /// a backup level id, or "none"
    pub backup: String,
    backup_picked: bool,
    pub machine_choice: usize,
    pub backups_cursor: usize,
    pub restore_disk: Option<String>,
    pub job: Job,
    pub speaker: Speaker,
    pub timezone: FilterList,
    pub locale: FilterList,
    pub keymap: FilterList,
    pub region_focus: usize,
    pub keymap_test: TextField,
    /// the keymap known to be loaded on the console. none until one has been.
    pub keymap_active: Option<String>,
    /// the last keymap asked for and what came of it, once known
    keymap_requested: Option<String>,
    pub keymap_result: Option<(String, KeymapResult)>,
    pub user: UserForm,

    pub validating: bool,
    validated: bool,
    validate_seq: u32,
    pub validate_failed: Option<String>,
    pub backend_errors: Vec<FieldError>,
    pub confirm: TextField,
    pub confirm_error: Option<String>,

    pub install: Install,
    pub log_path: Option<PathBuf>,
    pub choice: usize,
    /// a one-line note in place of the key hints, until the next key
    pub notice: Option<String>,
}

fn plain(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn ctrl(key: &KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c)
}

/// which screen a backend error belongs on, by the answers field it names
pub fn screen_for_field(field: &str) -> Screen {
    match field.split('.').next().unwrap_or("") {
        "disk" => Screen::Disk,
        "backup" => Screen::Backup,
        "firmware_source" => Screen::Firmware,
        "speaker_profile" => Screen::Speaker,
        "timezone" | "locale" | "keymap" => Screen::Region,
        "user" | "hostname" | "root_password_hash" => Screen::User,
        "encrypt" | "passphrase" => Screen::Encryption,
        _ => Screen::Summary,
    }
}

impl App {
    pub fn new(backend_name: String) -> Self {
        Self {
            screen: Screen::Loading,
            backend_name,
            probe: Probe::default(),
            load_error: None,
            after_load: Screen::Machine,
            loaded_once: false,
            disk: None,
            disk_picked: false,
            firmware: NO_FIRMWARE.to_string(),
            firmware_picked: false,
            backup: NO_BACKUP.to_string(),
            backup_picked: false,
            machine_choice: 0,
            backups_cursor: 0,
            restore_disk: None,
            job: Job::Install,
            speaker: Speaker::Quiet,
            timezone: FilterList::default(),
            locale: FilterList::default(),
            keymap: FilterList::default(),
            region_focus: 0,
            keymap_test: TextField::default(),
            keymap_active: None,
            keymap_requested: None,
            keymap_result: None,
            user: UserForm::default(),
            validating: false,
            validated: false,
            validate_seq: 0,
            validate_failed: None,
            backend_errors: Vec::new(),
            confirm: TextField::default(),
            confirm_error: None,
            install: Install::default(),
            log_path: None,
            choice: 0,
            notice: None,
        }
    }

    pub fn targets(&self) -> impl Iterator<Item = &Disk> {
        self.probe.disks.iter().filter(|d| !d.is_install_media)
    }

    pub fn selected_disk(&self) -> Option<&Disk> {
        let path = self.disk.as_deref()?;
        self.targets().find(|d| d.path == path)
    }

    /// source ids in the order drawn, ending with "none"
    pub fn firmware_options(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .probe
            .firmware_sources
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        ids.push(NO_FIRMWARE);
        ids
    }

    /// the backend works the levels out for one disk, the stock one. the screen
    /// is only there when that's the disk being installed to.
    pub fn backup_applies(&self) -> bool {
        let backup = &self.probe.backup;
        !backup.levels.is_empty()
            && self.selected_disk().is_some_and(|d| match &backup.disk {
                Some(path) => *path == d.path,
                None => d.contents == Contents::Stock,
            })
    }

    pub fn level_available(&self, id: &str) -> bool {
        let backup = &self.probe.backup;
        backup.store.is_some() && backup.levels.iter().any(|l| l.id == id && l.fits)
    }

    /// level ids in the order drawn, ending with "none"
    pub fn backup_options(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .probe
            .backup
            .levels
            .iter()
            .map(|l| l.id.as_str())
            .collect();
        ids.push(NO_BACKUP);
        ids
    }

    /// what goes into the answers: nothing unless the screen was there to choose on
    pub fn backup_choice(&self) -> &str {
        if self.backup_applies() {
            &self.backup
        } else {
            NO_BACKUP
        }
    }

    pub fn selected_backup(&self) -> Option<&ExistingBackup> {
        self.probe.backup.existing.get(self.backups_cursor)
    }

    /// the screens with back and next, in order
    pub fn wizard(&self) -> Vec<Screen> {
        let mut screens = vec![Screen::Machine, Screen::Disk];
        if self.backup_applies() {
            screens.push(Screen::Backup);
        }
        screens.extend([
            Screen::Firmware,
            Screen::Speaker,
            Screen::Region,
            Screen::User,
            Screen::Encryption,
            Screen::Summary,
        ]);
        screens
    }

    /// goes to a screen, with the form's focus on one of its fields
    fn show(&mut self, screen: Screen) {
        match screen {
            Screen::User => self.user.turn_to(self.user.fields()),
            Screen::Encryption => self.user.turn_to(self.user.encryption_fields()),
            _ => {}
        }
        self.screen = screen;
    }

    fn step(&mut self, delta: isize) {
        let screens = self.wizard();
        if let Some(at) = screens.iter().position(|&s| s == self.screen) {
            self.screen = screens[at.saturating_add_signed(delta).min(screens.len() - 1)];
        }
    }

    pub fn failed_choices(&self) -> [&'static str; 2] {
        match self.job {
            Job::Install => ["Back to summary", "Shell"],
            _ => ["Back to backups", "Shell"],
        }
    }

    pub fn region_list(&mut self) -> &mut FilterList {
        match self.region_focus {
            0 => &mut self.timezone,
            1 => &mut self.locale,
            _ => &mut self.keymap,
        }
    }

    pub fn errors_for(&self, screen: Screen) -> impl Iterator<Item = &FieldError> {
        self.backend_errors
            .iter()
            .filter(move |e| screen_for_field(&e.field) == screen)
    }

    pub fn can_confirm(&self) -> bool {
        self.validated && self.backend_errors.is_empty()
    }

    pub fn wizard_position(&self) -> Option<usize> {
        self.wizard().iter().position(|&s| s == self.screen)
    }

    fn apply_loaded(&mut self, loaded: Loaded) {
        self.probe = loaded.probe;

        let targets: Vec<String> = self.targets().map(|d| d.path.clone()).collect();
        let kept = self
            .disk
            .take()
            .filter(|p| self.disk_picked && targets.contains(p));
        self.disk_picked = kept.is_some();
        self.disk = kept
            .or_else(|| {
                self.probe
                    .defaults
                    .disk
                    .clone()
                    .filter(|p| targets.contains(p))
            })
            .or_else(|| targets.first().cloned());

        let known = self.firmware_options().contains(&self.firmware.as_str());
        if !(self.firmware_picked && known) {
            self.firmware_picked = false;
            let sources = &self.probe.firmware_sources;
            self.firmware = sources
                .iter()
                .find(|s| s.complete)
                .or(sources.first())
                .map_or(NO_FIRMWARE.to_string(), |s| s.id.clone());
        }

        if !(self.backup_picked && (self.backup == NO_BACKUP || self.level_available(&self.backup)))
        {
            self.backup_picked = false;
            // the smaller backup is the default where there's room for it: it costs
            // little and without it the stock system can't be brought back
            self.backup = if self.level_available("required") {
                "required"
            } else {
                NO_BACKUP
            }
            .to_string();
        }
        let backups = self.probe.backup.existing.len();
        self.backups_cursor = self.backups_cursor.min(backups.saturating_sub(1));
        if !self
            .restore_disk
            .as_ref()
            .is_some_and(|p| targets.contains(p))
        {
            self.restore_disk = self
                .probe
                .defaults
                .disk
                .clone()
                .filter(|p| targets.contains(p))
                .or_else(|| targets.first().cloned());
        }

        // a rescan is for disks and firmware sources. it must not reset what was typed.
        if !self.loaded_once {
            let defaults = &self.probe.defaults;
            self.timezone = FilterList::new(loaded.timezones, &defaults.timezone);
            self.locale = FilterList::new(loaded.locales, &defaults.locale);
            self.keymap = FilterList::new(loaded.keymaps, &defaults.keymap);
            self.user.hostname.set(&defaults.hostname);
            self.loaded_once = true;
        }
    }

    fn reload(&mut self, then: Screen) -> Option<Cmd> {
        self.after_load = then;
        self.screen = Screen::Loading;
        Some(Cmd::Load)
    }

    pub fn answers(&self, confirm_erase: bool) -> io::Result<Answers> {
        let user = &self.user;
        Ok(Answers {
            disk: self.disk.clone().unwrap_or_default(),
            confirm_erase,
            hostname: user.hostname.value.clone(),
            timezone: self.timezone.value.clone(),
            locale: self.locale.value.clone(),
            keymap: self.keymap.value.clone(),
            user: User {
                name: user.username.value.clone(),
                fullname: user.full_name.value.trim().to_string(),
                password_hash: crypt::hash(&user.password.value)?,
                admin: user.admin,
            },
            root_password_hash: if user.admin {
                None
            } else {
                Some(crypt::hash(&user.root_password.value)?)
            },
            speaker_profile: self.speaker.id().to_string(),
            firmware_source: self.firmware.clone(),
            backup: self.backup_choice().to_string(),
            encrypt: user.encrypt,
            passphrase: user.encrypt.then(|| Secret(user.passphrase.value.clone())),
        })
    }

    fn start_validate(&mut self) -> Option<Cmd> {
        self.screen = Screen::Summary;
        self.confirm = TextField::default();
        self.confirm_error = None;
        self.backend_errors.clear();
        self.validated = false;
        self.validate_seq += 1;
        match self.answers(false) {
            Ok(answers) => {
                self.validating = true;
                self.validate_failed = None;
                Some(Cmd::Validate(self.validate_seq, answers))
            }
            Err(e) => {
                self.validating = false;
                self.validate_failed = Some(format!("The password could not be hashed: {e}"));
                None
            }
        }
    }

    fn log(&mut self, line: String) {
        self.install.log.push(line);
    }

    pub fn on_msg(&mut self, msg: Msg) -> Option<Cmd> {
        match msg {
            Msg::Loaded(Ok(loaded)) => {
                self.load_error = None;
                self.apply_loaded(*loaded);
                if !self.probe.machine.is_quartz {
                    // whatever screen asked for the probe, there's no going on from here
                    self.screen = Screen::Machine;
                    self.machine_choice = 0;
                    return None;
                }
                match self.after_load {
                    // the install can have changed the disks, so the answers are checked again
                    Screen::Summary if self.selected_disk().is_some() => {
                        return self.start_validate();
                    }
                    Screen::Summary => self.screen = Screen::Disk,
                    screen => self.screen = screen,
                }
            }
            Msg::Loaded(Err(e)) => {
                self.load_error = Some(e);
                self.screen = Screen::LoadFailed;
            }
            Msg::Validated(seq, result) => {
                // an answer to an earlier visit to the summary says nothing about this one
                if seq != self.validate_seq {
                    return None;
                }
                self.validating = false;
                match result {
                    Ok(validation) => {
                        // the erase isn't confirmed yet at this point, on purpose
                        self.backend_errors = validation
                            .errors
                            .into_iter()
                            .filter(|e| e.field != "confirm_erase")
                            .collect();
                        self.validated = true;
                    }
                    Err(e) => self.validate_failed = Some(e),
                }
            }
            Msg::Event(event) => match event {
                Event::Step {
                    total, id, title, ..
                } => {
                    let n = self.install.steps.len() + 1;
                    self.install.total = total.max(n as u32);
                    self.log(format!("step {n} of {}: {title}", self.install.total));
                    self.install.message.clear();
                    self.install.steps.push(Step { id, title });
                }
                Event::Progress { percent, message } => {
                    self.install.percent = percent.clamp(0.0, 100.0);
                    if !message.is_empty() && message != self.install.message {
                        self.log(format!("  {message}"));
                        self.install.message = message;
                    }
                }
                Event::Log { message } => self.log(message),
                Event::Error {
                    id,
                    message,
                    disk_changed,
                } => {
                    let text = if id.is_empty() {
                        message
                    } else {
                        format!("{message} ({id})")
                    };
                    self.log(format!("error: {text}"));
                    self.install.error = Some(text);
                    self.install.disk_changed = disk_changed;
                }
                Event::Done {
                    reboot_needed,
                    warnings,
                    not_restored,
                } => {
                    self.install.done = true;
                    self.install.reboot_needed = reboot_needed;
                    self.install.not_restored = not_restored;
                    for warning in &warnings {
                        self.log(format!("warning: {warning}"));
                    }
                    self.install.warnings = warnings;
                    self.log("done".to_string());
                }
            },
            Msg::Stderr(line) => self.log(format!("stderr: {line}")),
            Msg::Keymap(name, result) => {
                if result == KeymapResult::Loaded {
                    self.keymap_active = Some(name.clone());
                }
                self.keymap_result = Some((name, result));
            }
            Msg::Exited(code) => {
                let status = code.map_or("a signal".to_string(), |c| format!("exit status {c}"));
                self.log(format!("backend ended with {status}"));
                self.choice = 0;
                self.notice = None;
                if self.install.done && code == Some(0) && self.install.error.is_none() {
                    if let Job::Verify(id) = &self.job {
                        // the list shows the result, so there's no screen to stop on
                        self.notice = Some(format!("{id} was checked and is intact."));
                        return self.reload(Screen::Backups);
                    }
                    self.screen = Screen::Done;
                } else {
                    if self.install.error.is_none() {
                        self.install.error = Some(if self.install.done {
                            format!("The backend reported success, then ended with {status}.")
                        } else {
                            format!("The backend ended with {status} before finishing.")
                        });
                    }
                    self.screen = Screen::Failed;
                }
            }
        }
        None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Cmd> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if ctrl(&key, 'c') {
            return match (self.screen, &self.job) {
                (Screen::Progress, Job::Verify(_)) => self.cancel(),
                (Screen::Progress, _) => {
                    self.notice = Some("The disk is being written. ctrl+c is ignored.".into());
                    None
                }
                _ => Some(Cmd::Quit),
            };
        }
        self.notice = None;
        match self.screen {
            Screen::Loading => None,
            Screen::LoadFailed => match key.code {
                KeyCode::Enter => self.reload(self.after_load),
                _ => None,
            },
            Screen::Machine => self.key_machine(key),
            Screen::Disk => self.key_disk(key),
            Screen::Backup => self.key_backup(key),
            Screen::Backups => self.key_backups(key),
            Screen::RestoreConfirm => self.key_restore(key),
            Screen::Firmware => self.key_firmware(key),
            Screen::Speaker => self.key_speaker(key),
            Screen::Region => self.key_region(key),
            Screen::User | Screen::Encryption => self.key_form(key),
            Screen::Summary => self.key_summary(key),
            Screen::Progress => self.key_progress(key),
            Screen::Done => self.key_end(key, DONE_CHOICES.len()),
            Screen::Failed => self.key_end(key, self.failed_choices().len()),
        }
    }

    fn key_machine(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.reload(Screen::Machine);
        }
        // on any other machine the screen is a dead end: leaving the installer is all there is
        let supported = self.probe.machine.is_quartz;
        match key.code {
            KeyCode::Up => self.machine_choice = 0,
            KeyCode::Down => self.machine_choice = 1,
            KeyCode::Enter if !supported && self.machine_choice == 0 => return Some(Cmd::Shell),
            KeyCode::Enter if !supported => return Some(Cmd::PowerOff),
            KeyCode::Enter if self.machine_choice == 0 => self.screen = Screen::Disk,
            KeyCode::Enter => self.screen = Screen::Backups,
            _ => {}
        }
        None
    }

    /// asks for the chosen keymap to be loaded, unless that was the last one asked for
    fn sync_keymap(&mut self) -> Option<Cmd> {
        let chosen = self.keymap.value.clone();
        if chosen.is_empty() || self.keymap_requested.as_deref() == Some(chosen.as_str()) {
            return None;
        }
        self.keymap_requested = Some(chosen.clone());
        Some(Cmd::Keymap(chosen))
    }

    fn cancel(&mut self) -> Option<Cmd> {
        self.notice = Some("Stopping the check.".into());
        Some(Cmd::Cancel)
    }

    fn start_job(&mut self, job: Job) {
        self.job = job;
        self.install = Install::default();
        self.screen = Screen::Progress;
    }

    fn move_backup(&mut self, delta: isize) {
        // levels that don't fit are drawn but skipped over
        let options: Vec<String> = self
            .backup_options()
            .into_iter()
            .filter(|&id| id == NO_BACKUP || self.level_available(id))
            .map(str::to_string)
            .collect();
        let at = options
            .iter()
            .position(|id| *id == self.backup)
            .unwrap_or(0);
        self.backup = options[at.saturating_add_signed(delta).min(options.len() - 1)].clone();
        self.backup_picked = true;
    }

    fn key_backup(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.reload(Screen::Backup);
        }
        match key.code {
            KeyCode::Up => self.move_backup(-1),
            KeyCode::Down => self.move_backup(1),
            KeyCode::Esc => self.step(-1),
            KeyCode::Enter => self.step(1),
            _ => {}
        }
        None
    }

    fn key_backups(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.reload(Screen::Backups);
        }
        let last = self.probe.backup.existing.len().saturating_sub(1);
        match key.code {
            KeyCode::Up => self.backups_cursor = self.backups_cursor.saturating_sub(1),
            KeyCode::Down => self.backups_cursor = (self.backups_cursor + 1).min(last),
            KeyCode::Esc => self.screen = Screen::Machine,
            KeyCode::Char('v') => {
                if let Some(id) = self.selected_backup().map(|b| b.id.clone()) {
                    self.start_job(Job::Verify(id.clone()));
                    return Some(Cmd::Verify(id));
                }
            }
            KeyCode::Enter if self.selected_backup().is_some() => {
                self.confirm = TextField::default();
                self.confirm_error = None;
                self.screen = Screen::RestoreConfirm;
            }
            _ => {}
        }
        None
    }

    fn move_restore_disk(&mut self, delta: isize) {
        let paths: Vec<String> = self.targets().map(|d| d.path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        let at = paths
            .iter()
            .position(|p| Some(p) == self.restore_disk.as_ref())
            .unwrap_or(0);
        self.restore_disk =
            Some(paths[at.saturating_add_signed(delta).min(paths.len() - 1)].clone());
    }

    fn key_restore(&mut self, key: KeyEvent) -> Option<Cmd> {
        match key.code {
            KeyCode::Up => self.move_restore_disk(-1),
            KeyCode::Down => self.move_restore_disk(1),
            KeyCode::Esc => self.screen = Screen::Backups,
            KeyCode::Enter => {
                let backup = self.selected_backup().map(|b| b.id.clone());
                let (Some(backup), Some(disk)) = (backup, self.restore_disk.clone()) else {
                    self.confirm_error = Some("There's no disk to restore to.".into());
                    return None;
                };
                if !self.confirm.value.trim().eq_ignore_ascii_case(CONFIRM_WORD) {
                    self.confirm_error = Some(format!("Type the word {CONFIRM_WORD} to start."));
                    return None;
                }
                self.start_job(Job::Restore {
                    backup: backup.clone(),
                    disk: disk.clone(),
                });
                return Some(Cmd::Restore { backup, disk });
            }
            code => {
                self.confirm_error = None;
                match code {
                    KeyCode::Char(c) if plain(&key) => self.confirm.insert(c),
                    KeyCode::Backspace => self.confirm.backspace(),
                    KeyCode::Delete => self.confirm.delete(),
                    KeyCode::Left => self.confirm.left(),
                    KeyCode::Right => self.confirm.right(),
                    _ => {}
                }
            }
        }
        None
    }

    fn move_disk(&mut self, delta: isize) {
        let paths: Vec<String> = self.targets().map(|d| d.path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        let at = paths
            .iter()
            .position(|p| Some(p) == self.disk.as_ref())
            .unwrap_or(0);
        let next = at.saturating_add_signed(delta).min(paths.len() - 1);
        self.disk = Some(paths[next].clone());
        self.disk_picked = true;
    }

    fn key_disk(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.reload(Screen::Disk);
        }
        match key.code {
            KeyCode::Up => self.move_disk(-1),
            KeyCode::Down => self.move_disk(1),
            KeyCode::Esc => self.screen = Screen::Machine,
            KeyCode::Enter => {
                if self.selected_disk().is_some() {
                    self.step(1);
                } else {
                    self.notice = Some("There's no disk to install to.".into());
                }
            }
            _ => {}
        }
        None
    }

    fn move_firmware(&mut self, delta: isize) {
        let options = self.firmware_options();
        let at = options
            .iter()
            .position(|&id| id == self.firmware)
            .unwrap_or(0);
        let next = at.saturating_add_signed(delta).min(options.len() - 1);
        self.firmware = options[next].to_string();
        self.firmware_picked = true;
    }

    fn key_firmware(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.reload(Screen::Firmware);
        }
        match key.code {
            KeyCode::Up => self.move_firmware(-1),
            KeyCode::Down => self.move_firmware(1),
            KeyCode::Esc => self.step(-1),
            KeyCode::Enter => self.screen = Screen::Speaker,
            _ => {}
        }
        None
    }

    fn key_speaker(&mut self, key: KeyEvent) -> Option<Cmd> {
        match key.code {
            KeyCode::Up => self.speaker = Speaker::Quiet,
            KeyCode::Down => self.speaker = Speaker::Loud,
            KeyCode::Esc => self.screen = Screen::Firmware,
            KeyCode::Enter => self.screen = Screen::Region,
            _ => {}
        }
        None
    }

    fn key_region(&mut self, key: KeyEvent) -> Option<Cmd> {
        let was = self.region_focus;
        let test = was == REGION_TEST;
        match key.code {
            KeyCode::Tab | KeyCode::Right => self.region_focus = (was + 1) % REGION_STOPS,
            KeyCode::BackTab | KeyCode::Left => {
                self.region_focus = (was + REGION_STOPS - 1) % REGION_STOPS
            }
            KeyCode::Backspace if test => self.keymap_test.backspace(),
            KeyCode::Char(c) if test && plain(&key) => self.keymap_test.insert(c),
            KeyCode::Esc if test => self.screen = Screen::Speaker,
            KeyCode::Enter => {
                self.user.focus = self.user.fields()[0];
                self.screen = Screen::User;
                // the passwords come next, so the layout has to be in place by now
                return self.sync_keymap();
            }
            _ if test => {}
            KeyCode::Up => self.region_list().move_by(-1),
            KeyCode::Down => self.region_list().move_by(1),
            KeyCode::PageUp => self.region_list().move_by(-10),
            KeyCode::PageDown => self.region_list().move_by(10),
            KeyCode::Home => self.region_list().first(),
            KeyCode::End => self.region_list().last(),
            KeyCode::Backspace => self.region_list().backspace(),
            KeyCode::Char(c) if plain(&key) => self.region_list().type_char(c),
            // esc lets go of a filter first, so a typo doesn't cost the screen
            KeyCode::Esc if !self.region_list().filter.is_empty() => self.region_list().clear(),
            KeyCode::Esc => self.screen = Screen::Speaker,
            _ => {}
        }
        // loading on every arrow press would run loadkeys for each name passed
        // over, so the pick counts once the list is left
        if was == REGION_KEYMAP && self.region_focus != REGION_KEYMAP {
            return self.sync_keymap();
        }
        None
    }

    /// the user screen and the encryption screen after it
    fn key_form(&mut self, key: KeyEvent) -> Option<Cmd> {
        let focus = self.user.focus;
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.user.focus_by(1),
            KeyCode::BackTab | KeyCode::Up => self.user.focus_by(-1),
            KeyCode::Esc if self.screen == Screen::User => self.screen = Screen::Region,
            KeyCode::Esc => self.show(Screen::User),
            KeyCode::Enter => {
                self.user.checked = true;
                match self.user.first_invalid() {
                    Some(field) => self.user.focus = field,
                    None if self.screen == Screen::User => {
                        // the next screen starts without complaints of its own
                        self.user.checked = false;
                        self.show(Screen::Encryption);
                    }
                    None => return self.start_validate(),
                }
            }
            KeyCode::Char(' ') if focus == Field::Admin => self.user.admin = !self.user.admin,
            KeyCode::Char(' ') if focus == Field::Encrypt => self.user.encrypt = !self.user.encrypt,
            code => {
                if let Some(text) = self.user.text_mut(focus) {
                    let before = text.value.clone();
                    match code {
                        KeyCode::Char(c) if plain(&key) => text.insert(c),
                        KeyCode::Backspace => text.backspace(),
                        KeyCode::Delete => text.delete(),
                        KeyCode::Left => text.left(),
                        KeyCode::Right => text.right(),
                        KeyCode::Home => text.home(),
                        KeyCode::End => text.end(),
                        _ => {}
                    }
                    if text.value != before {
                        self.user.edited(focus);
                    }
                }
            }
        }
        None
    }

    fn key_summary(&mut self, key: KeyEvent) -> Option<Cmd> {
        if ctrl(&key, 'r') {
            return self.start_validate();
        }
        match key.code {
            KeyCode::Esc => self.show(Screen::Encryption),
            KeyCode::Enter => {
                if self.validating {
                    return None;
                }
                if self.validate_failed.is_some() {
                    self.notice =
                        Some("The answers haven't been checked. ctrl+r checks again.".into());
                    return None;
                }
                if let Some(error) = self.backend_errors.first() {
                    self.show(match screen_for_field(&error.field) {
                        Screen::Backup if !self.backup_applies() => Screen::Disk,
                        screen => screen,
                    });
                    return None;
                }
                if !self.confirm.value.trim().eq_ignore_ascii_case(CONFIRM_WORD) {
                    self.confirm_error = Some(format!("Type the word {CONFIRM_WORD} to start."));
                    return None;
                }
                return match self.answers(true) {
                    Ok(answers) => {
                        self.start_job(Job::Install);
                        Some(Cmd::Install(answers))
                    }
                    Err(e) => {
                        self.confirm_error = Some(format!("The password could not be hashed: {e}"));
                        None
                    }
                };
            }
            code if self.can_confirm() => {
                self.confirm_error = None;
                match code {
                    KeyCode::Char(c) if plain(&key) => self.confirm.insert(c),
                    KeyCode::Backspace => self.confirm.backspace(),
                    KeyCode::Delete => self.confirm.delete(),
                    KeyCode::Left => self.confirm.left(),
                    KeyCode::Right => self.confirm.right(),
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    fn key_progress(&mut self, key: KeyEvent) -> Option<Cmd> {
        if key.code == KeyCode::Esc && matches!(self.job, Job::Verify(_)) {
            return self.cancel();
        }
        let install = &mut self.install;
        match key.code {
            KeyCode::Char('l') => {
                install.show_log = !install.show_log;
                install.scroll = 0;
            }
            KeyCode::Up if install.show_log => install.scroll += 1,
            KeyCode::Down if install.show_log => install.scroll = install.scroll.saturating_sub(1),
            KeyCode::PageUp if install.show_log => install.scroll += 10,
            KeyCode::PageDown if install.show_log => {
                install.scroll = install.scroll.saturating_sub(10)
            }
            _ => {}
        }
        // the drawing code clamps too, but without this the offset could run far
        // past the top and take as many presses to come back
        install.scroll = install.scroll.min(install.log.len().saturating_sub(1));
        None
    }

    fn key_end(&mut self, key: KeyEvent, choices: usize) -> Option<Cmd> {
        match key.code {
            KeyCode::Up => self.choice = self.choice.saturating_sub(1),
            KeyCode::Down => self.choice = (self.choice + 1).min(choices - 1),
            KeyCode::Enter => {
                return match (self.screen, self.choice) {
                    (Screen::Done, 0) => Some(Cmd::Restart),
                    (Screen::Done, 1) => Some(Cmd::PowerOff),
                    (Screen::Failed, 0) if self.job == Job::Install => self.reload(Screen::Summary),
                    (Screen::Failed, 0) => self.reload(Screen::Backups),
                    _ => Some(Cmd::Shell),
                };
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Backup, BackupLevel, BackupStore, Defaults, FirmwareSource, Machine};

    fn disk(path: &str, media: bool, contents: Contents) -> Disk {
        Disk {
            path: path.into(),
            size_bytes: 1 << 40,
            is_install_media: media,
            contents,
            ..Disk::default()
        }
    }

    fn loaded() -> Loaded {
        Loaded {
            probe: Probe {
                disks: vec![
                    disk("/dev/sda", true, Contents::Other),
                    disk("/dev/nvme0n1", false, Contents::Quartz),
                    disk("/dev/sdb", false, Contents::Empty),
                ],
                firmware_sources: vec![
                    FirmwareSource {
                        id: "partial".into(),
                        complete: false,
                        ..Default::default()
                    },
                    FirmwareSource {
                        id: "full".into(),
                        complete: true,
                        ..Default::default()
                    },
                ],
                defaults: Defaults {
                    disk: Some("/dev/nvme0n1".into()),
                    timezone: "Australia/Sydney".into(),
                    locale: "en_AU.UTF-8".into(),
                    keymap: "us".into(),
                    hostname: "quartz".into(),
                },
                machine: Machine {
                    model: "HP Googlebook 14".into(),
                    is_quartz: true,
                },
                ..Probe::default()
            },
            timezones: vec![
                "Australia/Perth".into(),
                "Australia/Sydney".into(),
                "UTC".into(),
            ],
            locales: vec!["en_AU.UTF-8".into(), "en_GB.UTF-8".into()],
            keymaps: vec!["gb".into(), "us".into()],
        }
    }

    fn app() -> App {
        let mut app = App::new("mock".into());
        assert_eq!(app.on_msg(Msg::Loaded(Ok(Box::new(loaded())))), None);
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Cmd> {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn press_ctrl(app: &mut App, c: char) -> Option<Cmd> {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            assert_eq!(press(app, KeyCode::Char(c)), None);
        }
    }

    fn fill_user(app: &mut App) {
        assert_eq!(app.screen, Screen::User);
        type_text(app, "Sam Example");
        press(app, KeyCode::Tab);
        press(app, KeyCode::Tab);
        type_text(app, "pw");
        press(app, KeyCode::Tab);
        type_text(app, "pw");
    }

    /// enter on a valid user screen, then on the encryption screen as it stands
    fn leave_forms(app: &mut App) -> Option<Cmd> {
        assert_eq!(app.screen, Screen::User);
        assert_eq!(press(app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Encryption);
        press(app, KeyCode::Enter)
    }

    /// from the first screen to the summary, with the validate reply delivered
    fn to_summary(app: &mut App) -> Answers {
        for expected in [
            Screen::Disk,
            Screen::Firmware,
            Screen::Speaker,
            Screen::Region,
        ] {
            assert_eq!(press(app, KeyCode::Enter), None);
            assert_eq!(app.screen, expected);
        }
        // leaving the region screen loads the keymap, once
        let first = app.keymap_active.is_none() && app.keymap_result.is_none();
        let cmd = press(app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::User);
        if first {
            assert_eq!(cmd, Some(Cmd::Keymap("us".into())));
            app.on_msg(Msg::Keymap("us".into(), KeymapResult::Loaded));
        }
        fill_user(app);
        let Some(Cmd::Validate(seq, answers)) = leave_forms(app) else {
            panic!("expected a validate command");
        };
        assert_eq!(app.screen, Screen::Summary);
        assert!(app.validating);
        app.on_msg(Msg::Validated(
            seq,
            Ok(Validation {
                ok: true,
                errors: vec![],
            }),
        ));
        answers
    }

    #[test]
    fn defaults_come_from_the_probe() {
        let app = app();
        assert_eq!(app.screen, Screen::Machine);
        assert_eq!(app.disk.as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(app.firmware, "full");
        assert_eq!(app.speaker, Speaker::Quiet);
        assert_eq!(app.timezone.value, "Australia/Sydney");
        assert_eq!(app.user.hostname.value, "quartz");
    }

    #[test]
    fn the_install_media_can_never_be_the_target() {
        let mut app = app();
        press(&mut app, KeyCode::Enter);
        for _ in 0..5 {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(app.disk.as_deref(), Some("/dev/nvme0n1"));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.disk.as_deref(), Some("/dev/sdb"));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.disk.as_deref(), Some("/dev/sdb"));

        let mut only_media = loaded();
        only_media.probe.disks.truncate(1);
        only_media.probe.defaults.disk = Some("/dev/sda".into());
        let mut app = App::new("mock".into());
        app.on_msg(Msg::Loaded(Ok(Box::new(only_media))));
        assert_eq!(app.disk, None);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Disk);
        assert!(app.notice.is_some());
    }

    #[test]
    fn firmware_falls_back_to_none() {
        let mut none = loaded();
        none.probe.firmware_sources.clear();
        let mut app = App::new("mock".into());
        app.on_msg(Msg::Loaded(Ok(Box::new(none))));
        assert_eq!(app.firmware, NO_FIRMWARE);
        assert_eq!(app.firmware_options(), vec![NO_FIRMWARE]);
    }

    #[test]
    fn back_and_next_walk_the_whole_wizard() {
        let mut app = app();
        to_summary(&mut app);
        for expected in [
            Screen::Encryption,
            Screen::User,
            Screen::Region,
            Screen::Speaker,
            Screen::Firmware,
            Screen::Disk,
            Screen::Machine,
        ] {
            assert_eq!(press(&mut app, KeyCode::Esc), None);
            assert_eq!(app.screen, expected);
        }
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.screen, Screen::Machine);
    }

    #[test]
    fn answers_carry_every_choice_and_no_plain_password() {
        let mut app = app();
        let answers = to_summary(&mut app);
        assert_eq!(answers.disk, "/dev/nvme0n1");
        assert!(!answers.confirm_erase);
        assert_eq!(answers.user.name, "sam");
        assert_eq!(answers.user.fullname, "Sam Example");
        assert!(answers.user.admin);
        assert!(answers.user.password_hash.starts_with("$6$"));
        assert_eq!(answers.root_password_hash, None);
        assert_eq!(answers.speaker_profile, "quiet");
        assert_eq!(answers.firmware_source, "full");
        let json = serde_json::to_string(&answers).unwrap();
        assert!(!json.contains("\"pw\""));
    }

    #[test]
    fn one_enter_on_the_summary_does_not_start_the_install() {
        let mut app = app();
        to_summary(&mut app);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);
        assert!(app.confirm_error.is_some());

        type_text(&mut app, "eras");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);

        type_text(&mut app, "e");
        let Some(Cmd::Install(answers)) = press(&mut app, KeyCode::Enter) else {
            panic!("expected the install to start");
        };
        assert!(answers.confirm_erase);
        assert_eq!(app.screen, Screen::Progress);
    }

    #[test]
    fn the_confirm_word_is_cleared_by_leaving_the_summary() {
        let mut app = app();
        to_summary(&mut app);
        type_text(&mut app, "erase");
        press(&mut app, KeyCode::Esc);
        let Some(Cmd::Validate(seq, _)) = press(&mut app, KeyCode::Enter) else {
            panic!()
        };
        app.on_msg(Msg::Validated(seq, Ok(Validation::default())));
        assert_eq!(app.confirm.value, "");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);
    }

    #[test]
    fn nothing_starts_while_validation_is_pending_or_failed() {
        let mut app = app();
        for _ in 0..5 {
            press(&mut app, KeyCode::Enter);
        }
        fill_user(&mut app);
        let Some(Cmd::Validate(seq, _)) = leave_forms(&mut app) else {
            panic!()
        };
        type_text(&mut app, "erase");
        assert_eq!(
            app.confirm.value, "",
            "the confirm field takes nothing until the check is back"
        );
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);

        app.on_msg(Msg::Validated(seq, Err("backend fell over".into())));
        type_text(&mut app, "erase");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);

        assert!(matches!(press_ctrl(&mut app, 'r'), Some(Cmd::Validate(..))));
    }

    #[test]
    fn a_stale_validation_reply_is_dropped() {
        let mut app = app();
        for _ in 0..5 {
            press(&mut app, KeyCode::Enter);
        }
        fill_user(&mut app);
        let Some(Cmd::Validate(first, _)) = leave_forms(&mut app) else {
            panic!()
        };
        press(&mut app, KeyCode::Esc);
        let Some(Cmd::Validate(second, _)) = press(&mut app, KeyCode::Enter) else {
            panic!()
        };
        assert_ne!(first, second);
        app.on_msg(Msg::Validated(first, Ok(Validation::default())));
        assert!(app.validating);
        assert!(!app.can_confirm());
        app.on_msg(Msg::Validated(second, Ok(Validation::default())));
        assert!(app.can_confirm());
    }

    #[test]
    fn backend_errors_block_the_confirm_and_lead_to_their_screen() {
        let mut app = app();
        for _ in 0..5 {
            press(&mut app, KeyCode::Enter);
        }
        fill_user(&mut app);
        let Some(Cmd::Validate(seq, _)) = leave_forms(&mut app) else {
            panic!()
        };
        let errors = vec![
            FieldError {
                field: "confirm_erase".into(),
                message: "not confirmed".into(),
            },
            FieldError {
                field: "timezone".into(),
                message: "no such zone".into(),
            },
        ];
        app.on_msg(Msg::Validated(seq, Ok(Validation { ok: false, errors })));
        assert_eq!(
            app.backend_errors.len(),
            1,
            "the unconfirmed erase isn't an error yet"
        );
        type_text(&mut app, "erase");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Region);
        assert_eq!(app.errors_for(Screen::Region).count(), 1);
    }

    #[test]
    fn fields_map_to_screens() {
        assert_eq!(screen_for_field("disk"), Screen::Disk);
        assert_eq!(screen_for_field("user.name"), Screen::User);
        assert_eq!(screen_for_field("hostname"), Screen::User);
        assert_eq!(screen_for_field("keymap"), Screen::Region);
        assert_eq!(screen_for_field("firmware_source"), Screen::Firmware);
        assert_eq!(screen_for_field("encrypt"), Screen::Encryption);
        assert_eq!(screen_for_field("passphrase"), Screen::Encryption);
        assert_eq!(screen_for_field("something_new"), Screen::Summary);
    }

    #[test]
    fn user_errors_hold_the_form_and_focus_the_first_bad_field() {
        let mut app = app();
        for _ in 0..5 {
            press(&mut app, KeyCode::Enter);
        }
        assert_eq!(
            app.user.shown_error(Field::Username),
            None,
            "no errors before anything was tried"
        );
        type_text(&mut app, "Sam");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "one");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "two");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::User);
        assert_eq!(app.user.focus, Field::PasswordRepeat);
        assert!(app.user.shown_error(Field::PasswordRepeat).is_some());
    }

    #[test]
    fn username_follows_the_full_name_until_edited() {
        let mut app = app();
        app.screen = Screen::User;
        type_text(&mut app, "Sam Li");
        assert_eq!(app.user.username.value, "sam");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "x");
        assert_eq!(app.user.username.value, "samx");
        press(&mut app, KeyCode::BackTab);
        type_text(&mut app, "!");
        assert_eq!(app.user.username.value, "samx");
    }

    #[test]
    fn without_an_administrator_root_needs_a_password() {
        let mut app = app();
        app.screen = Screen::User;
        fill_user(&mut app);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.user.focus, Field::Admin);
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.user.admin);
        assert!(app.user.fields().contains(&Field::RootPassword));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.user.focus, Field::RootPassword);
        type_text(&mut app, "rootpw");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "rootpw");
        let Some(Cmd::Validate(_, answers)) = leave_forms(&mut app) else {
            panic!()
        };
        assert!(!answers.user.admin);
        assert!(answers.root_password_hash.unwrap().starts_with("$6$"));
    }

    fn to_encryption(app: &mut App) {
        app.screen = Screen::User;
        fill_user(app);
        assert_eq!(press(app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Encryption);
        assert_eq!(app.user.focus, Field::Encrypt);
    }

    #[test]
    fn encryption_is_off_unless_asked_for() {
        let mut app = app();
        let answers = to_summary(&mut app);
        assert!(!answers.encrypt);
        assert_eq!(answers.passphrase, None);
        assert!(
            !serde_json::to_string(&answers)
                .unwrap()
                .contains("passphrase")
        );
    }

    #[test]
    fn encryption_needs_the_passphrase_twice() {
        let mut app = app();
        to_encryption(&mut app);
        assert_eq!(app.user.encryption_fields(), vec![Field::Encrypt]);
        // typing does nothing while the tick box has the focus, space changes it
        type_text(&mut app, "x");
        assert_eq!(app.user.passphrase.value, "");
        press(&mut app, KeyCode::Char(' '));
        assert!(app.user.encrypt);
        assert_eq!(app.user.shown_error(Field::Passphrase), None);

        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Encryption);
        assert_eq!(app.user.focus, Field::Passphrase);
        assert!(app.user.shown_error(Field::Passphrase).is_some());

        type_text(&mut app, "open sesame");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "open sesane");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.user.focus, Field::PassphraseRepeat);
        assert!(app.user.shown_error(Field::PassphraseRepeat).is_some());

        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Backspace);
        type_text(&mut app, "me");
        let Some(Cmd::Validate(_, answers)) = press(&mut app, KeyCode::Enter) else {
            panic!("expected a validate command");
        };
        assert!(answers.encrypt);
        assert_eq!(answers.passphrase, Some(Secret("open sesame".into())));
        // it travels beside the answers, never in what's written to the file
        let json = serde_json::to_string(&answers).unwrap();
        assert!(json.contains("\"encrypt\":true"));
        assert!(!json.contains("sesame"));
        assert!(!format!("{:?}", Cmd::Validate(1, answers)).contains("sesame"));
    }

    #[test]
    fn the_passphrase_goes_with_the_install_and_not_once_turned_off() {
        let mut app = app();
        to_encryption(&mut app);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "pass phrase");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "pass phrase");
        let Some(Cmd::Validate(seq, _)) = press(&mut app, KeyCode::Enter) else {
            panic!()
        };
        app.on_msg(Msg::Validated(seq, Ok(Validation::default())));
        type_text(&mut app, "erase");
        let Some(Cmd::Install(answers)) = press(&mut app, KeyCode::Enter) else {
            panic!("expected the install to start");
        };
        assert!(answers.encrypt && answers.confirm_erase);
        assert_eq!(answers.passphrase, Some(Secret("pass phrase".into())));

        // back from a summary, with the tick taken out again
        let mut app = self::app();
        to_encryption(&mut app);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "pass phrase");
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.user.encryption_fields(), vec![Field::Encrypt]);
        let Some(Cmd::Validate(_, answers)) = press(&mut app, KeyCode::Enter) else {
            panic!()
        };
        assert!(!answers.encrypt);
        assert_eq!(answers.passphrase, None);
    }

    #[test]
    fn the_two_form_screens_keep_their_own_focus() {
        let mut app = app();
        to_encryption(&mut app);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::User);
        assert!(app.user.fields().contains(&app.user.focus));
        let Some(Cmd::Validate(seq, _)) = leave_forms(&mut app) else {
            panic!()
        };
        // esc on the summary comes back to the encryption screen
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Encryption);
        assert_eq!(app.user.focus, Field::Encrypt);

        // a backend complaint about the passphrase leads there, one about the user to the user screen
        press(&mut app, KeyCode::Enter);
        let complaint = |field: &str| Validation {
            ok: false,
            errors: vec![FieldError {
                field: field.into(),
                message: "no".into(),
            }],
        };
        app.on_msg(Msg::Validated(seq + 1, Ok(complaint("passphrase"))));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Encryption);
        assert_eq!(app.errors_for(Screen::Encryption).count(), 1);
        press(&mut app, KeyCode::Enter);
        app.on_msg(Msg::Validated(seq + 2, Ok(complaint("user.name"))));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::User);
        assert_eq!(app.user.focus, Field::FullName);
    }

    #[test]
    fn region_typing_filters_and_esc_clears_before_going_back() {
        let mut app = app();
        app.screen = Screen::Region;
        type_text(&mut app, "perth");
        assert_eq!(app.timezone.value, "Australia/Perth");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Region);
        assert_eq!(app.timezone.filter, "");
        assert_eq!(app.timezone.value, "Australia/Perth");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.keymap.value, "gb");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Speaker);
    }

    #[test]
    fn ctrl_c_quits_before_the_install_and_not_during() {
        let mut app = app();
        assert_eq!(press_ctrl(&mut app, 'c'), Some(Cmd::Quit));
        to_summary(&mut app);
        assert_eq!(press_ctrl(&mut app, 'c'), Some(Cmd::Quit));
        type_text(&mut app, "erase");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Cmd::Install(_))
        ));
        assert_eq!(press_ctrl(&mut app, 'c'), None);
        assert_eq!(app.screen, Screen::Progress);
        assert!(app.notice.is_some());
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.screen, Screen::Progress);
    }

    fn stock_loaded(full_fits: bool, store: bool) -> Loaded {
        let mut loaded = loaded();
        loaded.probe.disks[1].contents = Contents::Stock;
        let level = |id: &str, fits: bool| BackupLevel {
            id: id.into(),
            fits,
            ..Default::default()
        };
        loaded.probe.backup = Backup {
            disk: Some("/dev/nvme0n1".into()),
            privacy: String::new(),
            store: store.then(|| BackupStore {
                path: "/run/backup".into(),
                free_bytes: 1 << 35,
                ..Default::default()
            }),
            levels: vec![level("required", store), level("full", store && full_fits)],
            existing: vec![
                ExistingBackup {
                    id: "b1".into(),
                    level: "full".into(),
                    verified: true,
                    ..Default::default()
                },
                ExistingBackup {
                    id: "b2".into(),
                    level: "required".into(),
                    ..Default::default()
                },
            ],
        };
        loaded
    }

    fn stock_app(full_fits: bool, store: bool) -> App {
        let mut app = App::new("mock".into());
        app.on_msg(Msg::Loaded(Ok(Box::new(stock_loaded(full_fits, store)))));
        app
    }

    #[test]
    fn the_backup_screen_is_only_there_for_a_stock_disk() {
        let mut app = stock_app(true, true);
        assert!(app.wizard().contains(&Screen::Backup));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Backup);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Firmware);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Backup);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Disk);

        // the empty usb disk has nothing to save
        press(&mut app, KeyCode::Down);
        assert!(!app.wizard().contains(&Screen::Backup));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Firmware);
        assert_eq!(app.backup_choice(), NO_BACKUP);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Disk);
    }

    #[test]
    fn required_is_the_default_backup_and_goes_into_the_answers() {
        let mut app = stock_app(true, true);
        assert_eq!(app.backup, "required");
        app.screen = Screen::Backup;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.backup, "full");
        press(&mut app, KeyCode::Down);
        assert_eq!(app.backup, NO_BACKUP);
        press(&mut app, KeyCode::Up);
        app.screen = Screen::User;
        fill_user(&mut app);
        let Some(Cmd::Validate(_, answers)) = leave_forms(&mut app) else {
            panic!()
        };
        assert_eq!(answers.backup, "full");
    }

    #[test]
    fn a_level_that_does_not_fit_cannot_be_chosen() {
        let mut app = stock_app(false, true);
        app.screen = Screen::Backup;
        assert_eq!(app.backup, "required");
        press(&mut app, KeyCode::Down);
        assert_eq!(app.backup, NO_BACKUP, "full is skipped");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.backup, "required");

        let mut app = stock_app(true, false);
        app.screen = Screen::Backup;
        assert_eq!(app.backup, NO_BACKUP, "nowhere to put one");
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.backup, NO_BACKUP);
    }

    #[test]
    fn a_rescan_drops_a_picked_level_that_no_longer_fits() {
        let mut app = stock_app(true, true);
        app.screen = Screen::Backup;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.backup, "full");
        press_ctrl(&mut app, 'r');
        app.on_msg(Msg::Loaded(Ok(Box::new(stock_loaded(false, true)))));
        assert_eq!(app.screen, Screen::Backup);
        assert_eq!(app.backup, "required");
    }

    #[test]
    fn verifying_a_backup_returns_to_the_list() {
        let mut app = stock_app(true, true);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Backups);
        press(&mut app, KeyCode::Down);
        assert_eq!(
            press(&mut app, KeyCode::Char('v')),
            Some(Cmd::Verify("b2".into()))
        );
        assert_eq!(app.screen, Screen::Progress);
        app.on_msg(Msg::Event(Event::Done {
            reboot_needed: false,
            warnings: vec![],
            not_restored: vec![],
        }));
        assert_eq!(app.on_msg(Msg::Exited(Some(0))), Some(Cmd::Load));
        app.on_msg(Msg::Loaded(Ok(Box::new(stock_loaded(true, true)))));
        assert_eq!(app.screen, Screen::Backups);
        assert_eq!(app.backups_cursor, 1);
        assert!(app.notice.is_some());
    }

    #[test]
    fn a_check_can_be_stopped_and_a_failed_one_leads_back_to_the_list() {
        let mut app = stock_app(true, true);
        app.screen = Screen::Backups;
        press(&mut app, KeyCode::Char('v'));
        assert_eq!(press_ctrl(&mut app, 'c'), Some(Cmd::Cancel));
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Cmd::Cancel));
        app.on_msg(Msg::Event(Event::Error {
            id: "cancelled".into(),
            message: "stopped".into(),
            disk_changed: None,
        }));
        app.on_msg(Msg::Exited(Some(130)));
        assert_eq!(app.screen, Screen::Failed);
        assert_eq!(app.failed_choices()[0], "Back to backups");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Load));
        app.on_msg(Msg::Loaded(Ok(Box::new(stock_loaded(true, true)))));
        assert_eq!(app.screen, Screen::Backups);
    }

    #[test]
    fn a_restore_needs_the_word_and_cannot_be_interrupted() {
        let mut app = stock_app(true, true);
        app.screen = Screen::Backups;
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::RestoreConfirm);
        assert_eq!(app.restore_disk.as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::RestoreConfirm);
        assert!(app.confirm_error.is_some());
        press(&mut app, KeyCode::Down);
        assert_eq!(app.restore_disk.as_deref(), Some("/dev/sdb"));
        press(&mut app, KeyCode::Up);
        type_text(&mut app, "erase");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Cmd::Restore {
                backup: "b1".into(),
                disk: "/dev/nvme0n1".into()
            })
        );
        assert_eq!(press_ctrl(&mut app, 'c'), None);
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.screen, Screen::Progress);
        app.on_msg(Msg::Event(Event::Done {
            reboot_needed: true,
            warnings: vec![],
            not_restored: vec![],
        }));
        app.on_msg(Msg::Exited(Some(0)));
        assert_eq!(app.screen, Screen::Done);
    }

    #[test]
    fn the_word_typed_for_a_restore_does_not_carry_to_the_install() {
        let mut app = app();
        app.screen = Screen::RestoreConfirm;
        type_text(&mut app, "erase");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Machine);
        to_summary(&mut app);
        assert_eq!(app.confirm.value, "");
    }

    #[test]
    fn restore_with_no_backups_goes_nowhere() {
        let mut app = app();
        app.screen = Screen::Backups;
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(press(&mut app, KeyCode::Char('v')), None);
        assert_eq!(app.screen, Screen::Backups);
    }

    fn start_install(app: &mut App) {
        to_summary(app);
        type_text(app, "erase");
        assert!(matches!(press(app, KeyCode::Enter), Some(Cmd::Install(_))));
    }

    fn step(n: u32, title: &str) -> Msg {
        Msg::Event(Event::Step {
            index: n,
            total: 3,
            id: format!("s{n}"),
            title: title.into(),
        })
    }

    #[test]
    fn a_clean_run_ends_on_the_done_screen() {
        let mut app = app();
        start_install(&mut app);
        app.on_msg(step(1, "Partition"));
        app.on_msg(Msg::Event(Event::Progress {
            percent: 40.0,
            message: "writing".into(),
        }));
        app.on_msg(step(2, "Copy"));
        assert_eq!(app.install.steps.len(), 2);
        assert_eq!(app.install.total, 3);
        assert_eq!(app.install.percent, 40.0);
        app.on_msg(Msg::Event(Event::Done {
            reboot_needed: true,
            warnings: vec!["no firmware".into()],
            not_restored: vec![],
        }));
        assert_eq!(app.install.warnings, vec!["no firmware"]);
        assert_eq!(
            app.screen,
            Screen::Progress,
            "the screen waits for the process to end"
        );
        app.on_msg(Msg::Exited(Some(0)));
        assert_eq!(app.screen, Screen::Done);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Restart));
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::PowerOff));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Shell));
    }

    #[test]
    fn an_error_event_ends_on_the_failed_screen_with_its_message() {
        let mut app = app();
        start_install(&mut app);
        app.on_msg(step(1, "Partition"));
        app.on_msg(Msg::Event(Event::Error {
            id: "partition".into(),
            message: "sfdisk failed".into(),
            disk_changed: Some(true),
        }));
        app.on_msg(Msg::Exited(Some(1)));
        assert_eq!(app.screen, Screen::Failed);
        assert_eq!(app.install.disk_changed, Some(true));
        assert_eq!(
            app.install.error.as_deref(),
            Some("sfdisk failed (partition)")
        );
        assert!(app.install.log.iter().any(|l| l.contains("sfdisk failed")));
    }

    #[test]
    fn dying_without_done_is_a_failure_even_with_status_zero() {
        let mut app = app();
        start_install(&mut app);
        app.on_msg(Msg::Exited(Some(0)));
        assert_eq!(app.screen, Screen::Failed);

        let mut app2 = self::app();
        start_install(&mut app2);
        app2.on_msg(Msg::Event(Event::Done {
            reboot_needed: true,
            warnings: vec![],
            not_restored: vec![],
        }));
        app2.on_msg(Msg::Exited(None));
        assert_eq!(app2.screen, Screen::Failed);
    }

    #[test]
    fn failed_goes_back_to_a_fresh_summary() {
        let mut app = app();
        start_install(&mut app);
        app.on_msg(Msg::Exited(Some(1)));
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Load));
        assert_eq!(app.screen, Screen::Loading);
        let cmd = app.on_msg(Msg::Loaded(Ok(Box::new(loaded()))));
        assert!(matches!(cmd, Some(Cmd::Validate(..))));
        assert_eq!(app.screen, Screen::Summary);
        assert_eq!(app.confirm.value, "");
        assert_eq!(
            app.user.username.value, "sam",
            "what was typed survives the rescan"
        );
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::Summary);
    }

    #[test]
    fn a_rescan_keeps_a_picked_disk_and_follows_one_that_vanished() {
        let mut app = app();
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.disk.as_deref(), Some("/dev/sdb"));
        assert_eq!(press_ctrl(&mut app, 'r'), Some(Cmd::Load));
        app.on_msg(Msg::Loaded(Ok(Box::new(loaded()))));
        assert_eq!(app.screen, Screen::Disk);
        assert_eq!(app.disk.as_deref(), Some("/dev/sdb"));

        let mut unplugged = loaded();
        unplugged.probe.disks.pop();
        press_ctrl(&mut app, 'r');
        app.on_msg(Msg::Loaded(Ok(Box::new(unplugged))));
        assert_eq!(app.disk.as_deref(), Some("/dev/nvme0n1"));
    }

    #[test]
    fn a_failed_probe_can_be_retried() {
        let mut app = App::new("mock".into());
        app.on_msg(Msg::Loaded(Err("not found".into())));
        assert_eq!(app.screen, Screen::LoadFailed);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Load));
        app.on_msg(Msg::Loaded(Ok(Box::new(loaded()))));
        assert_eq!(app.screen, Screen::Machine);
    }

    #[test]
    fn log_toggle_and_scroll() {
        let mut app = app();
        start_install(&mut app);
        for n in 0..30 {
            app.on_msg(Msg::Event(Event::Log {
                message: format!("line {n}"),
            }));
        }
        press(&mut app, KeyCode::Up);
        assert_eq!(
            app.install.scroll, 0,
            "arrows do nothing while the log is hidden"
        );
        press(&mut app, KeyCode::Char('l'));
        assert!(app.install.show_log);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.install.scroll, 10);
        for _ in 0..10 {
            press(&mut app, KeyCode::PageUp);
        }
        assert_eq!(app.install.scroll, 29);
        press(&mut app, KeyCode::Char('l'));
        assert!(!app.install.show_log);
    }

    #[test]
    fn another_machine_is_a_dead_end() {
        let mut other = loaded();
        other.probe.machine.is_quartz = false;
        let mut app = App::new("mock".into());
        app.on_msg(Msg::Loaded(Ok(Box::new(other.clone()))));
        assert_eq!(app.screen, Screen::Machine);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Shell));
        assert_eq!(app.screen, Screen::Machine);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::PowerOff));
        assert_eq!(app.screen, Screen::Machine);
        // no key gets past it
        for code in [
            KeyCode::Tab,
            KeyCode::Esc,
            KeyCode::Right,
            KeyCode::Char('i'),
            KeyCode::Char(' '),
        ] {
            press(&mut app, code);
            assert_eq!(app.screen, Screen::Machine);
        }
        assert_eq!(press_ctrl(&mut app, 'c'), Some(Cmd::Quit));

        // a rescan from further in that finds another machine comes back here
        let mut app = self::app();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Disk);
        press_ctrl(&mut app, 'r');
        app.on_msg(Msg::Loaded(Ok(Box::new(other))));
        assert_eq!(app.screen, Screen::Machine);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Cmd::Shell));
    }

    #[test]
    fn the_keymap_is_loaded_when_the_list_is_left() {
        let mut app = app();
        app.screen = Screen::Region;
        press(&mut app, KeyCode::Tab);
        assert_eq!(press(&mut app, KeyCode::Tab), None);
        assert_eq!(app.region_focus, REGION_KEYMAP);
        // moving through the list loads nothing
        assert_eq!(press(&mut app, KeyCode::Up), None);
        assert_eq!(app.keymap.value, "gb");
        assert_eq!(
            press(&mut app, KeyCode::Tab),
            Some(Cmd::Keymap("gb".into()))
        );
        assert_eq!(app.region_focus, REGION_TEST);
        app.on_msg(Msg::Keymap("gb".into(), KeymapResult::Loaded));
        assert_eq!(app.keymap_active.as_deref(), Some("gb"));

        // typing in the test field is not a filter
        type_text(&mut app, "qwerty");
        assert_eq!(app.keymap_test.value, "qwerty");
        assert_eq!(app.keymap.filter, "");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.keymap.value, "gb");

        // nothing changed, so going on doesn't load it again
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.screen, Screen::User);
    }

    #[test]
    fn enter_on_the_region_screen_loads_the_keymap_before_the_passwords() {
        let mut app = app();
        app.screen = Screen::Region;
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Cmd::Keymap("us".into()))
        );
        assert_eq!(app.screen, Screen::User);
    }

    #[test]
    fn a_keymap_that_fails_to_load_leaves_the_old_one_named() {
        let mut app = app();
        app.screen = Screen::Region;
        press(&mut app, KeyCode::Enter);
        app.on_msg(Msg::Keymap("us".into(), KeymapResult::Loaded));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::Up);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Cmd::Keymap("gb".into()))
        );
        app.on_msg(Msg::Keymap(
            "gb".into(),
            KeymapResult::Failed("no such keymap".into()),
        ));
        assert_eq!(app.keymap_active.as_deref(), Some("us"));
        assert_eq!(
            app.screen,
            Screen::User,
            "it carries on with the layout that's there"
        );
        assert_eq!(
            app.keymap.value, "gb",
            "the installed system still gets the choice"
        );
    }

    #[test]
    fn a_restore_reports_what_was_left_out() {
        let mut app = stock_app(true, true);
        app.screen = Screen::Backups;
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "erase");
        press(&mut app, KeyCode::Enter);
        app.on_msg(Msg::Event(Event::Done {
            reboot_needed: true,
            warnings: vec![],
            not_restored: vec!["super".into(), "userdata".into()],
        }));
        app.on_msg(Msg::Exited(Some(0)));
        assert_eq!(app.install.not_restored, vec!["super", "userdata"]);
    }
}
