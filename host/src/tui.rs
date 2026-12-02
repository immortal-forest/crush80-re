//! `crush80 tui`: every setting, the daemon's status and a live picture of the board, in a terminal.
//!
//! It edits the same config file as `crush80 set` (same checks, same poke), so the daemon, the CLI and
//! this stay in step. The live picture: while this is open it touches $XDG_RUNTIME_DIR/crush80.watch
//! every second, and the daemon, seeing that, writes the colours it sends to crush80.frame (at most
//! 20 times a second, and only then: nobody watching costs nothing).

use super::*;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, List, ListItem, ListState, Paragraph};

fn run_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())
}

// ── the daemon's side ────────────────────────────────────────────────────────
pub struct Preview {
    frame: String,
    watch: String,
    checked: Option<Instant>,
    watched: bool,
    wrote: Option<Instant>,
    last: Vec<u8>,
}

impl Preview {
    pub fn new() -> Preview {
        let run = run_dir();
        Preview {
            frame: format!("{run}/crush80.frame"),
            watch: format!("{run}/crush80.watch"),
            checked: None,
            watched: false,
            wrote: None,
            last: Vec::new(),
        }
    }

    /// Called with every frame; `bytes` (gamma-encoded RGB per LED) is only worked out when someone watches.
    pub fn show(&mut self, now: Instant, bytes: impl FnOnce() -> Vec<u8>) {
        if self.checked.is_none_or(|c| now.duration_since(c) >= Duration::from_secs(1)) {
            self.checked = Some(now);
            self.watched = mtime(&self.watch)
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .is_some_and(|age| age < Duration::from_secs(3));
        }
        if !self.watched {
            return;
        }
        let since = self.wrote.map(|w| now.duration_since(w));
        if since.is_some_and(|s| s < Duration::from_millis(50)) {
            return;
        }
        let b = bytes();
        if b == self.last && since.is_some_and(|s| s < Duration::from_secs(1)) {
            return; // unchanged: only a heartbeat once a second, so the picture reads as live
        }
        let tmp = format!("{}.tmp", self.frame);
        if fs::write(&tmp, &b).is_ok() {
            let _ = fs::rename(&tmp, &self.frame);
        }
        self.wrote = Some(now);
        self.last = b;
    }
}

// ── the terminal side ────────────────────────────────────────────────────────
enum Row {
    Head(String),
    Set(&'static Spec),
}

struct App<'a> {
    p: &'a Paths,
    rows: Vec<Row>,
    sel: usize, // index into rows, always a setting
    map: HashMap<String, String>,
    theme: Vec<(String, String)>, // (key, #hex) of every colour in theme.file
    theme_seen: (String, Option<SystemTime>),
    edit: Option<String>,
    msg: Option<(String, bool, Instant)>, // text, is an error, when
    status: String,
    running: bool,
    frame: Option<Vec<u8>>,
    keys: Vec<(f64, f64, usize, std::ops::Range<usize>)>,
}

