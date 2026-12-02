//! crush80 - per-key lights for the Wobkey Crush80 (needs our direct-mode firmware).
//!
//! One daemon (systemd user unit crush80.service) is the only process that talks to the board and
//! renders every frame: pacing has to follow the link (cable ~60 fps, 2.4G dongle ~13 full frames/s).
//! It stands on its own: settings live in ~/.config/crush80/config (plain `key = value`, written with
//! comments on first run; `crush80 set` edits it, the daemon notices within a second), colours come
//! from any JSON theme file (pywal/wallust/matugen output; pywal's ~/.cache/wal/colors.json by
//! default), custom colours or a rainbow.
//!
//! Board protocol: VIA raw HID (usage page 0xFF60), 32-byte reports, strictly one at a time (the
//! dongle drops a report while its radio is busy). Direct mode = 07 7F ...: FD query (reply bytes
//! 4..11 = R G B 03 mask 109 92 gamma*10), FE <mask> (bit 0 keys 0-91, bit 1 side bars + logo
//! 92-108), <first> <n<=9> RGB... Direct state lives in the keyboard's RAM: a power cycle or KVM
//! switch brings the stock effect back, so the mask is checked every few seconds. The stock effect
//! underneath is kept on static + the main colour (saved to flash only when it changes), so a cold
//! boot already shows roughly the right colour. While running, the board's own lighting level is held
//! at 9 (RAM only) and brightness is done in the colour values; the user's level comes back on exit
//! and is what every flash save stores. Firmware and protocol: the rest of this repo.
//!
//! Typing effects and idle dimming read the keyboard's key presses (/dev/input), which needs
//! host/61-crush80-keys.rules; without it they stay off and `crush80 status` says so.

mod tui;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

const USAGE: &str = "crush80 - per-key lights for the Wobkey Crush80 (needs our direct-mode firmware)

  crush80 tui                  settings and a live picture of the board (also plain `crush80`)
  crush80 window               the same in a new terminal window ($TERMINAL, else ghostty)
  crush80 daemon               own the keyboard (systemd user unit crush80.service runs it)
  crush80 lights still|music|off
  crush80 toggle               music on/off (off goes to the still look)
  crush80 colors theme|custom|rainbow
  crush80 brightness 5-100     master brightness, in percent
  crush80 set <key> <value>    change any setting (crush80 config lists them)
  crush80 get <key>
  crush80 config               every setting: its value, what it takes
  crush80 wall                 re-read the theme file now (the daemon also notices on its own)
  crush80 status               what the daemon and the keyboard are doing

Settings: ~/.config/crush80/config (written with comments on first run; edit it by hand or with `set`).
Stop the daemon before flashing: systemctl --user stop crush80.
Needs host/60-crush80.rules in /etc/udev/rules.d (install.sh prints the command); typing effects and
idle dimming also need host/61-crush80-keys.rules. CRUSH80_INPUT swaps cava's [input] block (null-sink tests).";

const NLED: usize = 109;
const NKEYS: usize = 92;
const SIDE_L: std::ops::Range<usize> = 92..98;
const SIDE_R: std::ops::Range<usize> = 98..104;
const LOGO: std::ops::Range<usize> = 104..109;
const IDS: [&str; 2] = ["320F:5088", "320F:5055"]; // 2.4G dongle, cable
const VIA_RAW: [u8; 5] = [0x06, 0x60, 0xff, 0x09, 0x61]; // report descriptor of the VIA interface
const WAVE_S: f64 = 20.0; // seconds for a wave to drift once across the board, at speed 100
const BREATHE_S: f64 = 6.0; // one breath, at speed 100
const ANIM_FPS: f64 = 12.0; // plenty for a slow drift; spares the dongle's radio
const TYPING_FPS: f64 = 30.0;

static POKE: AtomicBool = AtomicBool::new(true);
static QUIT: AtomicBool = AtomicBool::new(false);
extern "C" fn on_usr1(_: libc::c_int) {
    POKE.store(true, Ordering::SeqCst);
}
extern "C" fn on_term(_: libc::c_int) {
    QUIT.store(true, Ordering::SeqCst);
}

struct Paths {
    home: String,
    config: String,
    pidfile: String,
    status: String,
    cava_conf: String,
    level: String, // the user's own lighting level, kept across restarts (we hold the board at 9)
}

fn paths() -> Paths {
    let home = std::env::var("HOME").unwrap_or_default();
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let state = std::env::var("XDG_STATE_HOME").unwrap_or_else(|_| format!("{home}/.local/state"));
    let conf = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    Paths {
        config: format!("{conf}/crush80/config"),
        pidfile: format!("{run}/crush80.pid"),
        status: format!("{run}/crush80.status"),
        cava_conf: format!("{run}/crush80-cava.conf"),
        level: format!("{state}/crush80-level"),
        home,
    }
}

// ── settings ─────────────────────────────────────────────────────────────────
enum Check {
    Words(&'static [&'static str]),
    Num(f64, f64),
    Color(&'static [&'static str]), // one of these words, or #rrggbb
    Colors,                         // one or more #rrggbb
    Any,
}

struct Spec {
    key: &'static str,
    default: &'static str,
    check: Check,
    help: &'static str,
    head: &'static str, // comment block written above this key in a fresh config
}

const SPECS: &[Spec] = &[
    Spec { key: "lights", default: "music", check: Check::Words(&["still", "music", "off"]),
        help: "still | music (plays whatever sound is on, still look when quiet) | off (the board's own effect)",
        head: "# crush80 settings. `crush80 set <key> <value>` edits this file, or edit it by hand:\n# the daemon picks changes up within a second. `crush80 config` lists every key." },
    Spec { key: "brightness", default: "100", check: Check::Num(5.0, 100.0), help: "master brightness, percent", head: "" },

    Spec { key: "colors", default: "theme", check: Check::Words(&["theme", "custom", "rainbow"]),
        help: "theme (colours from theme.file, so they follow your wallpaper) | custom | rainbow",
        head: "\n# ── colours ──" },
    Spec { key: "theme.file", default: "~/.cache/wal/colors.json", check: Check::Any,
        help: "a colour file: JSON (pywal, wallust, matugen) or `name = #hex` lines (kitty, hyprland, css, ...)", head: "" },
    Spec { key: "theme.from", default: "color4", check: Check::Any,
        help: "a key in theme.file (color4, primary, source_color, ...) or a #hex colour", head: "" },
    Spec { key: "theme.to", default: "color2", check: Check::Any, help: "where the gradient ends", head: "" },
    Spec { key: "theme.logo", default: "color3", check: Check::Any, help: "the logo's colour", head: "" },
    Spec { key: "custom", default: "#ff3c00 #ffc400", check: Check::Colors,
        help: "colors = custom: one colour = solid, more = gradient stops", head: "" },
    Spec { key: "saturation", default: "100", check: Check::Num(0.0, 100.0), help: "0 = white, 100 = full colour", head: "" },

    Spec { key: "still", default: "gradient", check: Check::Words(&["gradient", "solid", "wave", "breathe"]),
        help: "gradient | solid (the first colour) | wave (the gradient drifts across) | breathe (slow pulse)",
        head: "\n# ── the still look ──" },
    Spec { key: "direction", default: "horizontal", check: Check::Words(&["horizontal", "vertical", "diagonal", "center"]),
        help: "which way the gradient runs; center = from the middle out", head: "" },
    Spec { key: "speed", default: "100", check: Check::Num(10.0, 500.0), help: "wave / breathe speed, percent", head: "" },
    Spec { key: "sides", default: "on", check: Check::Words(&["on", "off"]), help: "the side light bars", head: "" },
    Spec { key: "logo", default: "on", check: Check::Words(&["on", "off"]), help: "the logo", head: "" },

    Spec { key: "music.style", default: "bars", check: Check::Words(&["bars", "columns", "pulse"]),
        help: "bars (rise from the space row) | columns (each column glows with its band) | pulse (the whole board beats)",
        head: "\n# ── music ──" },
    Spec { key: "music.layout", default: "center", check: Check::Words(&["center", "left"]),
        help: "center = bass in the middle, treble at both ends; left = bass on the left", head: "" },
    Spec { key: "music.colors", default: "rise", check: Check::Words(&["rise", "still"]),
        help: "rise = a bar changes colour as it climbs; still = bars take the still look's colours", head: "" },
    Spec { key: "music.peaks", default: "on", check: Check::Words(&["on", "off"]), help: "falling peak markers above the bars", head: "" },
    Spec { key: "music.glow", default: "15", check: Check::Num(0.0, 60.0), help: "unlit keys, percent (0 = dark)", head: "" },
    Spec { key: "music.reach", default: "4.5", check: Check::Num(1.0, 6.0),
        help: "how high (rows of 6) the tallest bars should keep reaching; sensitivity follows it", head: "" },
    Spec { key: "music.quiet", default: "3", check: Check::Num(0.5, 60.0), help: "seconds of silence before the still look comes back", head: "" },
    Spec { key: "music.source", default: "auto", check: Check::Any, help: "pipewire source for cava (auto = what's playing)", head: "" },

    Spec { key: "typing", default: "off", check: Check::Words(&["off", "glow", "ripple"]),
        help: "off | glow (a pressed key lights up and fades) | ripple (a ring spreads from it)",
        head: "\n# ── keys you press (need host/61-crush80-keys.rules) ──" },
    Spec { key: "typing.color", default: "white", check: Check::Color(&["white", "from", "to"]),
        help: "white | from / to (the gradient's ends) | a colour name from theme.file | #hex", head: "" },
    Spec { key: "typing.fade", default: "0.8", check: Check::Num(0.1, 5.0), help: "seconds", head: "" },
    Spec { key: "idle", default: "0", check: Check::Num(0.0, 240.0),
        help: "minutes without a key press before the lights fade out (not while music plays); 0 = never", head: "" },
];

fn spec(key: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.key == key)
}

