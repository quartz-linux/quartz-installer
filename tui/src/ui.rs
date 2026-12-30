//! drawing. everything is laid out by hand in rows so that the same code gives a
//! sensible screen at 80x25 and on the laptop's much larger console.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph};

use crate::app::{
    App, BLOCKED_CHOICES, CONFIRM_WORD, DONE_CHOICES, Field, Job, KeymapResult, MACHINE_CHOICES,
    NO_BACKUP, NO_FIRMWARE, REGION_TEST, Screen, Speaker,
};
use crate::backend::{Contents, Disk, ExistingBackup};
use crate::widgets::{FilterList, TextField};

pub struct Theme {
    /// draw borders with + - | for consoles whose font has no box drawing
    pub ascii: bool,
}

const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

// only the console's 16 colours and attributes it has: bold, reverse
// every style names its colour. the linux console keeps brightness as one
// setting that both bold and a colour change write, and "default colour"
// leaves it alone, so text after a dim or bold run came out bright or not
// depending on what was drawn before it.
fn plain() -> Style {
    Style::default().fg(Color::Gray)
}
fn bold() -> Style {
    plain().fg(Color::White).add_modifier(Modifier::BOLD)
}
fn dim() -> Style {
    plain().fg(Color::DarkGray)
}
fn warn() -> Style {
    bold().fg(Color::Yellow)
}
fn bad() -> Style {
    bold().fg(Color::LightRed)
}
fn good() -> Style {
    plain().fg(Color::Green)
}
fn selected() -> Style {
    plain().add_modifier(Modifier::REVERSED)
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// pads or cuts to exactly `w` cells
fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        format!("{s:<w$}")
    } else if w > 2 {
        let cut: String = s.chars().take(w - 2).collect();
        format!("{cut}..")
    } else {
        s.chars().take(w).collect()
    }
}

fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && width(&line) + 1 + width(word) > w {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// first visible row of a list so that the cursor stays in view, roughly centred
fn window(cursor: usize, len: usize, height: usize) -> usize {
    cursor
        .saturating_sub(height / 2)
        .min(len.saturating_sub(height))
}

pub fn size(bytes: u64) -> String {
    // decimal units, the way disks are sold and labelled
    let gb = bytes as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1000.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

fn capitalised(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

/// the backend's creation time, cut to the minute when it's the usual iso form
fn created(backup: &ExistingBackup) -> String {
    match &backup.created {
        serde_json::Value::String(s)
            if s.is_ascii() && s.len() >= 16 && s.as_bytes()[10] == b'T' =>
        {
            format!("{} {}", &s[..10], &s[11..16])
        }
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// what a missing firmware part takes with it, as the interface file lists them
fn missing_part(id: &str) -> String {
    match id {
        "adsp" => {
            "adsp: battery and charging status, sound, USB-C role switching, displays over USB-C"
                .into()
        }
        "cdsp" => "cdsp: the compute DSP".into(),
        "gpu" => "gpu: 3D acceleration".into(),
        "video" => "video: hardware video decoding".into(),
        "not-checked" => "Not checked: looking into a source needs root".into(),
        other => other.to_string(),
    }
}

fn title(app: &App) -> &'static str {
    match (app.screen, &app.job) {
        (Screen::Progress, Job::Install) => "Install",
        (Screen::Progress, Job::Verify(_)) => "Check backup",
        (Screen::Progress, Job::Restore { .. }) => "Restore",
        (Screen::Done, Job::Install) => "Installed",
        (Screen::Done, _) => "Restored",
        (Screen::Failed, Job::Install) => "Install failed",
        (Screen::Failed, Job::Verify(_)) => "Check failed",
        (Screen::Failed, Job::Restore { .. }) => "Restore failed",
        (screen, _) => screen.title(),
    }
}

fn contents(disk: &Disk) -> &'static str {
    match disk.contents {
        Contents::Stock => "Stock OS",
        Contents::Quartz => "Existing install",
        Contents::Other => "Other data",
        Contents::Empty => "Empty",
    }
}

/// writes rows top to bottom inside an area and stops quietly at its end
struct Pen<'a, 'b> {
    f: &'a mut Frame<'b>,
    area: Rect,
    y: u16,
}

impl Pen<'_, '_> {
    fn w(&self) -> usize {
        self.area.width as usize
    }

    fn left(&self) -> u16 {
        self.area.bottom().saturating_sub(self.y)
    }

    fn line(&mut self, line: impl Into<Line<'static>>) {
        if self.left() > 0 {
            let row = Rect {
                x: self.area.x,
                y: self.y,
                width: self.area.width,
                height: 1,
            };
            self.f.render_widget(Paragraph::new(line.into()), row);
            self.y += 1;
        }
    }

    fn gap(&mut self) {
        self.y = (self.y + 1).min(self.area.bottom());
    }

    fn text(&mut self, text: &str, style: Style) {
        self.text_indented(0, text, style);
    }

    fn text_indented(&mut self, indent: usize, text: &str, style: Style) {
        for row in wrap(text, self.w().saturating_sub(indent)) {
            self.line(Line::from(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(row, style),
            ]));
        }
    }

    fn pair(&mut self, label: &str, value: &str) {
        self.pair_styled(label, value, plain());
    }

    fn pair_styled(&mut self, label: &str, value: &str, style: Style) {
        const LABEL: usize = 18;
        let rows = wrap(value, self.w().saturating_sub(LABEL));
        for (i, row) in rows.into_iter().enumerate() {
            let label = if i == 0 { label } else { "" };
            self.line(Line::from(vec![
                Span::styled(fit(label, LABEL), dim()),
                Span::styled(row, style),
            ]));
        }
    }

    /// takes the next `height` rows as an area of their own
    fn take(&mut self, height: u16) -> Rect {
        let height = height.min(self.left());
        let rect = Rect {
            x: self.area.x,
            y: self.y,
            width: self.area.width,
            height,
        };
        self.y += height;
        rect
    }

    /// `[value    ]` at column `x` of the current row, without ending the row
    fn field(&mut self, x: usize, w: usize, field: &TextField, secret: bool, focused: bool) {
        if self.left() == 0 || w < 3 {
            return;
        }
        let inner = w - 2;
        // keep the cursor in view when the value is longer than the box
        let start = field.cursor.saturating_sub(inner - 1);
        let shown: String = if secret {
            "*".repeat(width(&field.value))
                .chars()
                .skip(start)
                .take(inner)
                .collect()
        } else {
            field.value.chars().skip(start).take(inner).collect()
        };
        let row = Rect {
            x: self.area.x + x as u16,
            y: self.y,
            width: (w as u16).min(self.area.width.saturating_sub(x as u16)),
            height: 1,
        };
        let style = if focused { bold() } else { plain() };
        self.f.render_widget(
            Paragraph::new(Span::styled(format!("[{shown:<inner$}]"), style)),
            row,
        );
        if focused {
            let cx = row.x + 1 + (field.cursor - start) as u16;
            self.f.set_cursor_position(Position::new(cx, self.y));
        }
    }
}

fn option_line(marker: &str, text: String, chosen: bool, w: usize) -> Line<'static> {
    let row = fit(&format!("{marker} {text}"), w);
    Line::styled(row, if chosen { selected() } else { plain() })
}

fn hints(app: &App) -> Vec<(&'static str, &'static str)> {
    let mut keys: Vec<(&str, &str)> = match app.screen {
        Screen::Loading => vec![],
        Screen::LoadFailed => vec![("enter", "try again")],
        Screen::Machine if !app.probe.machine.is_quartz => {
            vec![
                ("up/down", "choose"),
                ("enter", "confirm"),
                ("ctrl+r", "check again"),
            ]
        }
        Screen::Machine => vec![
            ("up/down", "choose"),
            ("enter", "next"),
            ("ctrl+r", "check again"),
        ],
        Screen::Backups => vec![
            ("up/down", "choose"),
            ("v", "check"),
            ("enter", "restore"),
            ("esc", "back"),
            ("ctrl+r", "rescan"),
        ],
        Screen::RestoreConfirm => vec![("up/down", "disk"), ("enter", "start"), ("esc", "back")],
        Screen::Disk | Screen::Firmware | Screen::Backup => {
            vec![
                ("up/down", "choose"),
                ("enter", "next"),
                ("esc", "back"),
                ("ctrl+r", "rescan"),
            ]
        }
        Screen::Speaker => vec![("up/down", "choose"), ("enter", "next"), ("esc", "back")],
        Screen::Region => vec![
            ("type", "filter"),
            ("up/down", "choose"),
            ("tab", "next list"),
            ("enter", "next"),
            ("esc", "back"),
        ],
        Screen::User | Screen::Encryption => {
            let mut keys = vec![("tab", "next field")];
            if matches!(app.user.focus, Field::Admin | Field::Encrypt) {
                keys.push(("space", "change"));
            }
            keys.extend([("enter", "next"), ("esc", "back")]);
            keys
        }
        Screen::Summary => vec![
            ("enter", "start"),
            ("esc", "back"),
            ("ctrl+r", "check again"),
        ],
        Screen::Progress => {
            let mut keys = if app.install.show_log {
                vec![("l", "steps"), ("up/down", "scroll")]
            } else {
                vec![("l", "log")]
            };
            if matches!(app.job, Job::Verify(_)) {
                keys.push(("esc", "stop"));
            }
            keys
        }
        Screen::Done | Screen::Failed => vec![("up/down", "choose"), ("enter", "confirm")],
    };
    if app.screen != Screen::Progress {
        keys.push(("ctrl+c", "quit"));
    }
    keys
}

fn draw_hints(f: &mut Frame, area: Rect, app: &App) {
    if let Some(notice) = &app.notice {
        f.render_widget(
            Paragraph::new(Span::styled(format!(" {notice}"), warn())),
            area,
        );
        return;
    }
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (key, action) in hints(app) {
        let cells = width(key) + 1 + width(action) + 2;
        if used + cells > area.width as usize + 2 {
            break;
        }
        used += cells;
        spans.push(Span::styled(key, bold()));
        spans.push(Span::raw(format!(" {action}  ")));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_title(f: &mut Frame, area: Rect, app: &App) {
    let left = " Fedora installer for the HP Googlebook 14";
    let right = match app.wizard_position() {
        Some(at) => format!("{}  {} of {} ", title(app), at + 1, app.wizard().len()),
        None => format!("{} ", title(app)),
    };
    let w = area.width as usize;
    let pad = w.saturating_sub(width(left) + width(&right));
    let bar = fit(&format!("{left}{}{right}", " ".repeat(pad)), w);
    f.render_widget(Paragraph::new(Span::styled(bar, selected())), area);
}

fn draw_steps(f: &mut Frame, area: Rect, app: &App, block: Block) {
    let inner = block.inner(area);
    f.render_widget(block.title(" Steps "), area);
    let mut pen = Pen {
        f,
        area: inner,
        y: inner.y,
    };
    let ended = matches!(app.screen, Screen::Progress | Screen::Done | Screen::Failed);
    let (names, current): (Vec<&str>, usize) = match (app.screen, &app.job) {
        (Screen::Backups, _) => (vec!["Machine", "Backups"], 1),
        (Screen::RestoreConfirm, _) => (vec!["Machine", "Backups", "Restore"], 2),
        (_, Job::Verify(_)) if ended => (vec!["Machine", "Backups", "Check"], 2),
        (_, Job::Restore { .. }) if ended => (vec!["Machine", "Backups", "Restore", "Progress"], 3),
        _ => {
            let screens = app.wizard();
            let current = if ended {
                screens.len()
            } else {
                app.wizard_position().unwrap_or(0)
            };
            (
                screens
                    .iter()
                    .map(|s| s.title())
                    .chain(["Install"])
                    .collect(),
                current,
            )
        }
    };
    for (i, name) in names.into_iter().enumerate() {
        let (marker, style) = match i.cmp(&current) {
            std::cmp::Ordering::Less => (" ", plain()),
            std::cmp::Ordering::Equal => (">", bold()),
            std::cmp::Ordering::Greater => (" ", dim()),
        };
        pen.line(Span::styled(format!("{marker} {name}"), style));
    }
}

pub fn draw(f: &mut Frame, app: &App, theme: &Theme) {
    let area = f.area();
    // borders and anything else drawn without a style get the plain colour too
    f.buffer_mut().set_style(area, plain());
    if area.width < 72 || area.height < 22 {
        let text = "The screen is too small: 80 columns by 25 rows are needed.";
        f.render_widget(Paragraph::new(text), area);
        return;
    }
    let top = Rect { height: 1, ..area };
    let hint = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    draw_title(f, top, app);
    draw_hints(f, hint, app);

    // on the laptop's console a full-width form would be mostly empty space,
    // so the panel has a largest size and sits in the middle
    let roomy = area.width >= 100 && area.height >= 34;
    let w = area.width.min(128);
    let h = (area.height - 2).min(36);
    let panel = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + 1 + (area.height - 2 - h) / 2,
        width: w,
        height: h,
    };
    let block = || {
        let block = Block::bordered();
        if theme.ascii {
            block.border_set(ASCII_BORDER)
        } else {
            block
        }
    };
    let main = if roomy {
        let side = Rect { width: 22, ..panel };
        draw_steps(f, side, app, block().padding(Padding::new(1, 1, 1, 1)));
        Rect {
            x: panel.x + 23,
            width: panel.width - 23,
            ..panel
        }
    } else {
        panel
    };
    let padding = if roomy {
        Padding::new(3, 3, 1, 1)
    } else {
        Padding::horizontal(1)
    };
    let frame = block().title(format!(" {} ", title(app))).padding(padding);
    let inner = frame.inner(main);
    f.render_widget(frame, main);

    let mut pen = Pen {
        f,
        area: inner,
        y: inner.y,
    };
    match app.screen {
        Screen::Loading => pen.text("Checking the machine.", plain()),
        Screen::LoadFailed => load_failed(&mut pen, app),
        Screen::Machine => machine(&mut pen, app),
        Screen::Disk => disk(&mut pen, app),
        Screen::Backup => backup(&mut pen, app),
        Screen::Backups => backups(&mut pen, app),
        Screen::RestoreConfirm => restore(&mut pen, app),
        Screen::Firmware => firmware(&mut pen, app),
        Screen::Speaker => speaker(&mut pen, app),
        Screen::Region => region(&mut pen, app),
        Screen::User => user(&mut pen, app),
        Screen::Encryption => encryption(&mut pen, app),
        Screen::Summary => summary(&mut pen, app),
        Screen::Progress => progress(&mut pen, app),
        Screen::Done => done(&mut pen, app),
        Screen::Failed => failed(&mut pen, app),
    }
}

fn backend_errors(pen: &mut Pen, app: &App, screen: Screen) {
    let messages: Vec<String> = app.errors_for(screen).map(|e| e.message.clone()).collect();
    if !messages.is_empty() {
        pen.gap();
        for message in messages {
            pen.text(&message, bad());
        }
    }
}

fn load_failed(pen: &mut Pen, app: &App) {
    pen.text("The installer backend could not be run.", bad());
    pen.gap();
    pen.text(app.load_error.as_deref().unwrap_or(""), plain());
    pen.gap();
    pen.pair("Backend", &app.backend_name);
    pen.gap();
    pen.text(
        "It is found through QUARTZ_INSTALL, or as quartz-install on the path.",
        dim(),
    );
}

fn machine(pen: &mut Pen, app: &App) {
    // the licence notice asks for this line on the installer's first screen
    pen.text("Quartz Linux by Charlie Hamazato (chardidathing)", dim());
    pen.text("https://chardidath.ing", dim());
    pen.gap();
    let probe = &app.probe;
    let model = if probe.machine.model.is_empty() {
        "Unknown"
    } else {
        &probe.machine.model
    };
    pen.pair("Model", model);
    let media = probe.disks.iter().find(|d| d.is_install_media);
    let media = media.map_or("Not found".to_string(), |d| {
        format!("{}, {}, {}", d.path, d.model, size(d.size_bytes))
    });
    pen.pair("Install media", &media);
    match &probe.payload {
        Some(p) if p.found => {
            pen.pair(
                "System image",
                &format!("{}, kernel {}, {}", p.name, p.kernel, size(p.size_bytes)),
            );
        }
        Some(_) => pen.pair_styled(
            "System image",
            "Not readable. Is the install media still plugged in?",
            bad(),
        ),
        None => {}
    }
    match app.targets().count() {
        0 => pen.pair_styled("Disks", "None that can be installed to", bad()),
        1 => pen.pair("Disks", "1 that can be installed to"),
        n => pen.pair("Disks", &format!("{n} that can be installed to")),
    }
    let sources = &probe.firmware_sources;
    let complete = sources.iter().filter(|s| s.complete).count();
    match sources.len() {
        0 => pen.pair_styled("Device firmware", "No source found", warn()),
        1 => pen.pair(
            "Device firmware",
            &format!("1 source found, {complete} complete"),
        ),
        n => pen.pair(
            "Device firmware",
            &format!("{n} sources found, {complete} complete"),
        ),
    }
    let existing = probe.backup.existing.len();
    let store = match &probe.backup.store {
        Some(store) => format!(
            "{existing} on the install media, {} free",
            size(store.free_bytes)
        ),
        None => "No backup store on the install media".to_string(),
    };
    pen.pair("Backups", &store);
    pen.pair(
        "Network",
        if probe.network.online {
            "Online"
        } else {
            "Offline"
        },
    );
    pen.pair("Backend", &app.backend_name);
    pen.gap();
    if !probe.machine.is_quartz {
        pen.text(
            &format!(
                "This machine is not an HP Googlebook 14: it reports itself as \"{model}\". The \
                 installer writes the Googlebook's boot images and supports that laptop only, so \
                 it can't install or restore here."
            ),
            bad(),
        );
        pen.gap();
        choices(pen, &BLOCKED_CHOICES, app.machine_choice);
        return;
    }
    choices(pen, &MACHINE_CHOICES, app.machine_choice);
    pen.gap();
    let about = if app.machine_choice == 0 {
        "Fedora is installed on one disk, chosen on the next screen. Everything on that disk is \
         erased. Nothing is written before the erase is confirmed on the summary screen."
    } else {
        "A backup made by this installer is written back to a disk. Everything on that disk is \
         erased. Nothing is written before the erase is confirmed."
    };
    pen.text(about, plain());
}

/// the disks as a table, with the one at `chosen` marked. the install media is
/// listed so it's clear it was seen, and greyed out because it's never a target.
fn disk_table(pen: &mut Pen, app: &App, chosen: Option<&str>) {
    let w = pen.w();
    // path, size and type have natural widths. the model takes what's left
    // after the contents column.
    let (path_w, size_w, type_w, contents_w) = (16, 9, 7, 22);
    let model_w = w
        .saturating_sub(4 + path_w + size_w + type_w + contents_w)
        .clamp(8, 40);
    let row = |path: &str, size: &str, model: &str, kind: &str, last: &str| {
        format!(
            "{}{}{} {}{last}",
            fit(path, path_w),
            fit(size, size_w),
            fit(model, model_w),
            fit(kind, type_w)
        )
    };
    pen.line(Span::styled(
        format!("    {}", row("Disk", "Size", "Model", "Type", "Contents")),
        dim(),
    ));
    if app.probe.disks.is_empty() {
        pen.text("No disks found.", bad());
    }
    for d in &app.probe.disks {
        let cells = |last: &str| row(&d.path, &size(d.size_bytes), &d.model, &d.transport, last);
        if d.is_install_media {
            pen.line(Span::styled(
                fit(&format!("    {}", cells("Install media")), w),
                dim(),
            ));
            continue;
        }
        let is_chosen = chosen == Some(d.path.as_str());
        let marker = if is_chosen { "(*)" } else { "( )" };
        let last = if d.mounted {
            format!("{}, mounted", contents(d))
        } else {
            contents(d).to_string()
        };
        pen.line(option_line(marker, cells(&last), is_chosen, w));
    }
}

fn disk(pen: &mut Pen, app: &App) {
    disk_table(pen, app, app.disk.as_deref());
    pen.gap();

    match app.selected_disk() {
        Some(d) => {
            let path = &d.path;
            let what = match d.contents {
                Contents::Stock => format!(
                    "{path} holds the stock OS. The signed device firmware exists only there and \
                     in copies made of it."
                ),
                Contents::Quartz => {
                    format!("{path} holds an existing install for this laptop.")
                }
                Contents::Other => format!("{path} holds other data."),
                Contents::Empty => format!("{path} is empty."),
            };
            pen.text(&what, plain());
            if d.mounted {
                pen.text(
                    "It is mounted at the moment. The backend refuses a mounted disk.",
                    warn(),
                );
            }
            pen.text(&format!("Everything on {path} is erased."), bold());
        }
        None => pen.text(
            "There's no disk to install to. The install media can't be the target.",
            bad(),
        ),
    }
    backend_errors(pen, app, Screen::Disk);
}

fn backup(pen: &mut Pen, app: &App) {
    let w = pen.w();
    let info = &app.probe.backup;
    let path = app.disk.as_deref().unwrap_or("");
    let free = info.store.as_ref().map_or(0, |s| s.free_bytes);
    match &info.store {
        Some(store) => pen.pair(
            "Backup store",
            &format!(
                "{}, {}, {} free",
                store.path,
                store.filesystem,
                size(store.free_bytes)
            ),
        ),
        None => pen.pair_styled(
            "Backup store",
            "None on the install media, so no backup can be made",
            warn(),
        ),
    }
    pen.gap();
    for level in &info.levels {
        let chosen = app.backup == level.id;
        let name = fit(&capitalised(&level.id), 10);
        let need = size(level.estimate_bytes);
        if app.level_available(&level.id) {
            let row = format!("{name}up to {need}");
            pen.line(option_line(
                if chosen { "(*)" } else { "( )" },
                row,
                chosen,
                w,
            ));
            pen.text_indented(4, &level.description, plain());
        } else {
            let why = if info.store.is_none() {
                format!("up to {need}, nowhere to put it")
            } else {
                format!(
                    "up to {need}, {} more than is free",
                    size(level.estimate_bytes.saturating_sub(free))
                )
            };
            pen.line(Span::styled(fit(&format!("(-) {name}{why}"), w), dim()));
            pen.text_indented(4, &level.description, dim());
        }
    }
    let none = app.backup == NO_BACKUP;
    pen.line(option_line(
        if none { "(*)" } else { "( )" },
        "None".to_string(),
        none,
        w,
    ));
    pen.text_indented(
        4,
        &format!("Nothing is saved. After the install the stock OS of {path} exists only in copies made elsewhere."),
        if none { warn() } else { plain() },
    );
    pen.gap();
    pen.text(
        "A backup is made and checked before anything is erased. If that fails the install stops \
         with the disk unchanged.",
        plain(),
    );
    let privacy = if info.privacy.is_empty() {
        "It holds this machine's identity (serial number, MAC addresses, calibration) and stays on \
         the install media."
    } else {
        &info.privacy
    };
    pen.text(privacy, plain());
    match info.existing.len() {
        0 => {}
        1 => pen.text("1 backup is already on the install media.", dim()),
        n => pen.text(
            &format!("{n} backups are already on the install media."),
            dim(),
        ),
    }
    backend_errors(pen, app, Screen::Backup);
}

fn backup_facts(b: &ExistingBackup) -> String {
    let verified = if b.verified { "checked" } else { "not checked" };
    format!(
        "{}, {}, {}, {verified}",
        created(b),
        b.level,
        size(b.size_bytes)
    )
}

fn backups(pen: &mut Pen, app: &App) {
    let w = pen.w();
    let existing = &app.probe.backup.existing;
    match &app.probe.backup.store {
        Some(store) => pen.pair(
            "Backup store",
            &format!("{}, {} free", store.path, size(store.free_bytes)),
        ),
        None => pen.pair_styled("Backup store", "None on the install media", warn()),
    }
    pen.gap();
    if existing.is_empty() {
        pen.text("No backups on the install media.", plain());
        return;
    }
    let from_w = w.saturating_sub(4 + 18 + 10 + 9 + 9).clamp(8, 40);
    let row = |made: &str, level: &str, size: &str, from: &str, checked: &str| {
        format!(
            "{}{}{}{} {checked}",
            fit(made, 18),
            fit(level, 10),
            fit(size, 9),
            fit(from, from_w)
        )
    };
    pen.line(Span::styled(
        format!("    {}", row("Made", "Level", "Size", "From", "Checked")),
        dim(),
    ));
    let height = (pen.left() as usize).saturating_sub(5).max(1);
    let start = window(app.backups_cursor, existing.len(), height);
    for (i, b) in existing.iter().enumerate().skip(start).take(height) {
        let chosen = i == app.backups_cursor;
        let cells = row(
            &created(b),
            &capitalised(&b.level),
            &size(b.size_bytes),
            &b.source_disk_model,
            if b.verified { "Yes" } else { "No" },
        );
        pen.line(option_line(
            if chosen { "(*)" } else { "( )" },
            cells,
            chosen,
            w,
        ));
    }
    pen.gap();
    if let Some(b) = app.selected_backup() {
        pen.pair("Backup", &b.id);
        if !b.verified {
            pen.pair_styled(
                "",
                "Not checked since it was made. v reads it back against its checksums.",
                warn(),
            );
        }
    }
    pen.text(
        "Restoring erases a disk and writes the backup to it. It asks before it starts.",
        dim(),
    );
}

fn confirm_field(pen: &mut Pen, app: &App) {
    let prompt = format!("Type {CONFIRM_WORD} and press enter to start: ");
    pen.field(width(&prompt), 12, &app.confirm, false, true);
    pen.line(prompt);
    if let Some(error) = &app.confirm_error {
        pen.text(error, bad());
    }
}

fn restore(pen: &mut Pen, app: &App) {
    let Some(b) = app.selected_backup() else {
        pen.text("No backup is chosen.", bad());
        return;
    };
    pen.pair("Backup", &b.id);
    pen.pair("", &backup_facts(b));
    pen.pair("Taken from", &b.source_disk_model);
    if !b.verified {
        pen.pair_styled(
            "",
            "This backup has not been checked since it was made.",
            warn(),
        );
    }
    if b.level != "full" {
        pen.pair_styled(
            "",
            &format!("A {} backup is not a complete copy of the disk.", b.level),
            warn(),
        );
    }
    pen.gap();
    pen.line(Span::styled("Restore to", bold()));
    disk_table(pen, app, app.restore_disk.as_deref());
    pen.gap();
    match &app.restore_disk {
        Some(path) => {
            pen.text(
                &format!("Everything on {path} is erased and replaced with the backup."),
                bold(),
            );
            confirm_field(pen, app);
        }
        None => pen.text("There's no disk to restore to.", bad()),
    }
}

fn firmware(pen: &mut Pen, app: &App) {
    let w = pen.w();
    pen.text(
        "The DSP, GPU and video firmware is signed for this laptop and isn't part of Fedora. It \
         is copied from one of these sources.",
        plain(),
    );
    pen.gap();
    let state_w = 28;
    for source in &app.probe.firmware_sources {
        let chosen = app.firmware == source.id;
        let marker = if chosen { "(*)" } else { "( )" };
        let state = match source.missing.len() {
            _ if source.complete => "Complete".to_string(),
            0 => "Incomplete".to_string(),
            1 => "Incomplete, 1 part missing".to_string(),
            n => format!("Incomplete, {n} parts missing"),
        };
        let description = fit(
            &capitalised(&source.description),
            w.saturating_sub(4 + state_w + 1),
        );
        pen.line(option_line(
            marker,
            format!("{description} {state}"),
            chosen,
            w,
        ));
    }
    let none = app.firmware == NO_FIRMWARE;
    pen.line(option_line(
        if none { "(*)" } else { "( )" },
        "None".to_string(),
        none,
        w,
    ));
    pen.gap();
    for d in app.targets().filter(|d| d.encrypted) {
        pen.text(
            &format!(
                "The install on {} is encrypted, so its firmware can't be read from here. A bundle \
                 made on that system can: quartz-install firmware bundle --source dir:/",
                d.path
            ),
            dim(),
        );
        pen.gap();
    }

    if none {
        pen.text(
            "Without the firmware these don't work: battery and charging status, sound, USB-C role \
             switching, displays over USB-C, 3D acceleration and hardware video decoding. It can \
             be added to the installed system later with quartz-install firmware install.",
            plain(),
        );
        if app
            .selected_disk()
            .is_some_and(|d| d.contents == Contents::Stock)
        {
            pen.gap();
            pen.text(
                "The disk chosen for the install holds the stock OS. Once it is erased the \
                 firmware exists only in copies made beforehand.",
                warn(),
            );
        }
    } else if let Some(source) = app
        .probe
        .firmware_sources
        .iter()
        .find(|s| s.id == app.firmware)
    {
        if source.complete {
            pen.text("Every part is in this source.", good());
        } else {
            pen.text(
                "Missing from this source. What it has is installed.",
                warn(),
            );
            // leave room for a backend error under the list
            let room = (pen.left() as usize).saturating_sub(2).max(1);
            let shown = if source.missing.len() > room {
                room - 1
            } else {
                source.missing.len()
            };
            for file in &source.missing[..shown] {
                pen.line(format!(
                    "  {}",
                    fit(&missing_part(file), w.saturating_sub(2)).trim_end()
                ));
            }
            if shown < source.missing.len() {
                pen.line(Span::styled(
                    format!("  and {} more", source.missing.len() - shown),
                    dim(),
                ));
            }
        }
    }
    backend_errors(pen, app, Screen::Firmware);
}

fn speaker(pen: &mut Pen, app: &App) {
    let w = pen.w();
    let options = [
        (
            Speaker::Quiet,
            "Quiet",
            "Every amplifier limit stays in place.",
        ),
        (
            Speaker::Loud,
            "Loud",
            "About 15 dB louder, still below the stock OS. Relies on the DSP's speaker protection, \
             which has not been seen to limit anything, and on a service that lowers the level \
             when the amplifiers' sense data is missing.",
        ),
    ];
    for (profile, name, description) in options {
        let chosen = app.speaker == profile;
        pen.line(option_line(
            if chosen { "(*)" } else { "( )" },
            name.to_string(),
            chosen,
            w,
        ));
        pen.text_indented(4, description, plain());
        pen.gap();
    }
    pen.text("The profile can be changed on the installed system:", dim());
    pen.text("sudo quartz-speaker-profile loud", dim());
    backend_errors(pen, app, Screen::Speaker);
}

fn filter_column(f: &mut Frame, area: Rect, title: &str, list: &FilterList, focused: bool) {
    let w = area.width as usize;
    let mut pen = Pen { f, area, y: area.y };
    let marker = if focused { ">" } else { " " };
    pen.line(Span::styled(
        format!("{marker} {title}"),
        if focused { bold() } else { dim() },
    ));
    let prompt = "  Filter: ";
    let filter_y = pen.y;
    pen.line(Line::from(vec![
        Span::styled(prompt, dim()),
        Span::raw(
            fit(&list.filter, w.saturating_sub(width(prompt)))
                .trim_end()
                .to_string(),
        ),
    ]));
    if focused {
        let x = area.x + (width(prompt) + width(&list.filter)).min(w.saturating_sub(1)) as u16;
        pen.f.set_cursor_position(Position::new(x, filter_y));
    }
    pen.gap();
    if list.matches.is_empty() {
        pen.line(Span::styled("  No matches", dim()));
        pen.line(Span::styled(
            fit(&format!("  {} stays chosen", list.value), w),
            dim(),
        ));
        return;
    }
    let height = pen.left() as usize;
    let start = window(list.cursor, list.matches.len(), height);
    for (at, &item) in list.matches.iter().enumerate().skip(start).take(height) {
        let chosen = at == list.cursor;
        let text = fit(
            &format!("{} {}", if chosen { ">" } else { " " }, list.items[item]),
            w,
        );
        let style = match (chosen, focused) {
            (true, true) => selected(),
            (true, false) => bold(),
            _ => plain(),
        };
        pen.line(Span::styled(text, style));
    }
}

fn region(pen: &mut Pen, app: &App) {
    let errors = app.errors_for(Screen::Region).count() as u16;
    // under the lists: a gap, the layout's state and the field for trying it
    let reserve = 3 + if errors > 0 { errors + 1 } else { 0 };
    let area = pen.take(pen.left().saturating_sub(reserve));
    let gap = 2;
    let col = (area.width.saturating_sub(2 * gap)) / 3;
    let lists = [
        ("Timezone", &app.timezone),
        ("Locale", &app.locale),
        ("Keyboard", &app.keymap),
    ];
    for (i, (title, list)) in lists.into_iter().enumerate() {
        let x = area.x + i as u16 * (col + gap);
        filter_column(
            pen.f,
            Rect {
                x,
                width: col,
                ..area
            },
            title,
            list,
            app.region_focus == i,
        );
    }
    pen.gap();
    let (state, style) = keymap_state(app);
    pen.line(Span::styled(
        fit(&state, pen.w()).trim_end().to_string(),
        style,
    ));
    let focused = app.region_focus == REGION_TEST;
    let prompt = format!(
        "{} Type here to test the layout: ",
        if focused { ">" } else { " " }
    );
    pen.field(width(&prompt), 30, &app.keymap_test, false, focused);
    pen.line(Span::styled(prompt, if focused { bold() } else { plain() }));
    backend_errors(pen, app, Screen::Region);
}

/// the layout the console has, for a short label
fn active_layout(app: &App) -> &str {
    app.keymap_active.as_deref().unwrap_or("not changed")
}

/// one line on what happened to the keymap that was picked
fn keymap_state(app: &App) -> (String, Style) {
    match &app.keymap_result {
        None => (
            "The keyboard layout is loaded on the console when the list is left.".into(),
            dim(),
        ),
        Some((name, KeymapResult::Loaded)) => (
            format!("Console layout: {name}, loaded with loadkeys {name}"),
            good(),
        ),
        Some((name, KeymapResult::Skipped)) => (
            format!("Layout not loaded (not root on a console). Would run: loadkeys {name}"),
            warn(),
        ),
        Some((name, KeymapResult::Failed(why))) => (
            format!(
                "loadkeys {name} failed ({why}). Console layout: {}",
                active_layout(app)
            ),
            bad(),
        ),
    }
}

/// one row per field of the user form: a box to type in, or a tick box
fn form_rows(pen: &mut Pen, app: &App, fields: &[Field]) {
    const LABEL: usize = 22;
    let form = &app.user;
    // room is kept beside the boxes for the layout the passwords are typed in
    let field_w = pen.w().saturating_sub(LABEL + 2 + 22).min(40);
    for &field in fields {
        let focused = form.focus == field;
        let marker = if focused { ">" } else { " " };
        let label = Span::styled(
            format!("{marker} {}", fit(field.label(), LABEL)),
            if focused { bold() } else { plain() },
        );
        match form.text(field) {
            Some(text) => {
                pen.field(LABEL + 2, field_w, text, field.secret(), focused);
                if field.secret() && pen.left() > 0 {
                    let x = (LABEL + 2 + field_w + 1) as u16;
                    let note = Rect {
                        x: pen.area.x + x,
                        y: pen.y,
                        width: pen.area.width.saturating_sub(x),
                        height: 1,
                    };
                    let text = format!("layout: {}", active_layout(app));
                    pen.f
                        .render_widget(Paragraph::new(Span::styled(text, dim())), note);
                }
                // the label is drawn over the row's start only, so the box stays
                let row = Rect {
                    x: pen.area.x,
                    y: pen.y,
                    width: (LABEL + 2) as u16,
                    height: 1,
                };
                if pen.left() > 0 {
                    pen.f.render_widget(Paragraph::new(label), row);
                    pen.y += 1;
                }
            }
            None => {
                let (on, note) = match (field, form.admin, form.encrypt) {
                    (Field::Encrypt, _, true) => (true, "a passphrase is asked for at every start"),
                    (Field::Encrypt, _, false) => (false, "not encrypted"),
                    (_, true, _) => (true, "can use sudo, the root account stays locked"),
                    (_, false, _) => (false, "no sudo, the root account gets a password"),
                };
                let tick = if on { "[x]" } else { "[ ]" };
                pen.line(Line::from(vec![
                    label,
                    Span::styled(tick, if focused { bold() } else { plain() }),
                    Span::styled(format!(" {note}"), dim()),
                ]));
            }
        }
        if let Some(error) = form.shown_error(field) {
            pen.text_indented(LABEL + 2, &error, bad());
        }
    }
    // the passwords are typed in whatever the console has, so say when that
    // isn't the layout that was picked
    if let Some((_, KeymapResult::Skipped | KeymapResult::Failed(_))) = &app.keymap_result {
        pen.gap();
        let (state, style) = keymap_state(app);
        pen.text(&state, style);
    }
}

fn user(pen: &mut Pen, app: &App) {
    form_rows(pen, app, &app.user.fields());
    backend_errors(pen, app, Screen::User);
}

fn encryption(pen: &mut Pen, app: &App) {
    form_rows(pen, app, &app.user.encryption_fields());
    pen.gap();
    if app.user.encrypt {
        pen.text(
            "The system and /home are encrypted with LUKS2. /boot is not: the boot menu reads the \
             kernels from it.",
            plain(),
        );
        pen.text(
            "The passphrase is typed on the laptop's own keyboard at every start, before anything \
             else runs, in the keyboard layout chosen here.",
            plain(),
        );
        pen.text(
            "Without the passphrase nothing on the disk can be read again, by anyone. There is no \
             other way in.",
            warn(),
        );
    } else {
        pen.text(
            "Without encryption, anyone who has the laptop or its disk can read what's on it.",
            plain(),
        );
        pen.text(
            "Encryption can't be turned on later without installing again.",
            dim(),
        );
    }
    backend_errors(pen, app, Screen::Encryption);
}

fn summary(pen: &mut Pen, app: &App) {
    let disk = app.selected_disk();
    let path = disk.map_or("no disk", |d| d.path.as_str());
    let disk_line = disk.map_or("None".to_string(), |d| {
        let holds = match d.contents {
            Contents::Stock => "stock OS",
            Contents::Quartz => "existing install",
            Contents::Other => "other data",
            Contents::Empty => "empty",
        };
        format!("{}, {}, {} ({holds})", d.path, size(d.size_bytes), d.model)
    });
    pen.pair("Disk", &disk_line);
    let source = app
        .probe
        .firmware_sources
        .iter()
        .find(|s| s.id == app.firmware);
    let firmware = match source {
        Some(s) if s.complete => capitalised(&s.description),
        Some(s) => format!("{} (incomplete)", capitalised(&s.description)),
        None => "None".to_string(),
    };
    if app.backup_applies() {
        let level = app
            .probe
            .backup
            .levels
            .iter()
            .find(|l| l.id == app.backup_choice());
        match level {
            Some(l) => pen.pair(
                "Backup first",
                &format!(
                    "{}, up to {}, to the install media",
                    capitalised(&l.id),
                    size(l.estimate_bytes)
                ),
            ),
            None => pen.pair_styled("Backup first", "None: the stock OS is not saved", warn()),
        }
    }
    pen.pair("Device firmware", &firmware);
    pen.pair(
        "Speakers",
        if app.speaker == Speaker::Quiet {
            "Quiet"
        } else {
            "Loud"
        },
    );
    pen.pair("Timezone", &app.timezone.value);
    pen.pair("Locale", &app.locale.value);
    pen.pair("Keyboard", &app.keymap.value);
    pen.pair("Hostname", &app.user.hostname.value);
    let user = &app.user;
    let role = if user.admin {
        "administrator"
    } else {
        "not an administrator"
    };
    let who = if user.full_name.value.trim().is_empty() {
        format!("{}, {role}", user.username.value)
    } else {
        format!(
            "{} ({}), {role}",
            user.full_name.value.trim(),
            user.username.value
        )
    };
    pen.pair("User", &who);
    pen.pair(
        "Root account",
        if user.admin { "Locked" } else { "Password set" },
    );
    if user.encrypt {
        pen.pair_styled(
            "Encryption",
            "On: the passphrase is needed at every start",
            bold(),
        );
    } else {
        pen.pair("Encryption", "None: the disk is not encrypted");
    }
    pen.gap();

    if source.is_none() && disk.is_some_and(|d| d.contents == Contents::Stock) {
        pen.text(
            "No firmware source is chosen and the disk holds the stock OS. Once it is erased the \
             firmware exists only in copies made beforehand.",
            warn(),
        );
        pen.gap();
    }

    if app.validating {
        pen.text("Checking the answers.", dim());
        return;
    }
    if let Some(error) = &app.validate_failed {
        pen.text("The answers could not be checked.", bad());
        pen.text(error, plain());
        return;
    }
    if !app.backend_errors.is_empty() {
        pen.text("The backend found problems with these answers:", bad());
        for error in &app.backend_errors {
            pen.text_indented(2, &error.message, bad());
        }
        pen.text("Enter goes to the screen with the first one.", dim());
        return;
    }
    pen.text(
        &format!("Everything on {path} is erased when the install starts."),
        bold(),
    );
    confirm_field(pen, app);
}

fn bar(percent: f64, w: usize) -> String {
    let cells = w.saturating_sub(7).clamp(10, 60);
    let filled = ((percent / 100.0) * cells as f64).round() as usize;
    // plain characters: the console font is only trusted for box drawing
    format!(
        "[{}{}] {:>3.0}%",
        "#".repeat(filled),
        "-".repeat(cells - filled),
        percent
    )
}

fn log_tail(pen: &mut Pen, log: &[String], height: usize, scroll: usize) {
    let w = pen.w();
    let end = log
        .len()
        .saturating_sub(scroll.min(log.len().saturating_sub(height)));
    let start = end.saturating_sub(height);
    for line in &log[start..end] {
        let style = if line.starts_with("error") {
            bad()
        } else {
            plain()
        };
        pen.line(Span::styled(fit(line, w).trim_end().to_string(), style));
    }
    for _ in (end - start)..height {
        pen.gap();
    }
}

fn progress(pen: &mut Pen, app: &App) {
    let install = &app.install;
    let heading = match &app.job {
        Job::Install => format!("Installing on {}", app.disk.as_deref().unwrap_or("")),
        Job::Verify(id) => format!("Checking {id}"),
        Job::Restore { backup, disk } => format!("Restoring {backup} to {disk}"),
    };
    pen.text(&heading, bold());
    pen.gap();
    // the bar and message keep the last three rows
    let height = pen.left().saturating_sub(4) as usize;
    if install.show_log {
        pen.line(Span::styled("Log", dim()));
        log_tail(pen, &install.log, height.saturating_sub(1), install.scroll);
    } else if install.steps.is_empty() {
        pen.text("Starting the backend.", dim());
        for _ in 1..height {
            pen.gap();
        }
    } else {
        let started = install.steps.len();
        let more = (install.total as usize).saturating_sub(started);
        let rows = if more > 0 {
            height.saturating_sub(1)
        } else {
            height
        };
        let skip = started.saturating_sub(rows);
        for (i, step) in install.steps.iter().enumerate().skip(skip) {
            let current = i + 1 == started && !install.done;
            let (mark, style) = if current {
                ("[>]", bold())
            } else {
                ("[x]", plain())
            };
            pen.line(Span::styled(
                format!("{mark} {:>2}  {}", i + 1, step.title),
                style,
            ));
        }
        if more > 0 {
            let text = if more == 1 {
                "1 more step".to_string()
            } else {
                format!("{more} more steps")
            };
            pen.line(Span::styled(format!("        {text}"), dim()));
        }
        for _ in (started - skip + usize::from(more > 0))..height {
            pen.gap();
        }
    }
    pen.gap();
    pen.line(bar(install.percent, pen.w()));
    pen.line(fit(&install.message, pen.w()).trim_end().to_string());
}

fn choices(pen: &mut Pen, names: &[&str], choice: usize) {
    for (i, name) in names.iter().enumerate() {
        let chosen = i == choice;
        let row = format!("{} {name}", if chosen { ">" } else { " " });
        pen.line(Span::styled(
            fit(&row, 28),
            if chosen { selected() } else { plain() },
        ));
    }
}

fn log_path(app: &App) -> String {
    app.log_path
        .as_ref()
        .map_or("Not written".to_string(), |p| p.display().to_string())
}

fn done(pen: &mut Pen, app: &App) {
    let headline = match &app.job {
        Job::Restore { backup, disk } => format!("{backup} is restored to {disk}."),
        _ => format!(
            "Fedora is installed on {}.",
            app.disk.as_deref().unwrap_or("")
        ),
    };
    pen.text(&headline, good());
    pen.gap();
    pen.pair("Steps", &format!("{} completed", app.install.steps.len()));
    pen.pair(
        "Restart needed",
        if app.install.reboot_needed {
            "Yes"
        } else {
            "No"
        },
    );
    pen.pair("Log", &log_path(app));
    if !app.install.not_restored.is_empty() {
        pen.pair_styled("Not restored", &app.install.not_restored.join(", "), warn());
    }
    for (i, warning) in app.install.warnings.iter().enumerate() {
        pen.pair_styled(if i == 0 { "Warnings" } else { "" }, warning, warn());
    }
    pen.gap();
    choices(pen, &DONE_CHOICES, app.choice);
}

fn failed(pen: &mut Pen, app: &App) {
    let install = &app.install;
    pen.text(install.error.as_deref().unwrap_or("It failed."), bad());
    pen.gap();
    if let Some(step) = install.steps.last() {
        pen.pair(
            "Step",
            &format!(
                "{} of {}: {}",
                install.steps.len(),
                install.total,
                step.title
            ),
        );
    }
    pen.pair("Log", &log_path(app));
    let disk = match &app.job {
        Job::Install => app.disk.as_deref(),
        Job::Restore { disk, .. } => Some(disk.as_str()),
        // a check only reads
        Job::Verify(_) => None,
    };
    if let Some(path) = disk {
        match install.disk_changed {
            Some(false) => pen.pair_styled("Disk", &format!("{path} was not changed."), good()),
            Some(true) => pen.pair_styled("Disk", &format!("{path} has been written to."), warn()),
            None => pen.pair("Disk", &format!("{path} may have been written to.")),
        }
    }
    pen.gap();
    let names = app.failed_choices();
    let room = pen.left().saturating_sub(names.len() as u16 + 2) as usize;
    if room >= 2 {
        pen.line(Span::styled("End of the log", dim()));
        let height = (room - 1).min(install.log.len());
        log_tail(pen, &install.log, height, 0);
        pen.gap();
    }
    choices(pen, &names, app.choice);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(1_024_000_000_000), "1.0 TB");
        assert_eq!(size(256_000_000_000), "256 GB");
        assert_eq!(size(62_000_000_000), "62 GB");
        assert_eq!(size(512_000_000), "512 MB");
        assert_eq!(size(2_100_000_000), "2.1 GB");
    }

    #[test]
    fn fit_pads_and_cuts() {
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("abcdef", 4), "ab..");
        assert_eq!(fit("abcdef", 6), "abcdef");
        assert_eq!(width(&fit("héllo wörld", 7)), 7);
    }

    #[test]
    fn wrap_breaks_between_words() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("", 7), Vec::<String>::new());
        assert_eq!(wrap("unbreakable", 4), vec!["unbreakable"]);
    }

    #[test]
    fn window_keeps_the_cursor_visible() {
        assert_eq!(window(0, 100, 10), 0);
        assert_eq!(window(50, 100, 10), 45);
        assert_eq!(window(99, 100, 10), 90);
        assert_eq!(window(3, 5, 10), 0);
    }

    #[test]
    fn bar_is_a_fixed_width() {
        assert_eq!(bar(0.0, 27), "[--------------------]   0%");
        assert_eq!(bar(50.0, 27), "[##########----------]  50%");
        assert_eq!(bar(100.0, 27), "[####################] 100%");
    }
}
