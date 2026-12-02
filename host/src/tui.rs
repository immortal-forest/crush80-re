//! `crush80 tui`: every setting, the daemon's status and a live picture of the board, in a terminal.
//!
//! It edits the same config file as `crush80 set` (same checks, same poke), so the daemon, the CLI and
//! this stay in step. The live picture: while this is open it touches $XDG_RUNTIME_DIR/crush80.watch
//! every second, and the daemon, seeing that, writes the colours it sends to crush80.frame (at most
//! 20 times a second, and only then: nobody watching costs nothing).
//!
//! Colours are picked, not typed: the wallpaper's palette (whatever theme.file holds) and a hue
//! spectrum, shown by name, and the keyboard takes each one as you move so you see it for real.

use super::*;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph};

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

// ── colours, by name ─────────────────────────────────────────────────────────
const HUES: [(&str, f64); 13] = [
    ("red", 0.0),
    ("orange", 25.0),
    ("amber", 40.0),
    ("yellow", 55.0),
    ("lime", 85.0),
    ("green", 120.0),
    ("teal", 165.0),
    ("cyan", 185.0),
    ("sky", 205.0),
    ("blue", 230.0),
    ("violet", 265.0),
    ("purple", 290.0),
    ("pink", 325.0),
];
const SPECTRUM: usize = 36; // hue steps of 10°; index SPECTRUM is white
const WALL_ROW: usize = 22; // wallpaper swatches per picker row
const WARM_WHITE: Rgb = [1.0, 0.86, 0.72]; // what the daemon lights for white