fn is_hex(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// A theme colour's name (color4, primary, colors.dark.primary, ...).
fn is_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

fn check(sp: &Spec, v: &str) -> Result<(), String> {
    let ok = match &sp.check {
        Check::Words(w) => w.contains(&v),
        Check::Num(lo, hi) => v.parse::<f64>().is_ok_and(|n| n >= *lo && n <= *hi),
        Check::Color(w) => w.contains(&v) || is_hex(v) || is_name(v),
        Check::Colors => !v.is_empty() && v.split_whitespace().all(is_hex),
        Check::Any => !v.is_empty(),
    };
    ok.then_some(()).ok_or_else(|| format!("{} takes {}", sp.key, takes(sp)))
}

fn takes(sp: &Spec) -> String {
    match &sp.check {
        Check::Words(w) => w.join(" | "),
        Check::Num(lo, hi) => format!("{lo}-{hi}"),
        Check::Color(w) => format!("{} | a theme colour name | #rrggbb", w.join(" | ")),
        Check::Colors => "#rrggbb [#rrggbb ...]".into(),
        Check::Any => "text".into(),
    }
}

/// `key = value  # comment`: a comment starts at a line-leading # or at " #" + space (hex colours have no space).
fn split_line(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.starts_with('#') {
        return None;
    }
    let body = match t.find(" # ").or_else(|| t.strip_suffix(" #").map(|s| s.len())) {
        Some(i) => &t[..i],
        None => t,
    };
    let (k, v) = body.split_once('=')?;
    Some((k.trim(), v.trim()))
}

fn default_config() -> String {
    let mut out = String::new();
    for s in SPECS {
        if !s.head.is_empty() {
            out.push_str(s.head);
            out.push('\n');
        }
        let kv = format!("{} = {}", s.key, s.default);
        out.push_str(&format!("{kv:<36} # {}\n", s.help));
    }
    out
}

fn read_map(p: &Paths) -> HashMap<String, String> {
    let text = fs::read_to_string(&p.config).unwrap_or_default();
    text.lines().filter_map(split_line).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn ensure_config(p: &Paths) -> std::io::Result<()> {
    if fs::metadata(&p.config).is_err() {
        if let Some(d) = std::path::Path::new(&p.config).parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(&p.config, default_config())?;
    }
    Ok(())
}

/// Change one key in place, keeping the file's comments; a key that isn't there yet is appended.
fn write_key(p: &Paths, key: &str, value: &str) -> std::io::Result<()> {
    ensure_config(p)?;
    let text = fs::read_to_string(&p.config)?;
    let mut done = false;
    let mut out = String::new();
    for line in text.lines() {
        if !done && split_line(line).is_some_and(|(k, _)| k == key) {
            let comment = line.find(" # ").map(|i| line[i..].trim_start()).unwrap_or("");
            let kv = format!("{key} = {value}");
            if comment.is_empty() {
                out.push_str(&kv);
            } else {
                out.push_str(&format!("{kv:<36} {comment}"));
            }
            done = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !done {
        out.push_str(&format!("{key} = {value}\n"));
    }
    fs::write(&p.config, out)
}

#[derive(Clone, Copy, PartialEq)]
enum Lights {
    Still,
    Music,
    Off,
}

#[derive(Clone, Copy, PartialEq)]
enum Still {
    Gradient,
    Solid,
    Wave,
    Breathe,
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Bars,
    Columns,
    Pulse,
}

#[derive(Clone, Copy, PartialEq)]
enum Typing {
    Off,
    Glow,
    Ripple,
}

#[derive(Clone, PartialEq)]
struct Cfg {
    lights: Lights,
    level: f64, // master brightness 0..1
    colors: String,
    theme_file: String,
    theme_from: String,
    theme_to: String,
    theme_logo: String,
    custom: Vec<String>,
    saturation: f64,
    still: Still,
    direction: String,
    speed: f64,
    sides: bool,
    logo: bool,
    style: Style,
    layout_left: bool,
    rise: bool,
    peaks: bool,
    glow: f64,
    reach: f64,
    quiet: f64,
    source: String,
    typing: Typing,
    typing_color: String,
    typing_fade: f64,
    idle_s: f64,
    problems: Vec<String>,
}

fn read_cfg(p: &Paths) -> Cfg {
    let map = read_map(p);
    let mut problems = Vec::new();
    let get = |k: &str, problems: &mut Vec<String>| -> String {
        let sp = spec(k).expect("known key");
        match map.get(k) {
            Some(v) => match check(sp, v) {
                Ok(()) => v.clone(),
                Err(e) => {
                    problems.push(e);
                    sp.default.to_string()
                }
            },
            None => sp.default.to_string(),
        }
    };
    let mut g = |k: &str| get(k, &mut problems);
    let num = |s: String| s.parse::<f64>().unwrap_or(0.0);
    let on = |s: String| s == "on";
    let home = p.home.clone();
    let tilde = move |s: String| match s.strip_prefix("~/") {
        Some(r) => format!("{home}/{r}"),
        None => s,
    };
    let cfg = Cfg {
        lights: match g("lights").as_str() {
            "still" => Lights::Still,
            "off" => Lights::Off,
            _ => Lights::Music,
        },
        level: num(g("brightness")) / 100.0,
        colors: g("colors"),
        theme_file: tilde(g("theme.file")),
        theme_from: g("theme.from"),
        theme_to: g("theme.to"),
        theme_logo: g("theme.logo"),
        custom: g("custom").split_whitespace().map(String::from).collect(),
        saturation: num(g("saturation")) / 100.0,
        still: match g("still").as_str() {
            "solid" => Still::Solid,
            "wave" => Still::Wave,
            "breathe" => Still::Breathe,
            _ => Still::Gradient,
        },
        direction: g("direction"),
        speed: num(g("speed")) / 100.0,
        sides: on(g("sides")),
        logo: on(g("logo")),
        style: match g("music.style").as_str() {
            "columns" => Style::Columns,
            "pulse" => Style::Pulse,
            _ => Style::Bars,
        },
        layout_left: g("music.layout") == "left",
        rise: g("music.colors") == "rise",
        peaks: on(g("music.peaks")),
        glow: num(g("music.glow")) / 100.0,
        reach: num(g("music.reach")),
        quiet: num(g("music.quiet")),
        source: g("music.source"),
        typing: match g("typing").as_str() {
            "glow" => Typing::Glow,
            "ripple" => Typing::Ripple,
            _ => Typing::Off,
        },
        typing_color: g("typing.color"),
        typing_fade: num(g("typing.fade")),
        idle_s: num(g("idle")) * 60.0,
        problems: Vec::new(),
    };
    for k in map.keys() {
        if spec(k).is_none() {
            problems.push(format!("unknown setting {k}"));
        }
    }
    Cfg { problems, ..cfg }
}

fn mtime(path: &str) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

// ── where each LED sits ───────────────────────────────────────────────────────
// LEDs 0-91 run row by row, left to right (firmware matrix table, walked on the board 2026-11-29).
enum K {
    Key(f64, usize), // width in key units, LEDs under it
    At(f64),         // jump to an absolute x (the nav cluster)
}
const NAV: f64 = 15.25;
const BANDS: usize = 16;
const WIDTH: f64 = NAV + 3.0;
const NROWS: usize = 6;

/// Every key: left edge and width (key units), row, and its LEDs.
fn key_layout() -> Vec<(f64, f64, usize, std::ops::Range<usize>)> {
    use K::*;
    let one = |n: usize| (0..n).map(|_| Key(1.0, 1)).collect::<Vec<_>>();
    let mut rows: Vec<Vec<K>> = Vec::new();
    let mut r0 = vec![Key(1.0, 1), At(1.25)];
    r0.extend(one(4));
    r0.push(At(5.5));
    r0.extend(one(4));
    r0.push(At(9.75));
    r0.extend(one(4));
    r0.extend([At(14.0), Key(1.0, 1), At(NAV)]); // 13 = the key right of F12
    r0.extend(one(3));
    rows.push(r0);
    let mut r1 = one(13);
    r1.extend([Key(2.0, 1), At(NAV)]);
    r1.extend(one(3));
    rows.push(r1);
    let mut r2 = vec![Key(1.5, 1)];
    r2.extend(one(12));
    r2.extend([Key(1.5, 1), At(NAV)]);
    r2.extend(one(3));
    rows.push(r2);
    let mut r3 = vec![Key(1.75, 2)]; // Caps 51+52
    r3.extend(one(11));
    r3.push(Key(2.25, 2)); // Enter 64+65
    rows.push(r3);
    let mut r4 = vec![Key(2.25, 1)];
    r4.extend(one(10));
    r4.extend([Key(2.75, 1), At(NAV + 1.0), Key(1.0, 1)]);
    rows.push(r4);
    let mut r5 = vec![Key(1.25, 1), Key(1.25, 1), Key(1.25, 1), Key(6.25, 3)]; // space 82-84
    r5.extend((0..4).map(|_| Key(1.25, 1)));
    r5.push(At(NAV));
    r5.extend(one(3));
    rows.push(r5);

    let (mut out, mut led) = (Vec::new(), 0);
    for (r, keys) in rows.iter().enumerate() {
        let mut x = 0.0;
        for k in keys {
            match *k {
                At(a) => x = a,
                Key(w, n) => {
                    out.push((x, w, r, led..led + n));
                    led += n;
                    x += w;
                }
            }
        }
    }
    assert_eq!(led, NKEYS, "LED map");
    out
}

fn led_positions() -> Vec<(f64, usize)> {
    let mut out = Vec::new();
    for (x, w, r, leds) in key_layout() {
        let n = leds.len();
        for i in 0..n {
            out.push(((x + w * (i as f64 + 0.5) / n as f64) / WIDTH, r));
        }
    }
    out
}

/// Linux key code under each key LED (0 = none known), in LED order. Row 0 is the board's top row
/// (Esc, F1-F12, the key right of F12, PrtSc/ScrLk/Pause); two- and three-LED keys repeat.
#[rustfmt::skip]
const LED_KEYS: [u16; NKEYS] = [
    1, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, 0, 99, 70, 119,
    41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 110, 102, 104,
    15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 43, 111, 107, 109,
    58, 58, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 28, 28,
    42, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 103,
    29, 125, 56, 57, 57, 57, 100, 0, 126, 97, 105, 108, 106,
];
/// The top row sends media keys on the stock layer (VIA layout): code -> LED.
const MEDIA_KEYS: [(u16, usize); 8] = [(115, 1), (114, 2), (113, 3), (225, 5), (224, 6), (166, 10), (165, 11), (163, 12)];

/// Spectrum band for a key at x (0..1).
fn band_of(x: f64, left: bool) -> usize {
    let b = if left { x * BANDS as f64 } else { (x - 0.5).abs() * 2.0 * BANDS as f64 };
    (b as usize).min(BANDS - 1)
}

/// Where each LED sits along the gradient (0..1) for a direction. The side bars' LEDs are taken to
/// run top to bottom (inferred, not walked on the board).
fn led_t(pos: &[(f64, usize)], dir: &str) -> Vec<f64> {
    let diag = |x: f64, r: f64| (x * WIDTH + r) / (WIDTH + (NROWS - 1) as f64);
    let key = |x: f64, r: usize| -> f64 {
        let rf = r as f64;
        match dir {
            "vertical" => rf / (NROWS - 1) as f64,
            "diagonal" => diag(x, rf),
            "center" => (x - 0.5).abs() * 2.0,
            _ => x,
        }
    };
    let side = |right: bool, k: usize| -> f64 {
        let x = if right { 1.0 } else { 0.0 };
        match dir {
            "vertical" => k as f64 / 5.0,
            "diagonal" => diag(x, k as f64),
            "center" => 1.0,
            _ => x,
        }
    };
    let mut v: Vec<f64> = pos.iter().map(|&(x, r)| key(x, r)).collect();
    v.extend(SIDE_L.enumerate().map(|(k, _)| side(false, k)));
    v.extend(SIDE_R.enumerate().map(|(k, _)| side(true, k)));
    v.extend(LOGO.map(|_| 0.5));
    v
}

// ── colour ───────────────────────────────────────────────────────────────────
// Frames are worked out in linear light (the LEDs are PWM, the palette is sRGB). Firmware v3.2+ applies
// its own gamma 2.2 table (FD reply byte 11 = 22), so those boards get sRGB-encoded values back; older
// builds take linear light as is. No white balance: keys and logo read neutral by eye; the side bars
// look slightly blue through their diffuser, left as is.
type Hs = Option<(f64, f64)>; // (hue, sat); None = neutral white
type Rgb = [f64; 3];

fn hex_rgb(h: &str) -> Option<Rgb> {
    let h = h.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| v as f64 / 255.0);
    Some([c(0)?, c(2)?, c(4)?])
}

fn rgb_to_hsv([r, g, b]: Rgb) -> (f64, f64, f64) {
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    if mx == mn {
        return (0.0, 0.0, mx);
    }
    let d = mx - mn;
    let s = d / mx;
    let (rc, gc, bc) = ((mx - r) / d, (mx - g) / d, (mx - b) / d);
    let h = if r == mx {
        bc - gc
    } else if g == mx {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    ((h / 6.0).rem_euclid(1.0), s, mx)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> Rgb {
    if s == 0.0 {
        return [v, v, v];
    }
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (i as i64).rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// A hex colour -> the keys' (hue, sat): its hue at near-full saturation (themes' pale accents
/// would read as white on the LEDs), times the saturation setting.
fn led_hue(hex: &str, sat: f64) -> Hs {
    let (h, s, _) = rgb_to_hsv(hex_rgb(hex)?);
    if s < 0.12 || sat <= 0.0 {
        return None; // neutral colour: white, don't invent a hue
    }
    Some((h, (1.0 - (1.0 - s) * 0.35) * sat))
}

/// (hue, sat) -> linear RGB at perceptual level v (0..1).
fn lin(hs: Hs, v: f64) -> Rgb {
    let rgb = match hs {
        None => [1.0, 0.86, 0.72],
        Some((h, s)) => hsv_to_rgb(h, s, 1.0),
    };
    let k = v * v; // perceptual -> linear light
    rgb.map(|c| c.powf(2.2) * k)
}

fn mix_hue(a: Hs, b: Hs, t: f64) -> Hs {
    match (a, b) {
        (Some(a), Some(b)) => {
            let d = (b.0 - a.0 + 0.5).rem_euclid(1.0) - 0.5; // the short way round
            Some(((a.0 + d * t).rem_euclid(1.0), a.1 + (b.1 - a.1) * t))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

fn mix_rgb(a: Rgb, b: Rgb, t: f64) -> Rgb {
    [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * t)
}

#[derive(Clone, PartialEq)]
enum Pal {
    Stops(Vec<Hs>),
    Rainbow(f64), // saturation
}

/// The colours, worked out from the settings (and the theme file).
#[derive(Clone, PartialEq)]
struct Look {
    typing: Option<Hs>, // typing.color when it names a theme colour
    pal: Pal,
    logo: Hs,
    label: String,
    problem: Option<String>,
}

impl Look {
    fn at(&self, t: f64) -> Hs {
        match &self.pal {
            Pal::Rainbow(s) => Some((t.rem_euclid(1.0), *s)),
            Pal::Stops(v) if v.len() == 1 => v[0],
            Pal::Stops(v) => {
                let seg = t.clamp(0.0, 1.0) * (v.len() - 1) as f64;
                let i = (seg as usize).min(v.len() - 2);
                mix_hue(v[i], v[i + 1], seg - i as f64)
            }
        }
    }

    /// Colour at t for a drifting wave: rainbows wrap round, gradients go back and forth.
    fn wave(&self, t: f64) -> Hs {
        let u = t.rem_euclid(1.0);
        match self.pal {
            Pal::Rainbow(_) => self.at(u),
            _ => self.at(1.0 - (2.0 * u - 1.0).abs()),
        }
    }
}

/// A key's hex string from a theme file: a dotted path, else the first key of that name anywhere.
fn find_hex(v: &serde_json::Value, key: &str) -> Option<String> {
    if is_hex(key) {
        return Some(key.to_string());
    }
    let mut cur = v;
    let mut ok = true;
    for part in key.split('.') {
        match cur.get(part) {
            Some(n) => cur = n,
            None => {
                ok = false;
                break;
            }
        }
    }
    if ok {
        if let Some(s) = cur.as_str().filter(|s| hex_rgb(s).is_some()) {
            return Some(s.to_string());
        }
    }
    fn dfs(v: &serde_json::Value, key: &str) -> Option<String> {
        match v {
            serde_json::Value::Object(m) => {
                if let Some(s) = m.get(key).and_then(|x| x.as_str()).filter(|s| hex_rgb(s).is_some()) {
                    return Some(s.to_string());
                }
                m.values().find_map(|c| dfs(c, key))
            }
            serde_json::Value::Array(a) => a.iter().find_map(|c| dfs(c, key)),
            _ => None,
        }
    }
    dfs(v, key)
}

/// Every colour a theme file names, in file order: (name, #rrggbb). JSON (pywal, wallust, matugen, ...)
/// by key (a name used twice for different colours gets its dotted path); otherwise plain text, one
/// colour per line: `name = #hex`, `name: #hex;`, `$name = rgba(hexff)`, `@define-color name #hex`,
/// kitty's `name #hex`, and bare `#hex` lines (pywal's colors file) as color0, color1, ...
fn theme_palette(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        fn walk(v: &serde_json::Value, path: &str, root: &serde_json::Value, out: &mut Vec<(String, String)>) {
            let Some(m) = v.as_object() else { return };
            for (k, x) in m {
                let full = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match x.as_str().filter(|s| is_hex(s)) {
                    Some(h) => {
                        let h = h.to_lowercase();
                        let name = if find_hex(root, k).is_some_and(|f| f.to_lowercase() == h) { k.clone() } else { full };
                        if !out.iter().any(|(e, _)| *e == name) {
                            out.push((name, h));
                        }
                    }
                    None => walk(x, &full, root, out),
                }
            }
        }
        walk(&v, "", &v, &mut out);
        return out;
    }
    let hex_at = |b: &[u8], i: usize| -> bool { b.len() >= i + 6 && b[i..i + 6].iter().all(u8::is_ascii_hexdigit) };
    let mut bare = 0;
    for line in text.lines() {
        let t = line.trim();
        let b = t.as_bytes();
        // where the colour starts: #rrggbb, or rgb(rrggbb) / rgba(rrggbbaa)
        let found = (0..b.len()).find_map(|i| {
            if b[i] == b'#' && hex_at(b, i + 1) && !b.get(i + 7).is_some_and(|c| c.is_ascii_alphanumeric() && !c.is_ascii_hexdigit()) {
                Some((i, i + 1))
            } else if b[i..].starts_with(b"rgba(") && hex_at(b, i + 5) {
                Some((i, i + 5))
            } else if b[i..].starts_with(b"rgb(") && hex_at(b, i + 4) {
                Some((i, i + 4))
            } else {
                None
            }
        });
        let Some((at, hex)) = found else { continue };
        if t.starts_with("//") || (t.starts_with('#') && at != 0) {
            continue; // a comment
        }
        let name = t[..at]
            .trim_end_matches(|c: char| c.is_whitespace() || "=:\"'".contains(c))
            .rsplit(|c: char| c.is_whitespace() || "=:".contains(c))
            .next()
            .unwrap_or("")
            .trim_start_matches(['$', '@', '-', '*', '.'])
            .trim_matches(['"', '\''])
            .to_string();
        let name = if name.is_empty() || name == "define-color" {
            bare += 1;
            format!("color{}", bare - 1)
        } else {
            name
        };
        if !out.iter().any(|(e, _)| *e == name) {
            out.push((name, format!("#{}", t[hex..hex + 6].to_lowercase())));
        }
    }
    out
}

/// A colour setting's #hex: itself if it's one, else its name looked up in the theme file's text.
fn theme_hex(text: &str, key: &str) -> Option<String> {
    if is_hex(key) {
        return Some(key.to_string());
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        return find_hex(&v, key);
    }
    theme_palette(text).into_iter().find(|(k, _)| k == key).map(|(_, h)| h)
}

fn look(c: &Cfg) -> Look {
    let text = fs::read_to_string(&c.theme_file).ok();
    let typing = match c.typing_color.as_str() {
        "white" | "from" | "to" => None,
        k => Some(text.as_deref().and_then(|t| theme_hex(t, k)).and_then(|h| led_hue(&h, 1.0))),
    };
    Look { typing, ..look_colours(c, text.as_deref()) }
}

fn look_colours(c: &Cfg, text: Option<&str>) -> Look {
    let sat = c.saturation;
    match c.colors.as_str() {
        "rainbow" => Look { typing: None, pal: Pal::Rainbow(sat), logo: Some((0.5, sat)), label: "rainbow".into(), problem: None },
        "custom" => {
            let stops: Vec<Hs> = c.custom.iter().map(|h| led_hue(h, sat)).collect();
            Look {
                typing: None,
                logo: *stops.last().unwrap_or(&None),
                pal: Pal::Stops(stops),
                label: format!("custom {}", c.custom.join(" ")),
                problem: None,
            }
        }
        _ => {
            let fallback = |why: String| Look {
                typing: None,
                pal: Pal::Stops(vec![Some((0.03, sat)), Some((0.12, 0.9 * sat))]),
                logo: Some((0.03, sat)),
                label: "theme (fallback orange)".into(),
                problem: Some(why),
            };
            let Some(text) = text else {
                return fallback(format!("can't read {}", c.theme_file));
            };
            let Some(from) = theme_hex(text, &c.theme_from) else {
                return fallback(format!("no colour {} in {}", c.theme_from, c.theme_file));
            };
            let to = theme_hex(text, &c.theme_to).unwrap_or_else(|| from.clone());
            let logo = theme_hex(text, &c.theme_logo).unwrap_or_else(|| from.clone());
            Look {
                typing: None,
                pal: Pal::Stops(vec![led_hue(&from, sat), led_hue(&to, sat)]),
                logo: led_hue(&logo, sat),
                label: format!("theme {from} → {to}"),
                problem: None,
            }
        }
    }
}

/// The still frame at time `secs` (per LED, linear light) and the hues it used.
fn still_frame(c: &Cfg, l: &Look, t: &[f64], secs: f64) -> (Vec<Hs>, Vec<Rgb>) {
    let phase = secs * c.speed / WAVE_S;
    let breath = 0.5 - 0.5 * (secs * c.speed / BREATHE_S * std::f64::consts::TAU).cos();
    let v = if c.still == Still::Breathe { 0.2 + 0.8 * breath } else { 1.0 };
    let hues: Vec<Hs> = (0..NLED)
        .map(|i| {
            if LOGO.contains(&i) {
                return l.logo;
            }
            match c.still {
                Still::Solid => l.at(0.0),
                Still::Wave => l.wave(t[i] - phase),
                _ => l.at(t[i]),
            }
        })
        .collect();
    let rgb = hues
        .iter()
        .enumerate()
        .map(|(i, &h)| {
            let off = (!c.sides && i >= NKEYS && !LOGO.contains(&i)) || (!c.logo && LOGO.contains(&i));
            if off {
                [0.0; 3]
            } else {
                lin(h, v)
            }
        })
        .collect();
    (hues, rgb)
}

// Link pacing. Over the 2.4G dongle a report takes ~8-10 ms in a good USB port and ~25 ms in a bad one
// (both measured 2026-11-29); the dongle drops reports sent before the last one's reply, so the host
// can't send faster than the echoes come back.
const STOCK_HOLD: Duration = Duration::from_secs(10);
const FRAME_MS: f64 = 60.0; // a slow link sends only as many reports per frame as fit in this
const MIN_STEP: u32 = 4;
const PAL_SNAP: u32 = 8; // palette entries closer than this to the board's stay as they are // a chunk whose LEDs all moved less than this (0-255) isn't worth a report

const BRI_TAB: [u32; 10] = [0, 21, 42, 63, 84, 105, 126, 147, 168, 192]; // firmware: out = gamma[v] * BRI_TAB[level] >> 8

/// Smallest value the board still shows (one output step) at this lighting level, as linear light.
fn min_visible(bright: u8) -> f64 {
    let t = BRI_TAB[bright.min(9) as usize];
    for e in 1..=255u32 {
        let g = (255.0 * (e as f64 / 255.0).powf(2.2)).round() as u32;
        if (g * t) >> 8 >= 1 {
            return (e as f64 / 255.0).powf(2.2);
        }
    }
    1.0
}

/// Linear light -> bytes for the board. Dim colours keep their hue: a channel that matters to the
/// colour (>= 3 % of its strongest channel) is held at the smallest step the board can show, or a
/// dim orange (mostly red, a little green) would round down to pure red.
// ── palette frames (firmware v3.3, over the dongle) ──────────────────────────────────────────────
// The dongle carries one 32-byte report per radio round trip, so a frame costs what its reports cost.
// v3.3 takes a 16-colour palette (07 7F FC <first> <n> RGB.., 9 entries a report) and 4-bit indices
// (07 7F FB <first> <28 B>, 56 LEDs a report): a whole frame in 2 reports plus changed entries,
// against 13. An LED takes the palette colour as it is when its FB report arrives.

fn dist(a: [u8; 3], b: [u8; 3]) -> u32 {
    (0..3).map(|i| a[i].abs_diff(b[i]) as u32).max().unwrap()
}

fn nearest(pal: &[[u8; 3]], p: [u8; 3]) -> usize {
    let d2 = |q: [u8; 3]| (0..3).map(|i| (p[i] as i32 - q[i] as i32).pow(2)).sum::<i32>();
    (0..pal.len()).min_by_key(|&k| d2(pal[k])).unwrap()
}

/// Fit `pal` (16 entries, refined from last frame's so entries stay put) to the frame by k-means;
/// returns each LED's index.
fn fit_palette(pal: &mut Vec<[u8; 3]>, px: &[[u8; 3]]) -> Vec<usize> {
    if pal.len() != 16 {
        pal.clear();
        pal.push(px[0]); // farthest-point start
        while pal.len() < 16 {
            let far = *px.iter().max_by_key(|&&p| pal.iter().map(|&q| dist(p, q)).min().unwrap()).unwrap();
            pal.push(far);
        }
    }
    for _ in 0..4 {
        let mut sum = [[0u32; 4]; 16];
        for &p in px {
            let k = nearest(pal, p);
            for c in 0..3 {
                sum[k][c] += p[c] as u32;
            }
            sum[k][3] += 1;
        }
        for k in 0..16 {
            let n = sum[k][3];
            pal[k] = if n > 0 {
                [0, 1, 2].map(|c| ((sum[k][c] + n / 2) / n) as u8)
            } else {
                // unused entry: move it to the worst-served LED
                *px.iter().max_by_key(|&&p| dist(p, pal[nearest(pal, p)])).unwrap()
            };
        }
    }
    px.iter().map(|&p| nearest(pal, p)).collect()
}

fn to_bytes(frame: &[Rgb], fw_gamma: bool, bright: u8, level: f64) -> Vec<u8> {
    let lo = if fw_gamma { min_visible(bright) } else { 0.0 };
    let k = level * level; // perceptual master level -> linear light
    let mut out = Vec::with_capacity(NLED * 3);
    for px in frame {
        let px = px.map(|c| c * k);
        let mx = px.iter().cloned().fold(0.0, f64::max);
        for &c in &px {
            let c = if mx > lo && c >= mx * 0.03 { c.max(lo) } else { c };
            let c = if fw_gamma { c.max(0.0).powf(1.0 / 2.2) } else { c };
            out.push((255.0 * c).round().clamp(0.0, 255.0) as u8);
        }
    }
    out
}

// ── the keyboard ─────────────────────────────────────────────────────────────
/// Every Crush80 VIA interface, the cable first. With both plugged in only the one the keyboard is
/// switched to answers (the dongle stays silent while the keyboard is on the cable), so the caller
/// tries them in turn.
fn nodes() -> Vec<String> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/class/hidraw") else { return Vec::new() };
    for e in dir.flatten() {
        let d = e.path();
        let Ok(dev) = fs::canonicalize(d.join("device")) else { continue };
        let devs = dev.to_string_lossy().to_uppercase();
        let Some(rank) = IDS.iter().position(|i| devs.contains(i)) else { continue };
        if fs::read(d.join("device/report_descriptor")).is_ok_and(|desc| desc.starts_with(&VIA_RAW)) {
            out.push((rank, format!("/dev/{}", e.file_name().to_string_lossy())));
        }
    }
    out.sort();
    out.into_iter().map(|(_, n)| n).collect()
}

/// Why a frame stopped short.
#[derive(Debug)]
enum Gone {
    Board(String), // keyboard unplugged, KVM switched away, or not answering
    Cava,          // cava exited: start it again
}
impl From<std::io::Error> for Gone {
    fn from(e: std::io::Error) -> Self {
        Gone::Board(e.to_string())
    }
}

/// Wait up to `ms` for `fd` to be readable. A signal (SIGUSR1 from `crush80 set`) doesn't cut the
/// wait short: taken as "no reply", it used to drop the board on every settings change.
fn poll_in(fd: i32, ms: i32) -> bool {
    let end = Instant::now() + Duration::from_millis(ms.max(0) as u64);
    loop {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut p, 1, left) };
        if r > 0 {
            return p.revents & libc::POLLIN != 0;
        }
        if r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

/// Wait up to `ms` for any of `fds` (just sleeps when there are none).
fn poll_any(fds: &[i32], ms: i32) -> bool {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, ms) > 0 }
}

struct Board {
    f: File,
    cable: bool, // the cable takes a whole frame of reports before the echoes; the dongle only one at a time
    palette: bool,               // firmware v3.3+: palette frames (used over the dongle; the cable keeps exact colours)
    pal_fit: Vec<[u8; 3]>,       // the palette being fitted, frame to frame
    pal_board: Option<Vec<[u8; 3]>>, // the palette on the board; None = unknown (power-on junk, or a send failed)
    done: Option<Vec<u8>>,       // palette path: the frame last sent in full (the board shows its 16-colour version)
    last: Option<Vec<u8>>, // bytes last sent, per LED
    direct: bool,
    mask: u8,
    gamma: bool,     // v3.2+: the firmware does gamma itself
    bright: u8,      // the board's lighting level 0-9 (scales everything we send); pinned at 9 while we run
    user_level: u8,  // the level it had before, put back on exit and around flash saves
    stock_due: bool, // stock effect's colour to check against the main colour
    sent: u32,       // reports sent and time spent on them, for status
    spent: Duration,
    report_ms: f64, // running average of one report's round trip: ~2 ms on the cable, ~25 ms over the 2.4G dongle
}

impl Board {
    /// `known`: the user's level if we already know it. A board reading 9 is most likely still held
    /// there by us (a reconnect, or a restart after a crash), so 9 only counts as the user's own
    /// level when nothing else is known.
    fn open(path: &str, known: Option<u8>) -> Result<Board, Gone> {
        let f = OpenOptions::new().read(true).write(true).open(path)?;
        let name = path.trim_start_matches("/dev/");
        let cable = fs::canonicalize(format!("/sys/class/hidraw/{name}/device"))
            .is_ok_and(|d| d.to_string_lossy().to_uppercase().contains(IDS[1]));
        let mut b = Board {
            f,
            cable,
            palette: false,
            pal_fit: Vec::new(),
            pal_board: None,
            done: None,
            last: None,
            direct: false,
            mask: 0,
            gamma: false,
            bright: 9,
            user_level: 9,
            stock_due: true,
            sent: 0,
            spent: Duration::ZERO,
            report_ms: 2.0,
        };
        let r = b.raw(&[0x07, 0x7F, 0xFD])?;
        b.direct = &r[4..8] == b"RGB\x03";
        if b.direct {
            b.mask = r[8];
            b.gamma = r[11] != 0;
            b.palette = r[12] & 1 != 0; // v3.2 echoes our 0
            let now = b.x(&[0x08, 3, 1])?[3];
            b.user_level = if now == 9 { known.unwrap_or(9) } else { now };
            b.pin_level()?;
        }
        Ok(b)
    }

    /// One report and its reply (timed, for the status line and the slow-link budget).
    fn raw(&mut self, p: &[u8]) -> Result<[u8; 32], Gone> {
        self.raw_wait(p, 500)
    }

    fn raw_wait(&mut self, p: &[u8], ms: i32) -> Result<[u8; 32], Gone> {
        let at = Instant::now();
        let mut buf = [0u8; 33]; // report id 0 + 32 bytes
        buf[1..1 + p.len()].copy_from_slice(p);
        self.f.write_all(&buf)?;
        if !poll_in(self.f.as_raw_fd(), ms) {
            return Err(Gone::Board("no reply".into()));
        }
        let mut r = [0u8; 32];
        if self.f.read(&mut r)? == 0 {
            return Err(Gone::Board("closed".into()));
        }
        let el = at.elapsed();
        self.sent += 1;
        self.spent += el;
        self.report_ms += (el.as_secs_f64() * 1000.0 - self.report_ms) * 0.1;
        Ok(r)
    }

    fn x(&mut self, p: &[u8]) -> Result<[u8; 32], Gone> {
        let r = self.raw(p)?;
        if p[0] == 0x07 && p[1] == 0x7F && r[..3] != p[..3] {
            return Err(Gone::Board(format!("bad reply {:02x?}", &r[..6])));
        }
        Ok(r)
    }

    /// Full range for the viz: level 9 (RAM only). Brightness is done in the colour values instead.
    fn pin_level(&mut self) -> Result<(), Gone> {
        let now = self.x(&[0x08, 3, 1])?[3];
        if now != 9 {
            if now != self.user_level && self.bright == 9 {
                self.user_level = now; // a power cycle brought back the saved level
            }
            self.x(&[0x07, 3, 1, 9])?;
        }
        self.bright = 9;
        Ok(())
    }

    fn query_mask(&mut self) -> Result<u8, Gone> {
        Ok(self.x(&[0x07, 0x7F, 0xFD])?[8])
    }

    fn set_mask(&mut self, m: u8) -> Result<(), Gone> {
        self.x(&[0x07, 0x7F, 0xFE, m])?;
        self.mask = m;
        Ok(())
    }

    /// Which 9-LED chunks to send, in order: those that changed, the keys first (biggest change
    /// first), then the side bars and logo. On a slow link only as many as fit in FRAME_MS;
    /// the rest keep their old colours and move up next time. Changes too small to see aren't sent.
    /// After a (re)connect everything goes.
    fn pick(&self, data: &[u8]) -> Vec<(usize, usize)> {
        let Some(last) = self.last.as_ref() else {
            return (0..NLED).step_by(9).map(|f| (f, 9.min(NLED - f))).collect();
        };
        // per chunk: how much its key LEDs and its edge LEDs (side bars + logo) changed
        let change = |from: usize, to: usize| -> (u32, u32) {
            let r = from * 3..to.max(from) * 3;
            data[r.clone()].iter().zip(&last[r]).fold((0, 0), |(s, m), (&a, &b)| {
                let d = a.abs_diff(b) as u32;
                (s + d, m.max(d))
            })
        };
        let (mut keys, mut edges) = (Vec::new(), Vec::new());
        for first in (0..NLED).step_by(9) {
            let n = 9.min(NLED - first);
            let (ks, km) = change(first, (first + n).min(NKEYS));
            let (es, em) = change(first.max(NKEYS), first + n);
            // anything going fully dark always goes, however small the step
            let dark = data[first * 3..(first + n) * 3].iter().all(|&c| c == 0)
                && last[first * 3..(first + n) * 3].iter().any(|&c| c != 0);
            if km >= MIN_STEP || (dark && first < NKEYS) {
                keys.push((ks + es, first, n));
            } else if em >= MIN_STEP || dark {
                edges.push((es, first, n));
            }
        }
        keys.sort_by_key(|c| std::cmp::Reverse(c.0));
        edges.sort_by_key(|c| std::cmp::Reverse(c.0));
        keys.extend(edges); // the edges right after the keys: they only wait when a frame doesn't fit
        keys.truncate(((FRAME_MS / self.report_ms) as usize).max(2));
        keys.into_iter().map(|(_, f, n)| (f, n)).collect()
    }

    /// Send a frame: the chunks `pick` chooses. Over the dongle each waits for its echo (it drops a
    /// report sent while it's busy); on the cable they all go out first and the echoes are checked
    /// after (measured 2026-12-02: 13 in flight, 15 ms a frame against 27, none lost in 2600).
    fn frame(&mut self, data: &[u8]) -> Result<(), Gone> {
        if self.palette && !self.cable {
            return self.frame_palette(data);
        }
        let todo = self.pick(data);
        let mut last = self.last.take().unwrap_or_else(|| vec![0; NLED * 3]);
        if self.cable {
            let at = Instant::now();
            let packets: Vec<[u8; 33]> = todo
                .iter()
                .map(|&(first, n)| {
                    let mut buf = [0u8; 33]; // report id 0 + 32 bytes
                    buf[1..5].copy_from_slice(&[0x07, 0x7F, first as u8, n as u8]);
                    buf[5..5 + n * 3].copy_from_slice(&data[first * 3..(first + n) * 3]);
                    buf
                })
                .collect();
            for buf in &packets {
                self.f.write_all(buf)?;
            }
            for buf in &packets {
                if !poll_in(self.f.as_raw_fd(), 500) {
                    return Err(Gone::Board("no reply".into()));
                }
                let mut r = [0u8; 32];
                if self.f.read(&mut r)? == 0 {
                    return Err(Gone::Board("closed".into()));
                }
                if r[..4] != buf[1..5] {
                    return Err(Gone::Board(format!("bad reply {:02x?}", &r[..6])));
                }
            }
            for &(first, n) in &todo {
                let r = first * 3..(first + n) * 3;
                last[r.clone()].copy_from_slice(&data[r]);
            }
            if !todo.is_empty() {
                let el = at.elapsed();
                self.sent += todo.len() as u32;
                self.spent += el;
                let each = el.as_secs_f64() * 1000.0 / todo.len() as f64;
                self.report_ms += (each - self.report_ms) * 0.1;
            }
            self.last = Some(last);
            return Ok(());
        }
        for (first, n) in todo {
            let r = first * 3..(first + n) * 3;
            let mut p = vec![0x07, 0x7F, first as u8, n as u8];
            p.extend_from_slice(&data[r.clone()]);
            self.x(&p)?; // on error `last` stays None: everything goes again after the reconnect
            last[r.clone()].copy_from_slice(&data[r]);
        }
        self.last = Some(last);
        Ok(())
    }

    /// Is this frame on the board already (all of it, or its 16-colour version)?
    fn up_to_date(&self, data: &[u8]) -> bool {
        match self.palette && !self.cable {
            true => self.last.is_some() && self.done.as_deref() == Some(data),
            false => self.last.as_deref() == Some(data),
        }
    }

    /// A frame as 16 colours (firmware v3.3, over the dongle): the palette entries the changed LEDs
    /// need, then FB reports (56 LEDs each, each starting at the next LED with a visible change).
    /// After a (re)connect or a failed send everything goes, both palette reports first (the board's
    /// palette starts as junk).
    fn frame_palette(&mut self, data: &[u8]) -> Result<(), Gone> {
        let px: Vec<[u8; 3]> = data.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
        let mut idx = fit_palette(&mut self.pal_fit, &px);
        // an entry that only crept (well under the palette's own error) keeps the board's value: no report
        if let Some(board) = self.pal_board.as_ref() {
            let mut snapped = false;
            for k in 0..16 {
                if self.pal_fit[k] != board[k] && dist(self.pal_fit[k], board[k]) < PAL_SNAP {
                    self.pal_fit[k] = board[k];
                    snapped = true;
                }
            }
            if snapped {
                idx = px.iter().map(|&p| nearest(&self.pal_fit, p)).collect();
            }
        }
        let fresh = self.last.is_none() || self.pal_board.is_none();
        let mut last = self.last.take().unwrap_or_else(|| vec![0; NLED * 3]);
        let mut board = self.pal_board.take().unwrap_or_else(|| vec![[0u8; 3]; 16]);
        let on = |i: usize| [last[3 * i], last[3 * i + 1], last[3 * i + 2]];
        let moved: Vec<bool> = (0..NLED).map(|i| fresh || dist(self.pal_fit[idx[i]], on(i)) >= MIN_STEP).collect();
        let mut ranges = Vec::new();
        let mut i = 0;
        while i < NLED {
            if moved[i] {
                ranges.push(i.min(NLED - 56)); // a window that would run off the end slides back: same cost
                i = ranges[ranges.len() - 1] + 56;
            } else {
                i += 1;
            }
        }
        let mut used = [false; 16];
        for &f in &ranges {
            for i in f..(f + 56).min(NLED) {
                used[idx[i]] = true;
            }
        }
        // on any error below, last and pal_board stay None: everything goes again
        for (first, n) in [(0usize, 9usize), (9, 7)] {
            if fresh || (first..first + n).any(|k| used[k] && board[k] != self.pal_fit[k]) {
                let mut p = vec![0x07, 0x7F, 0xFC, first as u8, n as u8];
                for k in first..first + n {
                    p.extend_from_slice(&self.pal_fit[k]);
                }
                self.x(&p)?;
                board[first..first + n].copy_from_slice(&self.pal_fit[first..first + n]);
            }
        }
        for &f in &ranges {
            let mut p = vec![0x07, 0x7F, 0xFB, f as u8];
            for j in 0..28 {
                let at = |i: usize| if i < NLED { idx[i] as u8 } else { 0 };
                p.push(at(f + 2 * j) | at(f + 2 * j + 1) << 4);
            }
            self.x(&p)?;
            for i in f..(f + 56).min(NLED) {
                last[3 * i..3 * i + 3].copy_from_slice(&board[idx[i]]);
            }
        }
        self.last = Some(last);
        self.pal_board = Some(board);
        self.done = Some(data.to_vec());
        Ok(())
    }

    /// Keep the stock effect on static + the main colour, saved only when it changes (flash; the daemon
    /// waits until a new colour has held for STOCK_HOLD, so flicking through colours doesn't write
    /// flash, and stall the link, on every step).
    fn stock_colour(&mut self, main: Hs) -> Result<(), Gone> {
        let (hue, sat) = match main {
            None => (0u8, 0u8),
            // the stock hue table's last entry (255) is black, not a hue: a red that lands there takes 254, pure red
            Some((h, s)) => (((h * 255.0 - 2.0).round() as i64).rem_euclid(256).min(254) as u8, (s * 255.0).round() as u8),
        };
        let e = self.x(&[0x08, 3, 2])?[3];
        let c = self.x(&[0x08, 3, 4])?;
        if (e, c[3], c[4]) != (6, hue, sat) {
            self.x(&[0x07, 3, 2, 6])?;
            self.x(&[0x07, 3, 4, hue, sat])?;
            // the save stores the whole lighting state: keep the user's own level in it, not our 9
            self.x(&[0x07, 3, 1, self.user_level])?;
            self.raw_wait(&[0x09, 3], 3000)?; // a flash write: the reply can take a while
            self.x(&[0x07, 3, 1, 9])?;
        }
        Ok(())
    }
}

// ── keys you press ───────────────────────────────────────────────────────────
/// Key presses from the keyboard's own input devices (/dev/input/event*, read-only, non-blocking).
struct Keys {
    devs: Vec<File>,
    next_scan: Instant,
    problem: Option<String>,
    leds: HashMap<u16, Vec<usize>>, // key code -> its LEDs
    heat: [f64; NKEYS],             // glow per key LED, 0..1
    ripples: Vec<(f64, f64, Instant)>, // centre (x in key units, row), when
    last_press: Instant,
    t: Instant,
}

// Slow and wide enough for the 2.4G dongle, which gets about two reports (18 LEDs) out per frame:
// a thin, fast ring reached the board in torn pieces. The front is a soft edge with a longer tail
// behind it, so each frame differs a little from the last.
const RIPPLE_SPEED: f64 = 7.0; // key units per second
const RIPPLE_WIDTH: f64 = 1.6; // the front's half-width, key units
const RIPPLE_TAIL: f64 = 2.2; // the glow behind the front, times the width

impl Keys {
    fn new() -> Keys {
        let mut leds: HashMap<u16, Vec<usize>> = HashMap::new();
        for (i, &c) in LED_KEYS.iter().enumerate() {
            if c != 0 {
                leds.entry(c).or_default().push(i);
            }
        }
        for (c, i) in MEDIA_KEYS {
            leds.entry(c).or_default().push(i);
        }
        let now = Instant::now();
        Keys {
            devs: Vec::new(),
            next_scan: now,
            problem: None,
            leds,
            heat: [0.0; NKEYS],
            ripples: Vec::new(),
            last_press: now,
            t: now,
        }
    }

    fn fds(&self) -> Vec<i32> {
        self.devs.iter().map(|f| f.as_raw_fd()).collect()
    }

    fn close(&mut self) {
        self.devs.clear();
        self.problem = None;
    }

    fn scan(&mut self) {
        self.next_scan = Instant::now() + Duration::from_secs(5);
        let Ok(dir) = fs::read_dir("/sys/class/input") else { return };
        let mut denied = false;
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with("event") {
                continue;
            }
            let Ok(dev) = fs::canonicalize(e.path().join("device")) else { continue };
            let devs = dev.to_string_lossy().to_uppercase();
            if !IDS.iter().any(|i| devs.contains(i)) {
                continue;
            }
            match OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/dev/input/{name}")) {
                Ok(f) => self.devs.push(f),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => denied = true,
                Err(_) => {}
            }
        }
        self.problem = match (self.devs.is_empty(), denied) {
            (true, true) => Some("key presses: no access (install host/61-crush80-keys.rules)".into()),
            (true, false) => Some("key presses: keyboard input not found".into()),
            _ => None,
        };
    }

    /// Read what's waiting; true if a key went down.
    fn poll(&mut self, pos: &[(f64, usize)]) -> bool {
        if self.devs.is_empty() && Instant::now() >= self.next_scan {
            self.scan();
        }
        let mut pressed = false;
        let mut dead = Vec::new();
        let mut buf = [0u8; 24 * 64];
        for (di, f) in self.devs.iter_mut().enumerate() {
            loop {
                match f.read(&mut buf) {
                    Ok(0) => {
                        dead.push(di);
                        break;
                    }
                    Ok(n) => {
                        for ev in buf[..n].chunks_exact(24) {
                            let ty = u16::from_ne_bytes([ev[16], ev[17]]);
                            let code = u16::from_ne_bytes([ev[18], ev[19]]);
                            let val = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                            if ty == 1 && val == 1 {
                                pressed = true;
                                self.last_press = Instant::now();
                                if let Some(ls) = self.leds.get(&code) {
                                    let (mut x, mut r) = (0.0, 0.0);
                                    for &i in ls {
                                        self.heat[i] = 1.0;
                                        x += pos[i].0 * WIDTH;
                                        r += pos[i].1 as f64;
                                    }
                                    let n = ls.len() as f64;
                                    self.ripples.push((x / n, r / n, Instant::now()));
                                }
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        dead.push(di);
                        break;
                    }
                }
            }
        }
        for di in dead.into_iter().rev() {
            self.devs.remove(di);
        }
        pressed
    }

    /// Fade the glow; true while anything still shows.
    fn step(&mut self, fade: f64) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.t).as_secs_f64().min(0.2);
        self.t = now;
        let k = (-dt * 3.0 / fade).exp(); // ~5 % left after `fade` seconds
        for h in self.heat.iter_mut() {
            *h = if *h * k < 0.01 { 0.0 } else { *h * k };
        }
        let life = Self::ripple_life(fade);
        self.ripples.retain(|r| now.duration_since(r.2).as_secs_f64() < life);
        if self.ripples.len() > 16 {
            let extra = self.ripples.len() - 16;
            self.ripples.drain(..extra);
        }
        self.heat.iter().any(|&h| h > 0.0) || !self.ripples.is_empty()
    }

    fn ripple_life(fade: f64) -> f64 {
        fade.max(0.3) * 1.5
    }

    /// Lay the presses over a frame.
    fn paint(&self, frame: &mut [Rgb], pos: &[(f64, usize)], kind: Typing, colour: Rgb, fade: f64) {
        let now = Instant::now();
        let life = Self::ripple_life(fade);
        for i in 0..NKEYS {
            let mut h = self.heat[i];
            if kind == Typing::Ripple {
                let (x, r) = (pos[i].0 * WIDTH, pos[i].1 as f64);
                for &(cx, cr, at) in &self.ripples {
                    let age = now.duration_since(at).as_secs_f64();
                    let d = ((x - cx).powi(2) + (r - cr).powi(2)).sqrt();
                    let u = (d - age * RIPPLE_SPEED) / RIPPLE_WIDTH;
                    let ring = (-(if u < 0.0 { u / RIPPLE_TAIL } else { u }).powi(2)).exp();
                    h = h.max(ring * (1.0 - age / life).max(0.0).powi(2));
                }
            }
            if h > 0.0 {
                frame[i] = mix_rgb(frame[i], colour, h.min(1.0));
            }
        }
    }
}

// ── music ────────────────────────────────────────────────────────────────────
fn cava_conf(source: &str) -> String {
    let input = std::env::var("CRUSH80_INPUT").unwrap_or_else(|_| format!("method = pipewire\nsource = {source}"));
    format!(
        "[general]\nframerate = 45\nbars = {BANDS}\nautosens = 1\n[input]\n{input}\n[output]\nmethod = raw\n\
         raw_target = /dev/stdout\ndata_format = ascii\nascii_max_range = 1000\nbar_delimiter = 59\n\
         frame_delimiter = 10\nchannels = mono\nmono_option = average\n[smoothing]\nnoise_reduction = 20\n"
    )
}

/// Bars rise from the space row (bass in the middle, treble out at both ends, or bass on the left).
/// Unlit keys keep a faint glow, the side bars breathe with the bass and the logo flashes on kicks.
/// After `music.quiet` seconds of quiet the board eases back to the still look.
struct Music {
    child: Child,
    out: ChildStdout,
    buf: Vec<u8>,
    made_for: (bool, String), // (layout left, source) it was started with
    lv: [f64; BANDS],         // eased bar heights, 0..1
    loudest: f64,             // the loudest band's recent peak
    cap: [f64; BANDS],        // falling peak markers, 0..1
    slow: [f64; BANDS],       // each band's level over the last second or so: steady sound sinks
    gain: f64,                // sensitivity, steered by the tallest bar and the bottom rows' fill
    fill: f64,                // share of the bottom three rows' keys lit, averaged
    top: f64,                 // the tallest bar's height in rows, held for about a second
    lower: Vec<(usize, f64)>, // (band, row from the bottom) of every key in the bottom three rows
    mix: f64,                 // 0 = still look, 1 = music look
    kick: f64,
    bass: f64,
    bass_avg: f64,
    loud_at: Option<Instant>,
    t: Instant,
    band: Vec<usize>, // band per key
}

// Tuned on the board with a camera, 2026-11-29. Levels are perceptual 0..1, times in seconds.
//
// The keys: a key is either part of a bar or background, never in between.
const BAR_MIN: f64 = 0.65; // the dimmest key that counts as part of a bar
const LIT_FROM: f64 = 0.15; // how much of a key the bar must cover to light it
const CAP_V: f64 = 0.8; // the falling peak marker
const CAP_FALL: f64 = 0.55; // marker fall, in full heights per second
const ATTACK_S: f64 = 0.035; // a bar jumps up this fast
const DECAY_S: f64 = 0.16; // and sinks this fast
const FADE_S: f64 = 1.0; // the still look fading back in
                         //
                         // The signal: one gain for every band (from the loudest band's recent peak) plus a fixed treble lift,
                         // so the spectrum keeps its shape; per-band gain flattened it into one lit block. Then each band's own
                         // recent average and part of the frame's average are taken off, so hits and the louder bands stand
                         // up as bars with gaps between them instead of every column rising together.
const AGC_FALL: f64 = 4.0; // how long the loudest band's peak is remembered
const AGC_MIN: f64 = 0.05; // never treat anything quieter than this as full: near-silence stays low
const TILT: f64 = 2.5; // treble lift: the highest band counts (1 + TILT)×, treble being far quieter than bass
const DYN: f64 = 0.25; // share of a band's own recent average taken off: steady sound sits low
const SLOW_S: f64 = 1.2; // that average's time span
const CONTRAST: f64 = 0.7; // share of the frame's average across bands taken off every band
const GATE: f64 = 0.15; // a bar starts rising only past this level, else the space row is always lit
                        //
                        // Sensitivity steering, a bit at a time, the further off the faster: the tallest bars should keep
                        // reaching `music.reach` rows (4.5 by default); when more than FILL_CEIL of the bottom three rows'
                        // keys are lit, or the bars sit pinned at the top, it eases down instead.
const TOP_FALL_S: f64 = 1.0; // how long a tall hit counts
const FILL_CEIL: f64 = 0.5; // bottom three rows more lit than this: too full
const FILL_AVG_S: f64 = 0.5; // the fill is averaged over this long, so single hits don't steer it
const STEER_DOWN: f64 = 1.4; // per second, per unit of error
const STEER_UP: f64 = 1.2;
const GAIN_START: f64 = 0.5; // about where typical music settles: no flood on the first notes
const GAIN_RANGE: (f64, f64) = (0.25, 6.0);

impl Music {
    fn start(p: &Paths, pos: &[(f64, usize)], left: bool, source: &str) -> std::io::Result<Music> {
        fs::write(&p.cava_conf, cava_conf(source))?;
        let mut cmd = Command::new("cava");
        cmd.args(["-p", &p.cava_conf]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM); // never outlive the daemon
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        let out = child.stdout.take().expect("piped stdout");
        let band: Vec<usize> = pos.iter().map(|&(x, _)| band_of(x, left)).collect();
        let lower =
            (0..NKEYS).map(|i| (band[i], (NROWS - 1 - pos[i].1) as f64)).filter(|&(_, row)| row < 3.0).collect();
        Ok(Music {
            child,
            out,
            buf: Vec::new(),
            made_for: (left, source.to_string()),
            lv: [0.0; BANDS],
            loudest: 0.3,
            cap: [0.0; BANDS],
            slow: [0.0; BANDS],
            gain: GAIN_START,
            fill: 0.0,
            top: 4.5,
            lower,
            mix: 0.0,
            kick: 0.0,
            bass: 0.0,
            bass_avg: 0.0,
            loud_at: None,
            t: Instant::now(),
            band,
        })
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn fd(&self) -> i32 {
        self.out.as_raw_fd()
    }

    /// Latest cava frame (call only when readable). Frames pile up while reports are in flight:
    /// only the newest counts.
    fn read(&mut self) -> std::io::Result<Option<[f64; BANDS]>> {
        let mut chunk = [0u8; 65536];
        let n = self.out.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::other("cava exited"));
        }
        self.buf.extend_from_slice(&chunk[..n]);
        let Some(end) = self.buf.iter().rposition(|&c| c == b'\n') else { return Ok(None) };
        let lines: Vec<u8> = self.buf.drain(..=end).collect();
        for line in lines.split(|&c| c == b'\n').rev() {
            let vals: Vec<f64> = line
                .split(|&c| c == b';')
                .filter(|s| !s.is_empty())
                .filter_map(|s| std::str::from_utf8(s).ok()?.trim().parse::<f64>().ok())
                .collect();
            if vals.len() >= BANDS {
                let mut out = [0.0; BANDS];
                for (o, v) in out.iter_mut().zip(vals) {
                    *o = v / 1000.0;
                }
                return Ok(Some(out));
            }
        }
        Ok(None)
    }

    /// A level (0..1) as a bar height in rows, past the gate.
    fn rows(level: f64) -> f64 {
        ((level - GATE) / (1.0 - GATE)).max(0.0) * NROWS as f64
    }

    /// Band b's bar height, in rows.
    fn height(&self, b: usize) -> f64 {
        Self::rows(self.lv[b])
    }

    fn settled(&self) -> bool {
        self.mix == 0.0
    }

    /// Advance the levels; None (no frame for half a second) counts as silence. False once the board
    /// has eased fully back to the still look.
    fn step(&mut self, bars: Option<[f64; BANDS]>, c: &Cfg) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.t).as_secs_f64().min(0.2);
        self.t = now;
        let bars = bars.unwrap_or([0.0; BANDS]);
        let loud = bars.iter().sum::<f64>() / BANDS as f64 > 0.02;
        if loud {
            self.loud_at = Some(now);
        }
        if self.mix == 0.0 && !loud {
            return false; // quiet and settled: nothing to work out
        }
        let ease = |tau: f64| 1.0 - (-dt / tau).exp();
        let raw_max = bars.iter().cloned().fold(0.0, f64::max);
        self.loudest = raw_max.max(self.loudest * (-dt / AGC_FALL).exp());
        let (up, down) = (ease(ATTACK_S), ease(DECAY_S));
        let mut d = [0.0; BANDS];
        for i in 0..BANDS {
            let tilt = 1.0 + TILT * i as f64 / (BANDS - 1) as f64;
            let n = (bars[i] * tilt / self.loudest.max(AGC_MIN)).min(1.0);
            self.slow[i] += (n - self.slow[i]) * ease(SLOW_S);
            d[i] = ((n - DYN * self.slow[i]) / (1.0 - DYN)).max(0.0);
        }
        let mean = d.iter().sum::<f64>() / BANDS as f64;
        for i in 0..BANDS {
            let n = ((d[i] - CONTRAST * mean).max(0.0) * self.gain).min(1.0);
            let l = &mut self.lv[i];
            *l += (n - *l) * if n > *l { up } else { down };
            self.cap[i] = self.lv[i].max(self.cap[i] - CAP_FALL * dt);
        }
        // sensitivity steering
        let (top_low, top_high) = (c.reach, (c.reach + 1.3).min(5.8).max(c.reach + 0.1));
        let lit = self.lower.iter().filter(|&&(b, row)| self.height(b) - row >= LIT_FROM).count();
        let now_fill = lit as f64 / self.lower.len() as f64;
        self.fill += (now_fill - self.fill) * ease(FILL_AVG_S);
        let tallest = (0..BANDS).map(|b| self.height(b)).fold(0.0, f64::max);
        self.top = if tallest > self.top { tallest } else { self.top + (tallest - self.top) * ease(TOP_FALL_S) };
        if self.fill > FILL_CEIL {
            self.gain *= (-STEER_DOWN * (self.fill - FILL_CEIL) * 2.0 * dt).exp();
        } else if self.top < top_low {
            self.gain *= (STEER_UP * (top_low - self.top) / NROWS as f64 * dt).exp();
        } else if self.top > top_high {
            self.gain *= (-0.3 * dt).exp();
        }
        self.gain = self.gain.clamp(GAIN_RANGE.0, GAIN_RANGE.1);
        self.bass = self.lv[0].max(self.lv[1]).max(self.lv[2]);
        if self.bass > 0.6 && self.bass - self.bass_avg > 0.22 {
            self.kick = 1.0;
        } else {
            self.kick *= (-dt / 0.22).exp();
        }
        self.bass_avg += (self.bass - self.bass_avg) * ease(0.12);
        // a short break in a song keeps the music look; only real quiet brings the still look back, slowly
        let target =
            if self.loud_at.is_some_and(|t| now.duration_since(t).as_secs_f64() < c.quiet) { 1.0 } else { 0.0 };
        self.mix += (target - self.mix) * ease(if target > 0.0 { 0.12 } else { FADE_S });
        if self.mix < 0.002 && target == 0.0 {
            self.mix = 0.0;
            self.lv = [0.0; BANDS];
            self.cap = [0.0; BANDS];
            return false;
        }
        true
    }

    /// hues: per-LED colours for the music look; still: the frame to blend with.
    fn frame(&self, pos: &[(f64, usize)], hues: &[Hs], still: &[Rgb], c: &Cfg) -> Vec<Rgb> {
        let bar_v = 0.3 + 0.7 * self.bass;
        let logo_v = 0.25 + 0.75 * self.kick;
        let glow = c.glow;
        let energy = self.bass.max(self.lv.iter().sum::<f64>() / BANDS as f64 * 1.5).min(1.0);
        (0..NLED)
            .map(|i| {
                let hs = hues[i];
                let v = if i < NKEYS {
                    let b = self.band[i];
                    match c.style {
                        Style::Pulse => glow + (1.0 - glow) * energy,
                        Style::Columns => glow + (1.0 - glow) * self.lv[b],
                        Style::Bars => {
                            let row = (NROWS - 1 - pos[i].1) as f64; // 0 = space row
                            let h = self.height(b);
                            let lit = (h - row).clamp(0.0, 1.0);
                            let cap = Self::rows(self.cap[b]);
                            // a key is either part of a bar or background, never in between
                            let on = lit >= LIT_FROM;
                            let mut v = if on { BAR_MIN + (1.0 - BAR_MIN) * lit } else { glow };
                            if on && h < row + 1.0 {
                                v = 1.0; // the bar's tip: the brightest key
                            } else if c.peaks && !on && cap > row && cap <= row + 1.0 && cap > h + 0.2 {
                                v = v.max(CAP_V); // the falling peak marker, above the bar
                            }
                            v
                        }
                    }
                } else if LOGO.contains(&i) {
                    if c.logo {
                        logo_v
                    } else {
                        0.0
                    }
                } else if c.sides {
                    bar_v
                } else {
                    0.0
                };
                mix_rgb(still[i], lin(hs, v), self.mix)
            })
            .collect()
    }
}

