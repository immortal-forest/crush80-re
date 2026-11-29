//! crush80 - the Wobkey Crush80's lights follow astralis (per-key, needs our direct-mode firmware).
//!
//! One daemon (systemd user unit crush80.service) is the only process that talks to the board and
//! renders every frame: pacing has to follow the link (cable ~60 fps, 2.4G dongle ~13 full frames/s)
//! and the lights must keep going while the shell reloads. The shell only stores the settings in
//! ~/.cache/astralis/flags.json (kbdLights, kbdColors, kbdBrightness); the CLI edits the same keys
//! and pokes the daemon with SIGUSR1.
//!
//! Board protocol: VIA raw HID (usage page 0xFF60), 32-byte reports, strictly one at a time (the
//! dongle drops a report while its radio is busy). Direct mode = 07 7F ...: FD query (reply bytes
//! 4..11 = R G B 03 mask 109 92 gamma*10), FE <mask> (bit 0 keys 0-91, bit 1 side bars + logo
//! 92-108), <first> <n<=9> RGB... Direct state lives in the keyboard's RAM: a power cycle or KVM
//! switch brings the stock effect back, so the mask is checked every few seconds. The stock effect
//! underneath is kept on static + the wallpaper hue (saved to flash only when it changes), so a cold
//! boot already shows roughly the right colour. While running, the board's own lighting level is held
//! at 9 (RAM only) and brightness is done in the colour values (kbdBrightness); the user's level comes
//! back on exit and is what every flash save stores. Firmware and protocol: the rest of this repo.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

const USAGE: &str = "crush80 - the Wobkey Crush80's lights follow astralis (per-key, needs our direct-mode firmware)

  crush80 daemon               own the keyboard (systemd user unit crush80.service runs it)
  crush80 lights still|music|off
                               still = a resting look; music = the board plays whatever sound is on and
                               settles back to the still look when it stops; off = the keyboard's own effect
  crush80 colors wall|rgb      wall = the wallpaper's colours (a gradient across the board, bars that climb
                               from its main colour into its accent); rgb = a rainbow drifting across the board
  crush80 brightness 5-100     master brightness, in percent (the board itself is held at full while running)
  crush80 wall                 re-read the wallpaper now (setwall runs it)
  crush80 status               what the daemon and the keyboard are doing

Settings live in astralis's ~/.cache/astralis/flags.json (kbdLights, kbdColors, kbdBrightness), shared with
Settings → Appearance → Keyboard. Stop the daemon before flashing: systemctl --user stop crush80.
Needs host/60-crush80.rules in /etc/udev/rules.d (install.sh prints the command). CRUSH80_INPUT swaps cava's [input] block (null-sink tests).";

const NLED: usize = 109;
const NKEYS: usize = 92;
const SIDE_L: std::ops::Range<usize> = 92..98;
const SIDE_R: std::ops::Range<usize> = 98..104;
const LOGO: std::ops::Range<usize> = 104..109;
const IDS: [&str; 2] = ["320F:5088", "320F:5055"]; // 2.4G dongle, cable
const VIA_RAW: [u8; 5] = [0x06, 0x60, 0xff, 0x09, 0x61]; // report descriptor of the VIA interface
const RAINBOW_S: f64 = 20.0; // seconds for the rainbow to drift once across the board
const RAINBOW_FPS: f64 = 12.0; // plenty for a slow drift; spares the dongle's radio

static POKE: AtomicBool = AtomicBool::new(true);
static QUIT: AtomicBool = AtomicBool::new(false);
extern "C" fn on_usr1(_: libc::c_int) {
    POKE.store(true, Ordering::SeqCst);
}
extern "C" fn on_term(_: libc::c_int) {
    QUIT.store(true, Ordering::SeqCst);
}

struct Paths {
    colors: String,
    flags: String,
    pidfile: String,
    status: String,
    cava_conf: String,
    level: String, // the user's own lighting level, kept across restarts (we hold the board at 9)
}

