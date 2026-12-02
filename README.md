# Crush80 Reboot Pro: custom firmware (V0106 + direct-mode RGB)

Host control of every LED the stock firmware drives: keys (LEDs 0–91) and side bar + logo (92–108), each
group switchable between host colours and the stock effect. It is a binary patch of the stock V0106
firmware (Evision, Telink TLSR9511); everything else stays stock. The patch sites, stubs and protocol are
described in `scripts/build_patch.py`.

Unofficial and not affiliated with Wobkey, Evision or Telink. Flashing modified firmware can leave the keyboard
unusable; you do it at your own risk. No firmware images are included here.

## Setup
Nothing from the vendor is in this repository. Put these in place first (all paths are git-ignored):
- `images/keyboard_V0106.bin`: the stock V0106 keyboard image (122,196 B, SHA-256 `39d57309ec3451b5…`). Extract it
  from the vendor's V0106 updater: `python3 -I scripts/extract_image.py USB_OTA.exe images/keyboard_V0106.bin`.
  The patch only applies to this exact image; `build_patch.py` checks it byte for byte.
- For the emulator test and decompiles only: Ghidra 12.2 in `tools/ghidra_12.2_PUBLIC/` and a JDK 25 in
  `tools/jdk-25*/`. `scripts/decompile.sh` applies the three Sleigh fixes this chip needs (`patch_sleigh.py`).
  `images/dongle_V0101.bin` (the dongle image) is only used by `decompile.sh`.
- Python 3 (stdlib only) and Linux hidraw access to the keyboard (`host/60-crush80.rules` grants it).

## Use
```
python3 -I scripts/per_key.py info                     # patch version, which groups are direct
python3 -I scripts/per_key.py fill 00ffff              # all 109 LEDs one colour (add keys|side to limit)
python3 -I scripts/per_key.py set 0=ff0000 92-108=0000ff
python3 -I scripts/per_key.py walk 92-108              # one LED at a time, prints its number
python3 -I scripts/per_key.py off                      # back to the stock effect (off keys|side for one group)
```
Works on the cable and the 2.4 GHz dongle. Colours go through a gamma 2.2 table in the firmware (send normal
colour values, no host gamma), then scale with the keyboard's brightness. Nothing is saved
to flash: a power cycle returns everything to stock. v3.3 adds a 16-colour palette and packed frames (4-bit
index per LED, 56 LEDs a report), so a whole frame takes 2 reports instead of 13; the daemon uses them over the
dongle, which carries one report per radio round trip. Protocol: the docstring of `scripts/build_patch.py`.

## Lights daemon (`host/`)
`crush80`, a small Rust daemon, drives the keys from the desktop on its own (no shell or rice needed). Colours
come from any theme file, JSON or plain `name = #hex` lines (pywal's `~/.cache/wal/colors.json` by default, so
they follow the wallpaper), your own colours or a rainbow. At rest the board shows a gradient, a drifting wave,
a slow breath or one colour; with music on it plays whatever sound is on (bars, columns or a whole-board pulse) and settles back
when it stops. Optional typing effects (glow, ripple) and an idle fade read the keyboard's key presses. It is
the only program that talks to the board while it runs, so stop it before flashing or running `per_key.py`.
```
host/install.sh                    # build, install ~/.local/bin/crush80 + a launcher entry, run it as a systemd user service
host/install.sh --remove           # stop and remove it
crush80                            # settings and a live picture of the board, in the terminal (also `crush80 tui`);
                                   # colours are picked from your wallpaper's palette or a spectrum, no codes needed
crush80 window                     # the same in a new terminal window ($TERMINAL, else ghostty); the launcher entry runs this
crush80 status                     # what it is doing; while music plays: frame rate, sensitivity, bar heights
crush80 toggle                     # music on/off (bind it to a key)
crush80 lights still|music|off
crush80 colors theme|custom|rainbow
crush80 brightness 5-100
crush80 set still wave             # any setting; `crush80 config` lists them all with what they take
systemctl --user stop crush80      # before flashing; start it again afterwards
```
Settings live in `~/.config/crush80/config` (written with comments on first run; edit them in `crush80`,
by hand or with `crush80 set`, the daemon notices within a second). Typing effects and the idle fade need the optional
`host/61-crush80-keys.rules` (lets your session read this keyboard's key presses; install.sh prints the
command). While running it holds the board's lighting level at 9 and does brightness in the colours, then
puts your level back when it stops. The music tuning values sit at the top of the music section in
`host/src/main.rs`.