/// Music colours: `rise` = bottom row the gradient's start, top row its end (sides at the ends, logo
/// its own); `still` = whatever the still look shows right now.
fn music_hues(c: &Cfg, l: &Look, pos: &[(f64, usize)], still_hues: &[Hs]) -> Vec<Hs> {
    if !c.rise {
        return still_hues.to_vec();
    }
    let mut v: Vec<Hs> = pos.iter().map(|&(_, r)| l.at((NROWS - 1 - r) as f64 / (NROWS - 1) as f64)).collect();
    v.extend(SIDE_L.map(|_| l.at(0.0)));
    v.extend(SIDE_R.map(|_| l.at(1.0)));
    v.extend(LOGO.map(|_| l.logo));
    v
}

// ── daemon ───────────────────────────────────────────────────────────────────
fn daemon_pid(p: &Paths) -> Option<i32> {
    let pid: i32 = fs::read_to_string(&p.pidfile).ok()?.trim().parse().ok()?;
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?; // not a recycled pid
    (comm.trim() == "crush80" && pid != std::process::id() as i32).then_some(pid)
}

/// Sleep up to `d`, waking early on a poke, a stop, or a key press.
fn nap(d: Duration, fds: &[i32]) {
    let end = Instant::now() + d;
    while Instant::now() < end && !POKE.load(Ordering::SeqCst) && !QUIT.load(Ordering::SeqCst) {
        let ms = (end - Instant::now()).min(Duration::from_millis(50)).as_millis() as i32;
        if poll_any(fds, ms.max(1)) {
            return;
        }
    }
}