fn hex_of(c: Rgb) -> String {
    let b = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

fn term_colour(c: Rgb) -> Color {
    let b = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::Rgb(b(c[0]), b(c[1]), b(c[2]))
}

fn hex_colour(h: &str) -> Option<Color> {
    is_hex(h).then(|| hex_rgb(h).map(term_colour)).flatten()
}

fn spectrum_hex(i: usize) -> String {
    hex_of(hsv_to_rgb(i as f64 / SPECTRUM as f64, 1.0, 1.0))
}

/// The keys' version of a colour: its hue, saturation pushed up, full brightness (the daemon's led_hue).
fn on_keys(hex: &str) -> Rgb {
    match led_hue(hex, 1.0) {
        Some((h, s)) => hsv_to_rgb(h, s, 1.0),
        None => WARM_WHITE,
    }
}

/// "orange", "deep blue", "pale pink", "white": what a colour looks like, in words.
fn describe(hex: &str) -> String {
    let Some(rgb) = hex_rgb(hex) else { return String::new() };
    let (h, s, v) = rgb_to_hsv(rgb);
    if s < 0.12 {
        return match v {
            v if v > 0.85 => "white",
            v if v > 0.3 => "grey",
            _ => "black (white on the keys)",
        }
        .into();
    }
    let deg = h * 360.0;
    let name = HUES
        .iter()
        .min_by(|a, b| {
            let d = |x: f64| ((x - deg + 540.0) % 360.0 - 180.0).abs();
            d(a.1).total_cmp(&d(b.1))
        })
        .map(|h| h.0)
        .unwrap_or("");
    let shade = if v < 0.45 {
        "deep "
    } else if s < 0.45 {
        "pale "
    } else {
        ""
    };
    format!("{shade}{name}")
}

/// The name of what the keys light for a colour: a hue name, or white.
fn key_name(hex: &str) -> String {
    match led_hue(hex, 1.0) {
        Some(_) => describe(&hex_of(on_keys(hex))),
        None => "white".into(),
    }
}

fn is_colour_key(k: &str) -> bool {
    matches!(k, "theme.from" | "theme.to" | "theme.logo" | "typing.color")
}

// ── the terminal side ────────────────────────────────────────────────────────
enum Row {
    Head(String),
    Set(&'static Spec),
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Key(&'static str), // a colour setting
    Stop(usize),       // one of `custom`'s colours
}

struct Picker {
    target: Target,
    was: String,       // the setting's value before (all of `custom` for a stop): esc puts it back
    sec: usize,        // 0 = the wallpaper's palette, 1 = the spectrum
    i: usize,          // place in that section
    code: Option<String>, // typing a #code
    colors_was: Option<String>, // `colors` before the picker switched it, so esc puts that back too
}

struct App<'a> {
    p: &'a Paths,
    rows: Vec<Row>,
    sel: usize, // index into rows, always a setting
    map: HashMap<String, String>,
    theme: Vec<(String, String)>, // (name, #hex) of every colour in theme.file
    theme_seen: (String, Option<SystemTime>),
    edit: Option<String>,
    stops: Option<usize>, // editing `custom`: the selected colour
    picker: Option<Picker>,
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

/// A centred box of at most w×h inside `r`.
fn centred(r: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(r.width), h.min(r.height));
    Rect { x: r.x + (r.width - w) / 2, y: r.y + (r.height - h) / 2, width: w, height: h }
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

    fn custom(&self) -> Vec<String> {
        self.get_key("custom").split_whitespace().map(String::from).collect()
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
            self.theme = fs::read_to_string(&file).map(|t| theme_palette(&t)).unwrap_or_default();
            self.theme_seen = seen;
        }
    }

    /// The wallpaper's palette with repeats dropped: each colour once, under the name the picked
    /// setting already uses if it's one of them, else its first name.
    fn wall(&self) -> Vec<(String, String)> {
        let mine = match self.picker.as_ref().map(|p| p.target) {
            Some(Target::Key(k)) => self.get_key(k),
            _ => self.get(self.selected()),
        };
        let mut out: Vec<(String, String)> = Vec::new();
        for (k, h) in &self.theme {
            match out.iter_mut().find(|(_, e)| e == h) {
                Some(e) if *k == mine => e.0 = k.clone(),
                Some(_) => {}
                None => out.push((k.clone(), h.clone())),
            }
        }
        out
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
        self.colour_of(&self.get_key("theme.from")).map(|h| term_colour(on_keys(&h))).unwrap_or(Color::Cyan)
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.msg = Some((text.into(), error, Instant::now()));
    }

    fn save(&mut self, key: &str, value: &str) -> bool {
        let value = value.trim();
        let Some(sp) = spec(key) else { return false };
        if let Err(e) = check(sp, value) {
            self.say(e, true);
            return false;
        }
        if let Err(e) = write_key(self.p, key, value) {
            self.say(format!("can't write {}: {e}", self.p.config), true);
            return false;
        }
        if !poke(self.p) {
            self.say("saved; the daemon isn't running (s starts it)", true);
        }
        self.refresh();
        true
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
            Check::Num(lo, hi) => {
                let st = step(sp.key);
                let n = v.parse::<f64>().unwrap_or(*lo);
                let n = ((n / st).round() + dir as f64) * st;
                Some(fmt_num(n.clamp(*lo, *hi), st))
            }
            _ if is_colour_key(sp.key) => {
                let mut o: Vec<String> = if sp.key == "typing.color" {
                    vec!["white".into(), "from".into(), "to".into()]
                } else {
                    Vec::new()
                };
                o.extend(self.wall().into_iter().map(|(k, _)| k));
                if !o.contains(&v) {
                    o.push(v.clone());
                }
                cycle(o)
            }
            _ => None,
        };
        match next {
            Some(n) if n != v => {
                self.save(sp.key, &n);
            }
            Some(_) => {}
            None => self.say("enter to change it", false),
        }
    }

    // ── the colour picker ──
    fn open_picker(&mut self, target: Target) {
        let cur = match target {
            Target::Key(k) => self.get_key(k),
            Target::Stop(j) => self.custom().get(j).cloned().unwrap_or_default(),
        };
        let wall = self.wall();
        let hex = self.colour_of(&cur);
        let (sec, i) = if let Some(i) = wall.iter().position(|(k, h)| *k == cur || Some(h) == hex.as_ref()) {
            (0, i)
        } else {
            match hex.as_deref().and_then(|h| led_hue(h, 1.0)) {
                Some((h, _)) => (1, (h * SPECTRUM as f64).round() as usize % SPECTRUM),
                None => (1, SPECTRUM),
            }
        };
        let was = match target {
            Target::Key(k) => self.get_key(k),
            Target::Stop(_) => self.get_key("custom"),
        };
        let sec = if wall.is_empty() { 1 } else { sec };
        let mut colors_was = None;
        // so the change shows on the board
        match target {
            Target::Key(k) if k.starts_with("theme.") && self.get_key("colors") != "theme" => {
                colors_was = Some(self.get_key("colors"));
                self.save("colors", "theme");
                self.say("colors switched to theme, so you see it (esc switches back)", false);
            }
            Target::Key("typing.color") if self.get_key("typing") == "off" => {
                self.say("typing is off: turn it on to see this colour", false)
            }
            _ => {}
        }
        self.picker = Some(Picker { target, was, sec, i, code: None, colors_was });
    }

    /// What the picker's cursor is on: (value to store, #hex, name in the palette).
    fn choice(&self) -> Option<(String, String, Option<String>)> {
        let pk = self.picker.as_ref()?;
        let by_name = matches!(pk.target, Target::Key(_)); // settings keep a palette name, so they follow the wallpaper
        if pk.sec == 0 {
            let (k, h) = self.wall().get(pk.i)?.clone();
            return Some((if by_name { k.clone() } else { h.clone() }, h, Some(k)));
        }
        if pk.i >= SPECTRUM {
            let v = if pk.target == Target::Key("typing.color") { "white" } else { "#ffffff" };
            return Some((v.into(), "#ffffff".into(), None));
        }
        let h = spectrum_hex(pk.i);
        Some((h.clone(), h, None))
    }

    fn apply(&mut self, value: &str) -> bool {
        let Some(pk) = &self.picker else { return false };
        match pk.target {
            Target::Key(k) => self.save(k, value),
            Target::Stop(j) => {
                let mut c = self.custom();
                if j < c.len() {
                    c[j] = value.to_string();
                }
                self.save("custom", &c.join(" "))
            }
        }
    }

    fn picker_key(&mut self, code: KeyCode) {
        let wall_n = self.wall().len();
        let Some(pk) = &mut self.picker else { return };
        if let Some(buf) = &mut pk.code {
            match code {
                KeyCode::Esc => pk.code = None,
                KeyCode::Backspace if buf.len() > 1 => {
                    buf.pop();
                }
                KeyCode::Char(c) if c.is_ascii_hexdigit() && buf.len() < 7 => buf.push(c.to_ascii_lowercase()),
                KeyCode::Enter => {
                    let v = buf.clone();
                    if is_hex(&v) {
                        if self.apply(&v) {
                            self.picker = None;
                        }
                    } else {
                        self.say("a code is # and six of 0-9 a-f, like #ff8800", true);
                    }
                }
                _ => {}
            }
            return;
        }
        let (sec, i) = (pk.sec, pk.i);
        let (sec, i) = match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let (t, was, colors) = (pk.target, pk.was.clone(), pk.colors_was.clone());
                match t {
                    Target::Key(k) => self.save(k, &was),
                    Target::Stop(_) => self.save("custom", &was),
                };
                if let Some(c) = colors {
                    self.save("colors", &c);
                }
                self.picker = None;
                return;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some((v, _, _)) = self.choice() {
                    if self.apply(&v) {
                        self.picker = None;
                    }
                }
                return;
            }
            KeyCode::Char('#') => {
                pk.code = Some("#".into());
                return;
            }
            KeyCode::Left | KeyCode::Char('h') if i > 0 => (sec, i - 1),
            KeyCode::Right | KeyCode::Char('l') => {
                let max = if sec == 0 { wall_n.saturating_sub(1) } else { SPECTRUM };
                (sec, (i + 1).min(max))
            }
            KeyCode::Up | KeyCode::Char('k') => match sec {
                0 if i >= WALL_ROW => (0, i - WALL_ROW),
                1 if wall_n > 0 => {
                    let last = (wall_n - 1) / WALL_ROW * WALL_ROW;
                    (0, (last + i * WALL_ROW / SPECTRUM).min(wall_n - 1))
                }
                _ => (sec, i),
            },
            KeyCode::Down | KeyCode::Char('j') => match sec {
                0 if i + WALL_ROW < wall_n => (0, i + WALL_ROW),
                0 => (1, (i % WALL_ROW) * SPECTRUM / WALL_ROW),
                _ => (sec, i),
            },
            _ => return,
        };
        if (sec, i) != (pk.sec, pk.i) {
            pk.sec = sec;
            pk.i = i;
            if let Some((v, _, _)) = self.choice() {
                self.apply(&v); // the board shows it as you go
            }
        }
    }

    // ── custom colours ──
    fn open_stops(&mut self) {
        if self.get_key("colors") != "custom" {
            self.save("colors", "custom");
            self.say("colors switched to custom, so you see them", false);
        }
        self.stops = Some(0);
    }

    fn stops_key(&mut self, code: KeyCode) {
        let Some(sel) = self.stops else { return };
        let mut c = self.custom();
        match code {
            KeyCode::Esc | KeyCode::Char('q') => self.stops = None,
            KeyCode::Left | KeyCode::Char('h') => self.stops = Some(sel.saturating_sub(1)),
            KeyCode::Right | KeyCode::Char('l') => self.stops = Some((sel + 1).min(c.len().saturating_sub(1))),
            KeyCode::Enter | KeyCode::Char(' ') => self.open_picker(Target::Stop(sel)),
            KeyCode::Char('a') | KeyCode::Char('+') if c.len() < 8 => {
                let copy = c.get(sel).cloned().unwrap_or_else(|| "#ffffff".into());
                c.insert(sel + 1, copy);
                if self.save("custom", &c.join(" ")) {
                    self.stops = Some(sel + 1);
                    self.open_picker(Target::Stop(sel + 1));
                    if let Some(pk) = &mut self.picker {
                        c.remove(sel + 1);
                        pk.was = c.join(" "); // esc drops the new colour again
                    }
                }
            }
            KeyCode::Char('x') | KeyCode::Char('-') | KeyCode::Delete if c.len() > 1 => {
                c.remove(sel);
                if self.save("custom", &c.join(" ")) {
                    self.stops = Some(sel.min(c.len() - 1));
                }
            }
            KeyCode::Char('x') | KeyCode::Char('-') | KeyCode::Delete => self.say("one colour has to stay", true),
            _ => {}
        }
    }

    // ── drawing ──
    fn value_spans(&self, sp: &Spec, on: bool) -> Vec<Span<'static>> {
        let v = self.get(sp);
        let accent = self.accent();
        let dim = Style::default().fg(Color::DarkGray);
        let cur = Style::default().fg(accent).add_modifier(Modifier::BOLD);
        let mut out = Vec::new();
        if is_colour_key(sp.key) {
            match self.colour_of(&v) {
                Some(h) => {
                    out.push(Span::styled("██ ", Style::default().fg(term_colour(on_keys(&h)))));
                    out.push(Span::styled(key_name(&h), cur));
                    let src = if is_hex(&v) {
                        String::new()
                    } else if v == "from" || v == "to" || v == "white" {
                        format!("  {v}")
                    } else {
                        format!("  wallpaper's {v}")
                    };
                    out.push(Span::styled(src, dim));
                }
                None => out.push(Span::styled(format!("{v} (not in the theme file)"), Style::default().fg(Color::Red))),
            }
            if on {
                out.push(Span::styled("   enter: pick", dim));
            }
            return out;
        }
        match &sp.check {
            Check::Words(w) | Check::Color(w) => {
                for o in w.iter() {
                    out.push(Span::styled(format!("{o} "), if *o == v { cur } else { dim }));
                    out.push(Span::raw(" "));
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
                let names: Vec<String> = v.split_whitespace().map(key_name).collect();
                for h in v.split_whitespace() {
                    out.push(Span::styled("██", Style::default().fg(term_colour(on_keys(h)))));
                    out.push(Span::raw(" "));
                }
                out.push(Span::styled(format!(" {}", names.join(" → ")), cur));
                if on {
                    out.push(Span::styled("   enter: edit", dim));
                }
            }
            Check::Any => out.push(Span::styled(v, cur)),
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

    fn draw_picker(&self, f: &mut ratatui::Frame) {
        let Some(pk) = &self.picker else { return };
        let accent = self.accent();
        let dim = Style::default().fg(Color::DarkGray);
        let mark = |on: bool| Span::styled(if on { "▔▔ " } else { "   " }, Style::default().fg(Color::White));
        let wall = self.wall();
        let mut lines = vec![Line::from(Span::styled(
            if wall.is_empty() { " No colours in the theme file".to_string() } else { " From your wallpaper".to_string() },
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))];
        for (r, chunk) in wall.chunks(WALL_ROW).enumerate() {
            let mut sw = vec![Span::raw(" ")];
            let mut mk = vec![Span::raw(" ")];
            for (j, (_, h)) in chunk.iter().enumerate() {
                let c = hex_colour(h).unwrap_or(Color::Reset);
                sw.push(Span::styled("██ ", Style::default().fg(c)));
                mk.push(mark(pk.sec == 0 && pk.i == r * WALL_ROW + j));
            }
            lines.push(Line::from(sw));
            lines.push(Line::from(mk));
        }
        lines.push(Line::from(Span::styled(" Any colour", Style::default().fg(accent).add_modifier(Modifier::BOLD))));
        let mut sw = vec![Span::raw(" ")];
        let mut mk = vec![Span::raw(" ")];
        for i in 0..=SPECTRUM {
            let (c, w) = if i < SPECTRUM {
                (term_colour(hsv_to_rgb(i as f64 / SPECTRUM as f64, 1.0, 1.0)), "██")
            } else {
                sw.push(Span::raw("  "));
                mk.push(Span::raw("  "));
                (term_colour(WARM_WHITE), "██")
            };
            sw.push(Span::styled(w, Style::default().fg(c)));
            let on = pk.sec == 1 && pk.i == i;
            mk.push(Span::styled(if on { "▔▔" } else { "  " }, Style::default().fg(Color::White)));
        }
        sw.push(Span::styled(" white", dim));
        lines.push(Line::from(sw));
        lines.push(Line::from(mk));
        // what's under the cursor
        if let Some(buf) = &pk.code {
            let ok = is_hex(buf);
            let mut l = vec![Span::raw(" Code: "), Span::styled(format!("{buf}▏"), Style::default().fg(accent))];
            if ok {
                l.push(Span::styled(format!("   {}  ", key_name(buf)), Style::default().fg(Color::White)));
                l.push(Span::styled("████", Style::default().fg(term_colour(on_keys(buf)))));
            }
            lines.push(Line::from(l));
        } else if let Some((_, h, name)) = self.choice() {
            let mut l = vec![
                Span::styled(" ▶ ", Style::default().fg(accent)),
                Span::styled(key_name(&h), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
            ];
            if let Some(n) = name {
                l.push(Span::styled(format!("  wallpaper's {n}"), dim));
            }
            l.push(Span::styled("   on the keys ", dim));
            l.push(Span::styled("████", Style::default().fg(term_colour(on_keys(&h)))));
            lines.push(Line::from(l));
        }
        lines.push(Line::from(""));
        let foot = if pk.code.is_some() {
            " type the code   enter use it   esc back"
        } else {
            " ←↑↓→ choose (the keyboard shows it as you go)   enter keep   # code   esc undo"
        };
        lines.push(Line::from(Span::styled(foot, dim)));
        let what = match pk.target {
            Target::Key(k) => format!(" {k} "),
            Target::Stop(j) => format!(" custom colour {} ", j + 1),
        };
        let h = lines.len() as u16 + 2;
        let area = centred(f.area(), 4 + (SPECTRUM as u16 + 1) * 2 + 8, h);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(accent))
                    .title(Span::styled(format!(" Pick a colour:{what}"), Style::default().fg(accent))),
            ),
            area,
        );
    }

    fn draw_stops(&self, f: &mut ratatui::Frame) {
        let Some(sel) = self.stops else { return };
        let accent = self.accent();
        let dim = Style::default().fg(Color::DarkGray);
        let c = self.custom();
        let mut top = vec![Span::raw(" ")];
        let mut bot = vec![Span::raw(" ")];
        let mut names = vec![Span::raw(" ")];
        for (j, h) in c.iter().enumerate() {
            let col = term_colour(on_keys(h));
            top.push(Span::styled("██████", Style::default().fg(col)));
            bot.push(Span::styled(if j == sel { "▔▔▔▔▔▔" } else { "      " }, Style::default().fg(Color::White)));
            top.push(Span::raw("  "));
            bot.push(Span::raw("  "));
            let mut n = key_name(h);
            n.truncate(7);
            names.push(Span::styled(format!("{n:<8}"), if j == sel { Style::default().fg(Color::White) } else { dim }));
        }
        // the gradient as the board blends it (hue the short way round)
        let hues: Vec<Hs> = c.iter().map(|h| led_hue(h, 1.0)).collect();
        let w = 60;
        let mut bar = vec![Span::raw(" ")];
        for x in 0..w {
            let t = x as f64 / (w - 1) as f64 * (hues.len().max(2) - 1) as f64;
            let (a, k) = ((t.floor() as usize).min(hues.len().saturating_sub(1)), t.fract());
            let hs = if hues.len() < 2 { hues.first().copied().flatten() } else { mix_hue(hues[a], hues[(a + 1).min(hues.len() - 1)], k) };
            let rgb = match hs {
                Some((h, s)) => hsv_to_rgb(h, s, 1.0),
                None => WARM_WHITE,
            };
            bar.push(Span::styled("▀", Style::default().fg(term_colour(rgb))));
        }
        let lines = vec![
            Line::from(""),
            Line::from(top.clone()),
            Line::from(top),
            Line::from(bot),
            Line::from(names),
            Line::from(""),
            Line::from(Span::styled(" across the board", dim)),
            Line::from(bar),
            Line::from(""),
            Line::from(Span::styled(" ←→ choose   enter change it   a add one   x remove   esc done", dim)),
        ];
        let area = centred(f.area(), 72, lines.len() as u16 + 2);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(accent))
                    .title(Span::styled(" Your colours ", Style::default().fg(accent))),
            ),
            area,
        );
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
            " ↑↓ move   ←→ change   enter pick / type   d default   m music on/off   q quit"
        };
        f.render_widget(
            Paragraph::new(vec![Line::from(""), Line::from(msg), Line::from(Span::styled(keys, dim))]),
            foot,
        );
        self.draw_stops(f);
        self.draw_picker(f);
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
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            return false;
        }
        if self.picker.is_some() {
            self.picker_key(code);
            return true;
        }
        if self.stops.is_some() {
            self.stops_key(code);
            return true;
        }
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
            KeyCode::Enter | KeyCode::Char('e') => {
                let sp = self.selected();
                match sp.key {
                    "custom" => self.open_stops(),
                    k if is_colour_key(k) => self.open_picker(Target::Key(sp.key)),
                    _ if matches!(sp.check, Check::Any) => self.edit = Some(self.get(sp)),
                    _ => self.nudge(1),
                }
            }
            KeyCode::Char('d') => {
                let sp = self.selected();
                if self.save(sp.key, sp.default) {
                    self.say(format!("{} back to {}", sp.key, sp.default), false);
                }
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
        stops: None,
        picker: None,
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