fn paths() -> Paths {
    let home = std::env::var("HOME").unwrap_or_default();
    let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let state = std::env::var("XDG_STATE_HOME").unwrap_or_else(|_| format!("{home}/.local/state"));
    Paths {
        colors: format!("{home}/.config/quickshell/astralis/colors/Colors.json"),
        flags: format!("{home}/.cache/astralis/flags.json"),
        pidfile: format!("{run}/crush80.pid"),
        status: format!("{run}/crush80.status"),
        cava_conf: format!("{run}/crush80-cava.conf"),
        level: format!("{state}/crush80-level"),
    }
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

fn led_positions() -> Vec<(f64, usize)> {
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

    let mut out = Vec::new();
    for (r, keys) in rows.iter().enumerate() {
        let mut x = 0.0;
        for k in keys {
            match *k {
                At(a) => x = a,
                Key(w, n) => {
                    for i in 0..n {
                        out.push(((x + w * (i as f64 + 0.5) / n as f64) / WIDTH, r));
                    }
                    x += w;
                }
            }
        }
    }
    assert_eq!(out.len(), NKEYS, "LED map");
    out
}

/// Spectrum band for a key at x (0..1): bass in the middle of the board, treble out at both ends,
/// mirrored like the shell's visualizer.
fn band_of(x: f64) -> usize {
    (((x - 0.5).abs() * 2.0 * BANDS as f64) as usize).min(BANDS - 1)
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

/// Palette colour -> the keys' (hue, sat): the wallpaper's hue, near-full saturation.
fn led_hue(hex: &str) -> Hs {
    let (h, s, _) = rgb_to_hsv(hex_rgb(hex)?);
    if s < 0.12 {
        return None; // neutral wallpaper: white, don't invent a hue
    }
    Some((h, 1.0 - (1.0 - s) * 0.35))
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

#[derive(Clone, PartialEq)]
struct Palette {
    a: Hs,    // source colour
    b: Hs,    // tertiary
    side: Hs, // secondary
    hex: String,
}

fn palette(p: &Paths) -> Palette {
    let fallback =
        Palette { a: Some((0.03, 1.0)), b: Some((0.12, 0.9)), side: Some((0.03, 1.0)), hex: "#c13503".into() };
    let Ok(text) = fs::read_to_string(&p.colors) else { return fallback };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return fallback };
    let Some(src) = v.get("source_color").and_then(|s| s.as_str()) else { return fallback };
    let role = |k: &str| v.get(k).and_then(|s| s.as_str()).unwrap_or(src);
    let a = led_hue(src);
    let s = led_hue(role("secondary"));
    Palette { a, b: led_hue(role("tertiary")), side: if s.is_some() { s } else { a }, hex: src.to_string() }
}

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

// ── looks ────────────────────────────────────────────────────────────────────
/// Per-LED (hue, sat). Still: source → tertiary left to right. Music: source at the bottom row,
/// tertiary at the top, so a rising bar changes colour as it climbs. Side bars take the colour of
/// the keys beside them, the logo the secondary.
fn wall_hues(p: &Palette, pos: &[(f64, usize)], music: bool) -> Vec<Hs> {
    let mut v: Vec<Hs> =
        pos.iter()
            .map(|&(x, r)| {
                if music {
                    mix_hue(p.a, p.b, (NROWS - 1 - r) as f64 / (NROWS - 1) as f64)
                } else {
                    mix_hue(p.a, p.b, x)
                }
            })
            .collect();
    v.extend(SIDE_L.map(|_| p.a));
    v.extend(SIDE_R.map(|_| p.b));
    v.extend(LOGO.map(|_| p.side));
    v
}

fn rainbow_hues(pos: &[(f64, usize)], secs: f64) -> Vec<Hs> {
    let spin = (secs / RAINBOW_S).rem_euclid(1.0);
    let h = |x: f64| Some(((x - spin).rem_euclid(1.0), 1.0));
    let mut v: Vec<Hs> = pos.iter().map(|&(x, _)| h(x)).collect();
    v.extend(SIDE_L.map(|_| h(0.0)));
    v.extend(SIDE_R.map(|_| h(0.98)));
    v.extend(LOGO.map(|_| h(0.5)));
    v
}

// ── the keyboard ─────────────────────────────────────────────────────────────
fn node() -> Option<String> {
    for e in fs::read_dir("/sys/class/hidraw").ok()?.flatten() {
        let d = e.path();
        let Ok(dev) = fs::canonicalize(d.join("device")) else { continue };
        let devs = dev.to_string_lossy().to_uppercase();
        if !IDS.iter().any(|i| devs.contains(i)) {
            continue;
        }
        if let Ok(desc) = fs::read(d.join("device/report_descriptor")) {
            if desc.starts_with(&VIA_RAW) {
                return Some(format!("/dev/{}", e.file_name().to_string_lossy()));
            }
        }
    }
    None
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

fn poll_in(fd: i32, ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, ms) > 0 && p.revents & libc::POLLIN != 0 }
}

struct Board {
    f: File,
    last: Option<Vec<u8>>, // bytes last sent, per LED
    direct: bool,
    mask: u8,
    gamma: bool,     // v3.2+: the firmware does gamma itself
    bright: u8,      // the board's lighting level 0-9 (scales everything we send); pinned at 9 while we run
    user_level: u8,  // the level it had before, put back on exit and around flash saves
    stock_due: bool, // stock effect's colour to check against the wallpaper
}

impl Board {
    /// `known`: the user's level if we already know it. A board reading 9 is most likely still held
    /// there by us (a reconnect, or a restart after a crash), so 9 only counts as the user's own
    /// level when nothing else is known.
    fn open(path: &str, known: Option<u8>) -> Result<Board, Gone> {
        let f = OpenOptions::new().read(true).write(true).open(path)?;
        let mut b =
            Board { f, last: None, direct: false, mask: 0, gamma: false, bright: 9, user_level: 9, stock_due: true };
        let r = b.raw(&[0x07, 0x7F, 0xFD])?;
        b.direct = &r[4..8] == b"RGB\x03";
        if b.direct {
            b.mask = r[8];
            b.gamma = r[11] != 0;
            let now = b.x(&[0x08, 3, 1])?[3];
            b.user_level = if now == 9 { known.unwrap_or(9) } else { now };
            b.pin_level()?;
        }
        Ok(b)
    }

    fn raw(&mut self, p: &[u8]) -> Result<[u8; 32], Gone> {
        let mut buf = [0u8; 33]; // report id 0 + 32 bytes
        buf[1..1 + p.len()].copy_from_slice(p);
        self.f.write_all(&buf)?;
        if !poll_in(self.f.as_raw_fd(), 500) {
            return Err(Gone::Board("no reply".into()));
        }
        let mut r = [0u8; 32];
        let n = self.f.read(&mut r)?;
        if n == 0 {
            return Err(Gone::Board("closed".into()));
        }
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

    /// Send the 9-LED chunks that changed.
    fn frame(&mut self, data: Vec<u8>) -> Result<(), Gone> {
        for first in (0..NLED).step_by(9) {
            let n = 9.min(NLED - first);
            let chunk = &data[first * 3..(first + n) * 3];
            if let Some(last) = &self.last {
                if &last[first * 3..(first + n) * 3] == chunk {
                    continue;
                }
            }
            let mut p = vec![0x07, 0x7F, first as u8, n as u8];
            p.extend_from_slice(chunk);
            if let Err(e) = self.x(&p) {
                self.last = None; // half-sent: resend everything next time
                return Err(e);
            }
        }
        self.last = Some(data);
        Ok(())
    }

    /// Keep the stock effect on static + the wallpaper hue, saved only when it changes (flash).
    fn stock_colour(&mut self, p: &Palette) -> Result<(), Gone> {
        let (hue, sat) = match p.a {
            None => (0u8, 0u8),
            Some((h, s)) => (((h * 255.0 - 2.0).round() as i64).rem_euclid(256) as u8, (s * 255.0).round() as u8),
        };
        let e = self.x(&[0x08, 3, 2])?[3];
        let c = self.x(&[0x08, 3, 4])?;
        if (e, c[3], c[4]) != (6, hue, sat) {
            self.x(&[0x07, 3, 2, 6])?;
            self.x(&[0x07, 3, 4, hue, sat])?;
            // the save stores the whole lighting state: keep the user's own level in it, not our 9
            self.x(&[0x07, 3, 1, self.user_level])?;
            self.x(&[0x09, 3])?;
            self.x(&[0x07, 3, 1, 9])?;
        }
        Ok(())
    }
}

// ── settings ─────────────────────────────────────────────────────────────────
#[derive(Clone, Copy, PartialEq)]
enum Lights {
    Still,
    Music,
    Off,
}

impl Lights {
    fn name(self) -> &'static str {
        match self {
            Lights::Still => "still",
            Lights::Music => "music",
            Lights::Off => "off",
        }
    }
}

struct Flags {
    lights: Lights,
    rgb: bool,
    level: f64, // master brightness 0..1 (kbdBrightness, percent)
}

fn read_flags(p: &Paths) -> Flags {
    let v: serde_json::Value = fs::read_to_string(&p.flags)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let lights = match s("kbdLights").as_str() {
        "still" | "wall" => Lights::Still,
        "off" => Lights::Off,
        _ => Lights::Music,
    };
    let level = v.get("kbdBrightness").and_then(|x| x.as_f64()).unwrap_or(100.0).clamp(5.0, 100.0) / 100.0;
    Flags { lights, rgb: s("kbdColors") == "rgb", level }
}

fn write_flag(p: &Paths, key: &str, value: serde_json::Value) -> std::io::Result<()> {
    let mut v: serde_json::Value = fs::read_to_string(&p.flags)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(|v: &serde_json::Value| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    v[key] = value;
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    serde::Serialize::serialize(&v, &mut ser).map_err(std::io::Error::other)?;
    out.push(b'\n');
    // in place, one write: the shell watches this file
    OpenOptions::new().write(true).create(true).truncate(true).open(&p.flags)?.write_all(&out)
}

fn mtime(path: &str) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

// ── music ────────────────────────────────────────────────────────────────────
fn cava_conf() -> String {
    let input = std::env::var("CRUSH80_INPUT").unwrap_or_else(|_| "method = pipewire\nsource = auto".into());
    format!(
        "[general]\nframerate = 45\nbars = {BANDS}\nautosens = 1\n[input]\n{input}\n[output]\nmethod = raw\n\
         raw_target = /dev/stdout\ndata_format = ascii\nascii_max_range = 1000\nbar_delimiter = 59\n\
         frame_delimiter = 10\nchannels = mono\nmono_option = average\n[smoothing]\nnoise_reduction = 20\n"
    )
}

/// Bars rise from the space row: bass in the middle of the board, treble out at both ends (as the
/// shell's visualizer mirrors it). Unlit keys keep a faint glow, the side bars breathe with the bass
/// and the logo flashes on kicks. After QUIET_S of quiet the board eases back to the still look.
struct Music {
    child: Child,
    out: ChildStdout,
    buf: Vec<u8>,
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
const FLOOR: f64 = 0.15; // an unlit key: a faint glow (~2 % of full light), far below any bar key
const BAR_MIN: f64 = 0.65; // the dimmest key that counts as part of a bar
const LIT_FROM: f64 = 0.15; // how much of a key the bar must cover to light it
const CAP_V: f64 = 0.8; // the falling peak marker
const CAP_FALL: f64 = 0.55; // marker fall, in full heights per second
const ATTACK_S: f64 = 0.035; // a bar jumps up this fast
const DECAY_S: f64 = 0.16; // and sinks this fast
const QUIET_S: f64 = 3.0; // this long without sound before the still look comes back (song breaks don't count)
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
                        // reaching high up the board; when more than FILL_CEIL of the bottom three rows' keys are lit, or
                        // the bars sit pinned at the top, it eases down instead.
const TOP_LOW: f64 = 4.5; // rows (of 6) the tallest bars should keep reaching
const TOP_HIGH: f64 = 5.8; // pinned at the top past this: ease down a little
const TOP_FALL_S: f64 = 1.0; // how long a tall hit counts
const FILL_CEIL: f64 = 0.5; // bottom three rows more lit than this: too full
const FILL_AVG_S: f64 = 0.5; // the fill is averaged over this long, so single hits don't steer it
const STEER_DOWN: f64 = 1.4; // per second, per unit of error
const STEER_UP: f64 = 1.2;
const GAIN_START: f64 = 0.5; // about where typical music settles: no flood on the first notes
const GAIN_RANGE: (f64, f64) = (0.25, 6.0);

impl Music {
    fn start(p: &Paths, pos: &[(f64, usize)]) -> std::io::Result<Music> {
        fs::write(&p.cava_conf, cava_conf())?;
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
        let band: Vec<usize> = pos.iter().map(|&(x, _)| band_of(x)).collect();
        let lower =
            (0..NKEYS).map(|i| (band[i], (NROWS - 1 - pos[i].1) as f64)).filter(|&(_, row)| row < 3.0).collect();
        Ok(Music {
            child,
            out,
            buf: Vec::new(),
            lv: [0.0; BANDS],
            loudest: 0.3,
            cap: [0.0; BANDS],
            slow: [0.0; BANDS],
            gain: GAIN_START,
            fill: 0.0,
            top: TOP_LOW,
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

    /// Advance the levels; false once the board has eased fully back to the still look.
    fn step(&mut self, bars: Option<[f64; BANDS]>) -> bool {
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
        let lit = self.lower.iter().filter(|&&(b, row)| self.height(b) - row >= LIT_FROM).count();
        let now_fill = lit as f64 / self.lower.len() as f64;
        self.fill += (now_fill - self.fill) * ease(FILL_AVG_S);
        let tallest = (0..BANDS).map(|b| self.height(b)).fold(0.0, f64::max);
        self.top = if tallest > self.top { tallest } else { self.top + (tallest - self.top) * ease(TOP_FALL_S) };
        if self.fill > FILL_CEIL {
            self.gain *= (-STEER_DOWN * (self.fill - FILL_CEIL) * 2.0 * dt).exp();
        } else if self.top < TOP_LOW {
            self.gain *= (STEER_UP * (TOP_LOW - self.top) / NROWS as f64 * dt).exp();
        } else if self.top > TOP_HIGH {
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
            if self.loud_at.is_some_and(|t| now.duration_since(t).as_secs_f64() < QUIET_S) { 1.0 } else { 0.0 };
        self.mix += (target - self.mix) * ease(if target > 0.0 { 0.12 } else { FADE_S });
        if self.mix < 0.002 && target == 0.0 {
            self.mix = 0.0;
            self.lv = [0.0; BANDS];
            self.cap = [0.0; BANDS];
            return false;
        }
        true
    }

    /// hues: per-LED colours for the bars; still: the frame to blend with.
    fn frame(&self, pos: &[(f64, usize)], hues: &[Hs], still: &[Rgb]) -> Vec<Rgb> {
        let bar_v = 0.3 + 0.7 * self.bass;
        let logo_v = 0.25 + 0.75 * self.kick;
        (0..NLED)
            .map(|i| {
                let hs = hues[i];
                let v = if i < NKEYS {
                    let b = self.band[i];
                    let row = (NROWS - 1 - pos[i].1) as f64; // 0 = space row
                    let h = self.height(b);
                    let lit = (h - row).clamp(0.0, 1.0);
                    let cap = Self::rows(self.cap[b]);
                    // a key is either part of a bar or background, never in between
                    let on = lit >= LIT_FROM;
                    let mut v = if on { BAR_MIN + (1.0 - BAR_MIN) * lit } else { FLOOR };
                    if on && h < row + 1.0 {
                        v = 1.0; // the bar's tip: the brightest key
                    } else if !on && cap > row && cap <= row + 1.0 && cap > h + 0.2 {
                        v = v.max(CAP_V); // the falling peak marker, above the bar
                    }
                    v
                } else if LOGO.contains(&i) {
                    logo_v
                } else {
                    bar_v
                };
                let (m, w) = (lin(hs, v), still[i]);
                [0, 1, 2].map(|k| w[k] + (m[k] - w[k]) * self.mix)
            })
            .collect()
    }
}

// ── daemon ───────────────────────────────────────────────────────────────────
fn daemon_pid(p: &Paths) -> Option<i32> {
    let pid: i32 = fs::read_to_string(&p.pidfile).ok()?.trim().parse().ok()?;
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?; // not a recycled pid
    (comm.trim() == "crush80" && pid != std::process::id() as i32).then_some(pid)
}

/// Sleep up to `d`, waking early on a poke or a stop.
fn nap(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end && !POKE.load(Ordering::SeqCst) && !QUIT.load(Ordering::SeqCst) {
        std::thread::sleep((end - Instant::now()).min(Duration::from_millis(50)));
    }
}

/// The wallpaper looks, worked out once per palette.
struct WallCache {
    pal: Option<Palette>,
    still: Vec<Rgb>,     // the still gradient
    music_hues: Vec<Hs>, // bar colours: source at the bottom, tertiary at the top
}

fn daemon(p: &Paths) -> i32 {
    if daemon_pid(p).is_some() {
        eprintln!("crush80: daemon already running");
        return 0;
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
    let mut flags = read_flags(p);
    let mut pal = palette(p);
    let mut seen: Option<(Option<SystemTime>, Option<SystemTime>)> = None;
    let mut wall = WallCache { pal: None, still: vec![], music_hues: vec![] };
    let (mut next_try, mut next_check, mut next_stat) = (t0, t0, t0);
    let (mut frames, mut fps, mut fps_at) = (0u32, 0.0f64, t0);
    let mut state = String::new();
    // the user's own lighting level: survives reconnects (memory) and restarts (file)
    let mut user_level: Option<u8> = fs::read_to_string(&p.level).ok().and_then(|s| s.trim().parse().ok());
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
            // settings / wallpaper changed?
            next_stat = now + Duration::from_secs(1);
            let m = (mtime(&p.flags), mtime(&p.colors));
            if poked || seen != Some(m) {
                let new_pal = palette(p);
                if let Some(b) = board.as_mut() {
                    if seen.is_some() && new_pal != pal {
                        b.stock_due = true;
                    }
                }
                POKE.store(false, Ordering::SeqCst);
                seen = Some(m);
                flags = read_flags(p);
                pal = new_pal;
            }
        }
        if wall.pal.as_ref() != Some(&pal) {
            wall.still = wall_hues(&pal, &pos, false).iter().map(|&h| lin(h, 1.0)).collect();
            wall.music_hues = wall_hues(&pal, &pos, true);
            wall.pal = Some(pal.clone());
        }

        let want_music = flags.lights == Lights::Music;
        if want_music && music.is_none() {
            match Music::start(p, &pos) {
                Ok(m) => music = Some(m),
                Err(e) => {
                    status(format!("cava won't start: {e}"));
                    nap(Duration::from_secs(5));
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
                    None => nap(Duration::from_millis(500)),
                }
                continue;
            }
            match node().map(|n| Board::open(&n, user_level)) {
                Some(Ok(b)) if b.direct => {
                    eprintln!("crush80: keyboard connected (direct mode, firmware gamma {})", b.gamma);
                    board = Some(b);
                }
                Some(Ok(_)) => {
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
            if flags.lights == Lights::Off {
                if b.mask != 0 {
                    b.set_mask(0)?;
                    let level = b.user_level;
                    b.x(&[0x07, 3, 1, level])?;
                    b.bright = level;
                }
                b.last = None; // turning back on resends everything
                status("off: keyboard's own effect".into());
                nap(Duration::from_millis(500));
                return Ok(());
            }
            if b.stock_due {
                b.stock_colour(&pal)?;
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
                playing = m.step(bars);
            }
            let rainbow: Option<(Vec<Hs>, Vec<Rgb>)> = flags.rgb.then(|| {
                let h = rainbow_hues(&pos, now.duration_since(t0).as_secs_f64());
                let s = h.iter().map(|&x| lin(x, 1.0)).collect();
                (h, s)
            });
            let (bar_hues, still): (&[Hs], &[Rgb]) = match &rainbow {
                Some((h, s)) => (h, s),
                None => (&wall.music_hues, &wall.still),
            };
            let data = match (&music, playing) {
                (Some(m), true) => to_bytes(&m.frame(&pos, bar_hues, still), b.gamma, b.bright, flags.level),
                _ => to_bytes(still, b.gamma, b.bright, flags.level),
            };
            if b.last.as_ref() != Some(&data) {
                b.frame(data)?;
            }
            if b.mask != 3 {
                b.set_mask(3)?;
            }

            let look = format!(
                "{}, brightness {}%",
                if flags.rgb { "rgb".to_string() } else { format!("wallpaper {}", pal.hex) },
                (flags.level * 100.0).round()
            );
            if playing {
                frames += 1;
                let el = now.duration_since(fps_at).as_secs_f64();
                if el >= 2.0 {
                    fps = frames as f64 / el;
                    frames = 0;
                    fps_at = now;
                }
                let (g, f, t) = music.as_ref().map(|m| (m.gain, m.fill, m.top)).unwrap_or((1.0, 0.0, 0.0));
                status(format!(
                    "music, {look}: playing at {fps:.0} fps, gain {g:.2}, tallest bars {t:.1}/6 rows, lower rows {:.0}% lit",
                    f * 100.0
                ));
            } else {
                frames = 0;
                fps_at = now;
                status(format!("{}, {look}", if music.is_some() { "music (quiet)" } else { "still" }));
                let pace = Duration::from_secs_f64(1.0 / RAINBOW_FPS).saturating_sub(now.elapsed());
                match &music {
                    None if flags.rgb => nap(pace),
                    None => nap(Duration::from_secs(1)), // static: wake on a poke or once a second
                    Some(m) if flags.rgb && m.settled() => nap(pace),
                    _ => {}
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
                nap(Duration::from_secs(1));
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
        let _ = b.set_mask(0); // hand the board back to its own (wallpaper-hued) effect
        let level = b.user_level;
        let _ = b.x(&[0x07, 3, 1, level]); // and its own brightness
    }
    let _ = fs::remove_file(&p.pidfile);
    let _ = fs::remove_file(&p.status);
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let p = paths();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let arg = args.get(2).map(String::as_str).unwrap_or("");
    let code = match (cmd, arg) {
        ("daemon", _) => daemon(&p),
        ("lights", "still" | "music" | "off") => poke(&p, Some(("kbdLights", arg.into()))),
        ("colors", "wall" | "rgb") => poke(&p, Some(("kbdColors", arg.into()))),
        ("brightness", _) if arg.parse::<u32>().is_ok_and(|n| (5..=100).contains(&n)) => {
            poke(&p, Some(("kbdBrightness", arg.parse::<u32>().unwrap().into())))
        }
        ("wall", _) => poke(&p, None),
        ("status", _) => {
            let f = read_flags(&p);
            println!(
                "settings: lights {}, colors {}, brightness {:.0}%",
                f.lights.name(),
                if f.rgb { "rgb" } else { "wall" },
                f.level * 100.0
            );
            match daemon_pid(&p) {
                Some(_) => println!(
                    "daemon: {}",
                    fs::read_to_string(&p.status).map(|s| s.trim().to_string()).unwrap_or_else(|_| "running".into())
                ),
                None => println!("daemon: not running (systemctl --user start crush80)"),
            }
            0
        }
        ("" | "-h" | "--help" | "help", _) => {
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

/// Save a setting (if any) and tell the daemon to look again.
fn poke(p: &Paths, set: Option<(&str, serde_json::Value)>) -> i32 {
    let saved = set.is_some();
    if let Some((k, v)) = set {
        if let Err(e) = write_flag(p, k, v) {
            eprintln!("crush80: can't write {}: {e}", p.flags);
            return 1;
        }
    }
    match daemon_pid(p) {
        Some(pid) => unsafe {
            libc::kill(pid, libc::SIGUSR1);
        },
        None if saved => eprintln!("crush80: saved; the daemon isn't running (systemctl --user start crush80)"),
        None => {}
    }
    0
}