fn daemon(p: &Paths) -> i32 {
    if daemon_pid(p).is_some() {
        eprintln!("crush80: daemon already running");
        return 0;
    }
    if let Err(e) = ensure_config(p) {
        eprintln!("crush80: can't write {}: {e}", p.config);
    }
    if fs::write(&p.pidfile, std::process::id().to_string()).is_err() {
        eprintln!("crush80: can't write {}", p.pidfile);
        return 1;
    }
    unsafe {
        libc::signal(libc::SIGUSR1, on_usr1 as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
    }
    let pos = led_positions();
    let t0 = Instant::now();
    let mut board: Option<Board> = None;
    let mut music: Option<Music> = None;
    let mut keys = Keys::new();
    let mut cfg = read_cfg(p);
    let mut lk = look(&cfg);
    let mut ts = led_t(&pos, &cfg.direction);
    let mut seen: Option<(Option<SystemTime>, Option<SystemTime>)> = None;
    let (mut next_try, mut next_check, mut next_stat) = (t0, t0, t0);
    let (mut frames, mut fps, mut fps_at) = (0u32, 0.0f64, t0);
    let (mut per_sec, mut per_report) = (0.0f64, 0.0f64);
    let mut stock_at = t0; // when the stock colour may next be saved
    let mut dim = 1.0f64; // idle fade, 0..1
    let mut dim_t = t0;
    let mut state = String::new();
    // the user's own lighting level: survives reconnects (memory) and restarts (file)
    let mut user_level: Option<u8> = fs::read_to_string(&p.level).ok().and_then(|s| s.trim().parse().ok());
    let mut preview = tui::Preview::new();
    let mut status = |s: String| {
        if s != state {
            let _ = fs::write(&p.status, format!("{s}\n"));
            state = s;
        }
    };

    while !QUIT.load(Ordering::SeqCst) {
        let now = Instant::now();
        let poked = POKE.load(Ordering::SeqCst);
        if poked || now >= next_stat {
            // settings / theme file changed?
            next_stat = now + Duration::from_secs(1);
            let m = (mtime(&p.config), mtime(&cfg.theme_file));
            if poked || seen != Some(m) {
                POKE.store(false, Ordering::SeqCst);
                let new_cfg = read_cfg(p);
                for e in new_cfg.problems.iter().filter(|e| !cfg.problems.contains(e) || seen.is_none()) {
                    eprintln!("crush80: {} (using the default)", e);
                }
                if new_cfg.direction != cfg.direction {
                    ts = led_t(&pos, &new_cfg.direction);
                }
                cfg = new_cfg;
                let new_look = look(&cfg);
                if new_look.at(0.0) != lk.at(0.0) {
                    if let Some(b) = board.as_mut() {
                        b.stock_due = true;
                    }
                    stock_at = now + STOCK_HOLD;
                }
                lk = new_look;
                seen = Some((mtime(&p.config), mtime(&cfg.theme_file)));
            }
        }

        // the keyboard's key presses, only while something uses them
        let want_keys = cfg.typing != Typing::Off || cfg.idle_s > 0.0;
        if want_keys {
            keys.poll(&pos);
        } else if !keys.devs.is_empty() || keys.problem.is_some() {
            keys.close();
        }
        let key_fds = keys.fds();

        let want_music = cfg.lights == Lights::Music;
        if music.as_ref().is_some_and(|m| m.made_for != (cfg.layout_left, cfg.source.clone())) {
            music.take().unwrap().stop(); // layout or source changed: start over
        }
        if want_music && music.is_none() {
            match Music::start(p, &pos, cfg.layout_left, &cfg.source) {
                Ok(m) => music = Some(m),
                Err(e) => {
                    status(format!("cava won't start: {e}"));
                    nap(Duration::from_secs(5), &[]);
                    continue;
                }
            }
        } else if !want_music {
            if let Some(m) = music.take() {
                m.stop();
            }
        }

        if board.is_none() {
            if now < next_try {
                match music.as_mut() {
                    Some(m) => {
                        // keep draining cava while the board is away
                        if poll_in(m.fd(), 500) && m.read().is_err() {
                            music.take().unwrap().stop();
                        }
                    }
                    None => nap(Duration::from_millis(500), &[]),
                }
                continue;
            }
            match nodes().iter().find_map(|n| Board::open(n, user_level).ok().map(|b| (n.clone(), b))) {
                Some((n, b)) if b.direct => {
                    eprintln!("crush80: keyboard connected on {n} (direct mode, firmware gamma {})", b.gamma);
                    board = Some(b);
                }
                Some(_) => {
                    status("keyboard found, but the direct-mode firmware is not on it".into());
                    next_try = now + Duration::from_secs(30);
                    continue;
                }
                _ => {
                    status("waiting for the keyboard".into());
                    next_try = now + Duration::from_secs(2);
                    continue;
                }
            }
        }
        let b = board.as_mut().unwrap();
        if user_level != Some(b.user_level) {
            user_level = Some(b.user_level);
            if let Some(dir) = std::path::Path::new(&p.level).parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::write(&p.level, format!("{}\n", b.user_level));
        }

        let res: Result<(), Gone> = (|| {
            if cfg.lights == Lights::Off {
                if b.mask != 0 {
                    b.set_mask(0)?;
                    let level = b.user_level;
                    b.x(&[0x07, 3, 1, level])?;
                    b.bright = level;
                }
                b.last = None; // turning back on resends everything
                status("off: keyboard's own effect".into());
                nap(Duration::from_millis(500), &[]);
                return Ok(());
            }
            if b.stock_due && now >= stock_at {
                b.stock_colour(lk.at(0.0))?;
                b.stock_due = false;
            }
            if now >= next_check {
                // power cycle / warm reset since the last frame?
                next_check = now + Duration::from_secs(4);
                if b.query_mask()? != 3 {
                    b.last = None;
                    b.mask = 0;
                }
                b.pin_level()?;
            }

            let mut playing = false;
            if let Some(m) = music.as_mut() {
                let bars = if poll_in(m.fd(), 500) {
                    match m.read() {
                        Ok(Some(f)) => Some(f),
                        Ok(None) => return Ok(()), // half a line: wait for the rest
                        Err(_) => return Err(Gone::Cava),
                    }
                } else {
                    None // no frame for half a second: treat as silence
                };
                playing = m.step(bars, &cfg);
            }
            let secs = now.duration_since(t0).as_secs_f64();
            let (still_hues, still) = still_frame(&cfg, &lk, &ts, secs);
            let mut frame = match (&music, playing) {
                (Some(m), true) => m.frame(&pos, &music_hues(&cfg, &lk, &pos, &still_hues), &still, &cfg),
                _ => still,
            };
            let typing_on = cfg.typing != Typing::Off && keys.step(cfg.typing_fade);
            if typing_on {
                let colour = match cfg.typing_color.as_str() {
                    "from" => lin(lk.at(0.0), 1.0),
                    "to" => lin(lk.at(1.0), 1.0),
                    "white" => lin(None, 1.0),
                    _ if lk.typing.is_some() => lin(lk.typing.flatten(), 1.0),
                    hex => lin(led_hue(hex, 1.0), 1.0),
                };
                keys.paint(&mut frame, &pos, cfg.typing, colour, cfg.typing_fade);
            }
            // idle: fade out after `idle` minutes without a key press (never while music plays)
            let idle_now = cfg.idle_s > 0.0
                && keys.problem.is_none()
                && !playing
                && now.duration_since(keys.last_press).as_secs_f64() > cfg.idle_s;
            let dt = now.duration_since(dim_t).as_secs_f64().min(0.2);
            dim_t = now;
            let target = if idle_now { 0.0 } else { 1.0 };
            dim += (target - dim) * (1.0 - (-dt / if idle_now { 0.8 } else { 0.08 }).exp());
            if (dim - target).abs() < 0.003 {
                dim = target;
            }
            let data = to_bytes(&frame, b.gamma, b.bright, cfg.level * dim);
            preview.show(now, || to_bytes(&frame, true, b.bright, cfg.level * dim));
            if !b.up_to_date(&data) {
                b.frame(&data)?;
            }
            // a slow link sends a frame in parts: no resting until all of it is on the board
            let behind = !b.up_to_date(&data);
            if b.mask != 3 {
                b.set_mask(3)?;
            }

            let mut look_s = format!("{}, {}, brightness {}%", lk.label, still_name(cfg.still), (cfg.level * 100.0).round());
            if dim < 1.0 {
                look_s.push_str(if idle_now { ", idle" } else { ", waking" });
            }
            for pr in lk.problem.iter().chain(keys.problem.iter()).chain(cfg.problems.iter()) {
                look_s.push_str(&format!(" [{pr}]"));
            }
            let animated = matches!(cfg.still, Still::Wave | Still::Breathe) || dim != target;
            // link stats over 2 s windows, whatever is showing
            frames += 1;
            let el = now.duration_since(fps_at).as_secs_f64();
            if el >= 2.0 {
                fps = frames as f64 / el;
                per_sec = b.sent as f64 / el;
                per_report = b.spent.as_secs_f64() * 1000.0 / b.sent.max(1) as f64;
                (b.sent, b.spent) = (0, Duration::ZERO);
                frames = 0;
                fps_at = now;
            }
            // full-board updates a second: every palette frame is whole; RGB frames are 13 reports
            let whole = if b.palette && !b.cable { fps } else { per_sec / 13.0 };
            if playing {
                let (g, f, t) = music.as_ref().map(|m| (m.gain, m.fill, m.top)).unwrap_or((1.0, 0.0, 0.0));
                status(format!(
                    "music, {look_s}: playing; {fps:.0} frames/s, {per_sec:.0} reports/s at {per_report:.0} ms (the whole board {:.1}×/s); gain {g:.2}, tallest bars {t:.1}/6 rows, lower rows {:.0}% lit",
                    whole,
                    f * 100.0
                ));
            } else {
                let link = if animated || typing_on {
                    format!("; {fps:.0} frames/s, {per_sec:.0} reports/s at {per_report:.0} ms (the whole board {:.1}×/s)", whole)
                } else {
                    String::new()
                };
                status(format!("{}, {look_s}{link}", if music.is_some() { "music (quiet)" } else { "still" }));
                let since = now.elapsed();
                let at = |fps: f64| Duration::from_secs_f64(1.0 / fps).saturating_sub(since);
                match &music {
                    _ if behind => {}
                    _ if typing_on => nap(at(TYPING_FPS), &key_fds),
                    None if animated => nap(at(ANIM_FPS), &key_fds),
                    None => nap(Duration::from_secs(1), &key_fds), // static: wake on a poke, a key or once a second
                    Some(m) if animated && m.settled() => nap(at(ANIM_FPS), &key_fds),
                    _ => {} // cava's frames pace the loop
                }
            }
            Ok(())
        })();

        match res {
            Ok(()) => {}
            Err(Gone::Cava) => {
                if let Some(m) = music.take() {
                    m.stop();
                }
                nap(Duration::from_secs(1), &[]);
            }
            Err(Gone::Board(why)) => {
                eprintln!("crush80: keyboard gone ({why})");
                board = None;
                next_try = now + Duration::from_secs(1);
            }
        }
    }

    if let Some(m) = music.take() {
        m.stop();
    }
    if let Some(mut b) = board.take() {
        let _ = b.set_mask(0); // hand the board back to its own (main-coloured) effect
        let level = b.user_level;
        let _ = b.x(&[0x07, 3, 1, level]); // and its own brightness
    }
    let _ = fs::remove_file(&p.pidfile);
    let _ = fs::remove_file(&p.status);
    0
}

fn still_name(s: Still) -> &'static str {
    match s {
        Still::Gradient => "gradient",
        Still::Solid => "solid",
        Still::Wave => "wave",
        Still::Breathe => "breathe",
    }
}

