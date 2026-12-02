#!/bin/sh
# Build the crush80 lights daemon and run it as a systemd user service.
#   ./install.sh            build, install ~/.local/bin/crush80, the crush80.service user unit and a launcher
#                           entry for `crush80 tui`, then (re)start the daemon
#   ./install.sh --remove   stop it and remove all three
# The udev rules (access to the keyboard without root) need sudo once; the script prints the commands.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin/crush80"
unit="$HOME/.config/systemd/user/crush80.service"
app="${XDG_DATA_HOME:-$HOME/.local/share}/applications/crush80.desktop"

if [ "${1:-}" = --remove ]; then
    systemctl --user disable --now crush80.service 2>/dev/null || true
    rm -f "$bin" "$unit" "$app"
    systemctl --user daemon-reload
    echo "crush80 removed (the udev rule in /etc/udev/rules.d stays; delete it with sudo if you want)"
    exit 0
fi

command -v cargo >/dev/null || { echo "cargo isn't installed (sudo pacman -S rust)" >&2; exit 1; }
command -v cava >/dev/null || echo "note: cava isn't installed, so the music mode won't run (sudo pacman -S cava)" >&2

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
CARGO_TARGET_DIR="$tmp" cargo build -q --release --manifest-path "$here/Cargo.toml"
install -Dm755 "$tmp/release/crush80" "$bin"
install -Dm644 "$here/crush80.service" "$unit"
install -Dm644 "$here/crush80.desktop" "$app" # opens `crush80 tui` in $TERMINAL (else ghostty)
systemctl --user daemon-reload
systemctl --user enable crush80.service >/dev/null 2>&1
systemctl --user restart crush80.service
echo "crush80 installed and running: $bin (crush80 status)"

if [ ! -e /etc/udev/rules.d/60-crush80.rules ]; then
    echo "one more step, so it can reach the keyboard:"
    echo "  sudo install -m644 '$here/60-crush80.rules' /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger"
fi
if [ ! -e /etc/udev/rules.d/61-crush80-keys.rules ]; then
    echo "optional, for typing effects and idle fade (lets it read this keyboard's key presses):"
    echo "  sudo install -m644 '$here/61-crush80-keys.rules' /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger"
fi
echo "settings: crush80 tui (or Crush80 Keyboard in your app launcher), or ~/.config/crush80/config"