fn section_name(head: &str) -> String {
    let t = head.trim().trim_start_matches('#').trim().trim_start_matches('─').trim_end_matches('─').trim();
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn rows() -> Vec<Row> {
    let mut out = vec![Row::Head("General".into())];
    for sp in SPECS {
        if sp.head.starts_with('\n') {
            out.push(Row::Head(section_name(sp.head)));
        }
        out.push(Row::Set(sp));
    }
    out
}

fn step(key: &str) -> f64 {
    match key {
        "brightness" | "saturation" | "music.glow" => 5.0,
        "speed" => 10.0,
        "music.reach" | "music.quiet" => 0.5,
        "typing.fade" => 0.1,
        _ => 1.0,
    }
}

fn fmt_num(v: f64, step: f64) -> String {
    if step < 1.0 {
        let s = format!("{v:.1}");
        s.strip_suffix(".0").map(String::from).unwrap_or(s)
    } else {
        format!("{}", v.round() as i64)
    }
}

fn hex_rgb(h: &str) -> Option<Color> {
    if !is_hex(h) {
        return None;
    }
    let n = u32::from_str_radix(&h[1..], 16).ok()?;
    Some(Color::Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

fn theme_colours(v: &serde_json::Value, out: &mut Vec<(String, String)>) {
    if let Some(o) = v.as_object() {
        for (k, x) in o {
            match x.as_str() {
                Some(s) if is_hex(s) => {
                    if !out.iter().any(|(e, _)| e == k) {
                        out.push((k.clone(), s.to_lowercase()));
                    }
                }
                _ => theme_colours(x, out),
            }
        }
    }
}

impl App<'_> {
    fn get(&self, sp: &Spec) -> String {
        self.map.get(sp.key).cloned().unwrap_or_else(|| sp.default.to_string())
    }

    fn get_key(&self, key: &str) -> String {
        spec(key).map(|sp| self.get(sp)).unwrap_or_default()
    }

    fn selected(&self) -> &'static Spec {
        match self.rows[self.sel] {
            Row::Set(sp) => sp,
            Row::Head(_) => &SPECS[0],
        }
    }

    fn refresh(&mut self) {
        self.map = read_map(self.p);
        self.running = daemon_pid(self.p).is_some();
        self.status = fs::read_to_string(&self.p.status).map(|s| s.trim().to_string()).unwrap_or_default();
        let fpath = format!("{}/crush80.frame", run_dir());
        let fresh = mtime(&fpath)
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .is_some_and(|age| age < Duration::from_millis(2500));
        self.frame = fresh.then(|| fs::read(&fpath).ok()).flatten().filter(|b| b.len() == NLED * 3);
        // the theme file's colours, re-read when it changes (a new wallpaper)
        let file = self.get_key("theme.file");
        let file = match file.strip_prefix("~/") {
            Some(r) => format!("{}/{r}", self.p.home),
            None => file,
        };
        let seen = (file.clone(), mtime(&file));
        if seen != self.theme_seen {
            self.theme.clear();
            if let Some(v) = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                theme_colours(&v, &mut self.theme);
            }
            self.theme_seen = seen;
        }
    }

    /// A colour setting's value as #hex, if it names one.
    fn colour_of(&self, v: &str) -> Option<String> {
        match v {
            _ if is_hex(v) => Some(v.to_lowercase()),
            "white" => Some("#ffffff".into()),
            "from" => self.colour_of(&self.get_key("theme.from")),
            "to" => self.colour_of(&self.get_key("theme.to")),
            _ => self.theme.iter().find(|(k, _)| k == v).map(|(_, h)| h.clone()),
        }
    }

    fn accent(&self) -> Color {
        self.colour_of(&self.get_key("theme.from")).and_then(|h| hex_rgb(&h)).unwrap_or(Color::Cyan)
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.msg = Some((text.into(), error, Instant::now()));
    }

    fn save(&mut self, key: &str, value: &str) {
        let value = value.trim();
        let Some(sp) = spec(key) else { return };
        if let Err(e) = check(sp, value) {
            return self.say(e, true);
        }
        if let Err(e) = write_key(self.p, key, value) {
            return self.say(format!("can't write {}: {e}", self.p.config), true);
        }
        if !poke(self.p) {
            self.say("saved; the daemon isn't running (s starts it)", true);
        }
        self.refresh();
    }

    /// ←/→ on the selected setting.
    fn nudge(&mut self, dir: i32) {
        let sp = self.selected();
        let v = self.get(sp);
        let cycle = |opts: Vec<String>| -> Option<String> {
            if opts.is_empty() {
                return None;
            }
            let i = opts.iter().position(|o| *o == v);
            let n = opts.len() as i32;
            let j = match i {
                Some(i) => (i as i32 + dir).rem_euclid(n),
                None if dir > 0 => 0,
                None => n - 1,
            };
            Some(opts[j as usize].clone())
        };
        let next = match &sp.check {
            Check::Words(w) => cycle(w.iter().map(|s| s.to_string()).collect()),
            Check::Color(w) => {
                let mut o: Vec<String> = w.iter().map(|s| s.to_string()).collect();
                if is_hex(&v) {
                    o.push(v.clone());
                }
                cycle(o)
            }
            Check::Num(lo, hi) => {
                let st = step(sp.key);
                let n = v.parse::<f64>().unwrap_or(*lo);
                let n = ((n / st).round() + dir as f64) * st;
                Some(fmt_num(n.clamp(*lo, *hi), st))
            }
            Check::Any if sp.key.starts_with("theme.") && sp.key != "theme.file" => {
                let mut o: Vec<String> = self.theme.iter().map(|(k, _)| k.clone()).collect();
                if !o.contains(&v) {
                    o.push(v.clone());
                }
                cycle(o)
            }
            _ => None,
        };
        match next {
            Some(n) if n != v => self.save(sp.key, &n),
            Some(_) => {}
            None => self.say("enter to type a value", false),
        }
    }

    fn value_spans(&self, sp: &Spec, on: bool) -> Vec<Span<'static>> {
        let v = self.get(sp);
        let accent = self.accent();
        let dim = Style::default().fg(Color::DarkGray);
        let cur = Style::default().fg(accent).add_modifier(Modifier::BOLD);
        let swatch = |h: &str| -> Span<'static> {
            match hex_rgb(h) {
                Some(c) => Span::styled("██", Style::default().fg(c)),
                None => Span::raw("  "),
            }
        };
        let mut out = Vec::new();
        match &sp.check {
            Check::Words(w) | Check::Color(w) => {
                for o in w.iter() {
                    out.push(Span::styled(format!("{o} "), if *o == v { cur } else { dim }));
                    out.push(Span::raw(" "));
                }
                if let Check::Color(_) = sp.check {
                    if is_hex(&v) {
                        out.push(Span::styled(format!("{v} "), cur));
                    }
                    if let Some(h) = self.colour_of(&v) {
                        out.push(swatch(&h));
                    }
                }
            }
            Check::Num(lo, hi) => {
                let n = v.parse::<f64>().unwrap_or(*lo);
                let f = ((n - lo) / (hi - lo)).clamp(0.0, 1.0);
                let w = 16;
                let k = (f * w as f64).round() as usize;
                out.push(Span::styled(if on { "‹ " } else { "  " }, dim));
                out.push(Span::styled(format!("{v:<5}"), cur));
                out.push(Span::styled(if on { " › " } else { "   " }, dim));
                out.push(Span::styled("━".repeat(k), Style::default().fg(accent)));
                out.push(Span::styled("━".repeat(w - k), Style::default().fg(Color::Indexed(238))));
            }
            Check::Colors => {
                out.push(Span::styled(format!("{v}  "), cur));
                for h in v.split_whitespace() {
                    out.push(swatch(h));
                    out.push(Span::raw(" "));
                }
            }
            Check::Any => {
                out.push(Span::styled(format!("{v}  "), cur));
                if let Some(h) = self.colour_of(&v) {
                    out.push(swatch(&h));
                    out.push(Span::styled(format!(" {h}"), dim));
                }
            }
        }
        out
    }

    /// The board: keys drawn 4 columns per key unit, two lines per row (a full line, then a half block,
    /// so rows have a gap), side bars either side, the logo underneath.
    fn board(&self) -> Vec<Line<'static>> {
        const U: f64 = 4.0;
        let cols = (WIDTH * U).round() as usize;
        let rgb = |i: usize| -> Color {
            match &self.frame {
                Some(f) => Color::Rgb(f[i * 3], f[i * 3 + 1], f[i * 3 + 2]),
                None => Color::Indexed(237),
            }
        };
        let key_rgb = |leds: &std::ops::Range<usize>| -> Color {
            match &self.frame {
                Some(f) => {
                    let n = leds.len() as u32;
                    let c = |o: usize| (leds.clone().map(|i| f[i * 3 + o] as u32).sum::<u32>() / n) as u8;
                    Color::Rgb(c(0), c(1), c(2))
                }
                None => Color::Indexed(237),
            }
        };
        let mut grid: Vec<Vec<Option<Color>>> = vec![vec![None; cols]; NROWS];
        for (x, w, r, leds) in &self.keys {
            let (a, b) = ((x * U).round() as usize, ((x + w) * U).round() as usize);
            let c = key_rgb(leds);
            for cell in &mut grid[*r][a..b.saturating_sub(1).min(cols)] {
                *cell = Some(c);
            }
        }
        let side = |range: std::ops::Range<usize>, line: usize| -> Span<'static> {
            let i = range.start + (line / 2).min(range.len() - 1);
            Span::styled("▐", Style::default().fg(rgb(i)))
        };
        let mut out = Vec::new();
        for (r, row) in grid.iter().enumerate() {
            for half in 0..2 {
                let line = r * 2 + half;
                let mut spans = vec![side(SIDE_L, line), Span::raw("  ")];
                for cell in row {
                    spans.push(match (cell, half) {
                        (Some(c), 0) => Span::styled(" ", Style::default().bg(*c)),
                        (Some(c), _) => Span::styled("▀", Style::default().fg(*c)),
                        (None, _) => Span::raw(" "),
                    });
                }
                spans.push(Span::raw("  "));
                spans.push(side(SIDE_R, line));
                out.push(Line::from(spans));
            }
        }
        let mut logo = vec![Span::styled("logo ", Style::default().fg(Color::DarkGray))];
        for i in LOGO {
            logo.push(Span::styled("▀▀", Style::default().fg(rgb(i))));
            logo.push(Span::raw(" "));
        }
        out.push(Line::from(logo));
        out
    }

    fn draw(&self, f: &mut ratatui::Frame) {
        let accent = self.accent();
        let dim = Style::default().fg(Color::DarkGray);
        let [top, board, stat, list, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(NROWS as u16 * 2 + 3),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(3),
        ])
        .areas(f.area());

        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" crush80 ", Style::default().fg(Color::Black).bg(accent).add_modifier(Modifier::BOLD)),
                Span::styled(format!("  {}", self.p.config.replace(&self.p.home, "~")), dim),
            ])),
            top,
        );

        let title = if self.frame.is_some() {
            " live ".to_string()
        } else if !self.running {
            " daemon not running ".to_string()
        } else {
            " no picture yet ".to_string()
        };
        f.render_widget(
            Paragraph::new(self.board()).alignment(Alignment::Center).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(dim)
                    .title(Span::styled(title, Style::default().fg(accent))),
            ),
            board,
        );

        let st = if self.running {
            Line::from(vec![Span::styled(" ● ", Style::default().fg(accent)), Span::raw(self.status.clone())])
        } else {
            Line::from(vec![
                Span::styled(" ○ ", Style::default().fg(Color::Red)),
                Span::raw("daemon not running — s starts it"),
            ])
        };
        f.render_widget(Paragraph::new(st), stat);

        let items: Vec<ListItem> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| match r {
                Row::Head(h) => ListItem::new(Line::from(Span::styled(
                    format!(" {h}"),
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                ))),
                Row::Set(sp) => {
                    let on = i == self.sel;
                    let mut spans = vec![Span::styled(
                        format!("   {:<14}", sp.key),
                        if on { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() },
                    )];
                    match (&self.edit, on) {
                        (Some(buf), true) => {
                            spans.push(Span::styled(format!("{buf}▏"), Style::default().fg(accent)));
                        }
                        _ => spans.extend(self.value_spans(sp, on)),
                    }
                    ListItem::new(Line::from(spans))
                }
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(self.sel));
        f.render_stateful_widget(
            List::new(items).highlight_style(Style::default().bg(Color::Indexed(236))),
            list,
            &mut state,
        );

        let sp = self.selected();
        let msg = match &self.msg {
            Some((m, err, at)) if at.elapsed() < Duration::from_secs(4) => {
                Span::styled(format!(" {m}"), Style::default().fg(if *err { Color::Red } else { accent }))
            }
            _ => Span::styled(format!(" {}", sp.help), Style::default().fg(Color::Gray)),
        };
        let keys = if self.edit.is_some() {
            " enter save   esc cancel   ctrl+u clear"
        } else {
            " ↑↓ move   ←→ change   enter type a value   d default   m music on/off   q quit"
        };
        f.render_widget(
            Paragraph::new(vec![Line::from(""), Line::from(msg), Line::from(Span::styled(keys, dim))]),
            foot,
        );
    }

    fn move_sel(&mut self, dir: i32) {
        let n = self.rows.len() as i32;
        let mut i = self.sel as i32;
        loop {
            i += dir;
            if i < 0 || i >= n {
                return;
            }
            if let Row::Set(_) = self.rows[i as usize] {
                self.sel = i as usize;
                return;
            }
        }
    }

    /// One key press; false to quit.
    fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if let Some(buf) = &mut self.edit {
            match code {
                KeyCode::Esc => self.edit = None,
                KeyCode::Enter => {
                    let v = buf.clone();
                    self.edit = None;
                    let key = self.selected().key;
                    self.save(key, &v);
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => buf.clear(),
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            }
            return true;
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.move_sel(1),
            KeyCode::Home | KeyCode::Char('g') => {
                self.sel = 0;
                self.move_sel(1);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.sel = self.rows.len();
                self.move_sel(-1);
            }
            KeyCode::Left | KeyCode::Char('h') => self.nudge(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => self.nudge(1),
            KeyCode::Enter | KeyCode::Char('e') => self.edit = Some(self.get(self.selected())),
            KeyCode::Char('d') => {
                let sp = self.selected();
                self.save(sp.key, sp.default);
                self.say(format!("{} back to {}", sp.key, sp.default), false);
            }
            KeyCode::Char('m') => {
                let to = if self.get_key("lights") == "music" { "still" } else { "music" };
                self.save("lights", to);
            }
            KeyCode::Char('s') if !self.running => {
                let ok = Command::new("systemctl").args(["--user", "start", "crush80"]).status().is_ok_and(|s| s.success());
                self.say(if ok { "daemon started" } else { "couldn't start it: systemctl --user status crush80" }, !ok);
            }
            _ => {}
        }
        true
    }
}