fn main() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL); // `crush80 config | head` just stops
    }
    let args: Vec<String> = std::env::args().collect();
    let p = paths();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let arg = args.get(2).map(String::as_str).unwrap_or("");
    let rest = if args.len() > 3 { args[3..].join(" ") } else { String::new() };
    let code = match cmd {
        "daemon" => daemon(&p),
        "tui" => tui::run(&p),
        "window" => tui::window(),
        "lights" => set(&p, "lights", arg),
        "colors" | "colours" => set(&p, "colors", arg),
        "brightness" => set(&p, "brightness", arg),
        "set" => set(&p, arg, &rest),
        "toggle" => {
            let to = if read_cfg(&p).lights == Lights::Music { "still" } else { "music" };
            let r = set(&p, "lights", to);
            if r == 0 {
                println!("lights {to}");
            }
            r
        }
        "get" => match spec(arg) {
            Some(sp) => {
                println!("{}", read_map(&p).get(arg).cloned().unwrap_or_else(|| sp.default.to_string()));
                0
            }
            None => {
                eprintln!("crush80: no setting {arg:?} (crush80 config lists them)");
                2
            }
        },
        "config" => {
            let map = read_map(&p);
            for sp in SPECS {
                let v = map.get(sp.key).cloned().unwrap_or_else(|| sp.default.to_string());
                println!("{:<14} {:<26} {}", sp.key, v, takes(sp));
            }
            println!("\n{}", p.config);
            0
        }
        "wall" => {
            poke(&p);
            0
        }
        "status" => {
            match daemon_pid(&p) {
                Some(_) => println!(
                    "daemon: {}",
                    fs::read_to_string(&p.status).map(|s| s.trim().to_string()).unwrap_or_else(|_| "running".into())
                ),
                None => println!("daemon: not running (systemctl --user start crush80)"),
            }
            println!("settings: {}", p.config);
            0
        }
        "" if std::io::IsTerminal::is_terminal(&std::io::stdout()) => tui::run(&p),
        "" | "-h" | "--help" | "help" => {
            println!("{USAGE}");
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

/// Check and save one setting, then tell the daemon to look again.
fn set(p: &Paths, key: &str, value: &str) -> i32 {
    let value = value.trim();
    let Some(sp) = spec(key) else {
        eprintln!("crush80: no setting {key:?} (crush80 config lists them)");
        return 2;
    };
    if let Err(e) = check(sp, value) {
        eprintln!("crush80: {e}");
        return 2;
    }
    if let Err(e) = write_key(p, key, value) {
        eprintln!("crush80: can't write {}: {e}", p.config);
        return 1;
    }
    if !poke(p) {
        eprintln!("crush80: saved; the daemon isn't running (systemctl --user start crush80)");
    }
    0
}

fn poke(p: &Paths) -> bool {
    match daemon_pid(p) {
        Some(pid) => {
            unsafe {
                libc::kill(pid, libc::SIGUSR1);
            }
            true
        }
        None => false,
    }
}