## Build, test, flash
```
python3 -I scripts/build_patch.py           # images/keyboard_V0106.bin -> build/keyboard_V0106_direct.bin
scripts/mocktest.sh                         # Ghidra emulator: stock vs patched + independently computed expected output
python3 -I scripts/via_backup.py save backups/<name>.json          # keymap + lighting, read-only
python3 -I scripts/flash.py build/keyboard_V0106_direct.bin --backup backups/<name>.json          # dry run
python3 -I scripts/flash.py build/keyboard_V0106_direct.bin --backup backups/<name>.json --flash  # asks FLASH
python3 -I scripts/via_backup.py restore backups/<name>.json --apply --save-lighting
```
Flash on the cable with the dongle unplugged. Every OTA flash resets the Fn-row keys and hue/saturation, so
always restore afterwards. Back to stock: the same commands with `images/keyboard_V0106.bin`; back to v3.2:
`build/keyboard_V0106_direct_v3.2.bin` (built from the v3.2 `build_patch.py`, git `53f576e`).

## Safety rules
- No SWS debugger is available: a firmware that crashes before USB starts cannot be recovered. The patch
  therefore runs no new code before `main` and writes nothing to flash.
- Never write to USB interface 3 (usage page 0xFF1C). Never write flash at 0xFE000 and above (factory
  calibration and Bluetooth MAC); OTA only writes 0x40000–0x7FFFF.
- `flash.py` refuses images that are not stock V0106 or the current build, and boards it does not recognise.

## Layout
| Path | What |
|---|---|
| `images/` (not in git) | stock keyboard V0106 and dongle V0101 images |
| `build/keyboard_V0106_direct.bin` (not in git) | the patched firmware `build_patch.py` writes |
| `scripts/build_patch.py` | the patch (sites, stubs, protocol in its docstring) |
| `scripts/per_key.py`, `via_backup.py`, `flash.py` | host control, keymap backup, flasher with checks |
| `scripts/ota.py` | the USB OTA transfer `flash.py` uses (protocol in its docstring) |
| `scripts/decompile.sh`, `patch_sleigh.py`, `ghidra/` | Ghidra 12.2 setup and decompiles in `decomp/` |
| `scripts/mocktest.sh`, `mock/` | emulator comparison of stock and patched |
| `backups/` (not in git) | keymap backups |
| `host/` | the `crush80` lights daemon (Rust), its systemd unit, udev rule and `install.sh` |

## Status
v3.3 flashed 2026-12-02 (CRC 0x819CC6A8) through our own `ota.py`: keymap restored (all 512 keys read back), palette
and packed frames checked on the LEDs over cable and dongle (a red control, then 16-colour stripes). Dongle, daemon,
music at cava's 45 fps: 1.7-2.0 reports a frame for bars, 1.3-1.4 for pulse, against about 5-6 partial chunks on v3.2
(the 2.4 GHz link takes one report at a time, 7-25 ms each depending on how long since it connected). Cable: the
daemon writes a whole frame before reading the echoes, 15-16 ms a full RGB frame (63-67/s) against 26-28 ms.
v3.2 flashed 2026-11-29 (CRC 0xD9B507ED): gamma 2.2 on host colours, keymap restored, 300 full frames at 36 fps
on the cable with no errors. Host colours apply only to the regular frame. Blanking for lights-off, power-off and
sleep, and the indicator blinks, stay stock. Checked on v3.1, same frame path: 2.4 GHz full frame in 78 ms (about
13 fps); sleep blanks the LEDs and the colours return on wake. LEDs 92-97 left side bar, 98-103 right side bar,
104-108 logo (5 LEDs). Earlier builds: 0x43EB38B4 lit host colours over the blanks and could hang if sleep started
mid-frame; 0x9DD57EFC had no gamma.

## Credits
- [Desz01ate/Wobkey_Crush_80_Patched_Firmware](https://github.com/Desz01ate/Wobkey_Crush_80_Patched_Firmware):
  independent analysis of the same firmware, its per-key notes and hardware-tested OTA flasher. `scripts/ota.py`
  is a separate implementation; its packets were checked byte for byte against that flasher's before use.
- [ritwick7/crush80-zmk](https://gitlab.com/ritwick7/crush80-zmk): hardware notes (MCU, LED chain, matrix pins).

## License
MIT, see `LICENSE`. This covers the code here only, not the vendor firmware it patches.