/// `crush80 tui` in a new terminal window (the launcher entry): $TERMINAL, else ghostty.
pub fn window() -> i32 {
    let term = std::env::var("TERMINAL").ok().filter(|t| !t.is_empty()).unwrap_or_else(|| "ghostty".into());
    let me = std::env::current_exe().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|_| "crush80".into());
    let err = Command::new(&term).args(["-e", &me, "tui"]).exec();
    eprintln!("crush80: can't start {term}: {err} (set $TERMINAL)");
    1
}

pub fn run(p: &Paths) -> i32 {
    let _ = ensure_config(p);
    let watch = format!("{}/crush80.watch", run_dir());
    let mut app = App {
        p,
        rows: rows(),
        sel: 1,
        map: HashMap::new(),
        theme: Vec::new(),
        theme_seen: (String::new(), None),
        edit: None,
        msg: None,
        status: String::new(),
        running: false,
        frame: None,
        keys: key_layout(),
    };
    let mut term = ratatui::init();
    let _ = ratatui::crossterm::execute!(std::io::stdout(), ratatui::crossterm::terminal::SetTitle("Crush80 keyboard"));
    let mut touched: Option<Instant> = None;
    let res = (|| -> std::io::Result<()> {
        loop {
            if touched.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                let _ = fs::write(&watch, "");
                touched = Some(Instant::now());
            }
            app.refresh();
            term.draw(|f| app.draw(f))?;
            if event::poll(Duration::from_millis(60))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind == KeyEventKind::Press && !app.key(k.code, k.modifiers) {
                        return Ok(());
                    }
                }
            }
        }
    })();
    ratatui::restore();
    let _ = fs::remove_file(&watch);
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("crush80: {e}");
            1
        }
    }
}
