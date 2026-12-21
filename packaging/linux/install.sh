#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

BIN_DIR="/usr/local/bin"
HELPER_DIR="/usr/lib/mghub"
POLKIT_DIR="/usr/share/polkit-1/actions"
APPS_DIR="/usr/share/applications"
ICON_DIR="/usr/share/icons/hicolor/scalable/apps"

usage() {
    cat <<'EOF'
Usage: ./packaging/linux/install.sh [--uninstall]

Builds mghub and the firewall helper, then installs:
  /usr/local/bin/mghub
  /usr/lib/mghub/mghub-firewall-helper
  /usr/share/polkit-1/actions/dev.mghub.Linux.policy
  /usr/share/applications/dev.mghub.Linux.desktop
  /usr/share/icons/hicolor/scalable/apps/dev.mghub.Linux.svg

Options:
  --uninstall   Remove the installed app, helper, policy, desktop entry and icon
  -h, --help    Show this help
EOF
}

if [[ ${EUID:-$(id -u)} -eq 0 ]]; then
    SUDO=()
elif command -v sudo >/dev/null 2>&1; then
    SUDO=(sudo)
else
    echo "error: run as root or install sudo" >&2
    exit 1
fi

refresh_caches() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        "${SUDO[@]}" update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        "${SUDO[@]}" gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
    fi
}

uninstall() {
    "${SUDO[@]}" rm -f \
        "$BIN_DIR/mghub" \
        "$HELPER_DIR/mghub-firewall-helper" \
        "$POLKIT_DIR/dev.mghub.Linux.policy" \
        "$APPS_DIR/dev.mghub.Linux.desktop" \
        "$ICON_DIR/dev.mghub.Linux.svg"
    "${SUDO[@]}" rmdir "$HELPER_DIR" >/dev/null 2>&1 || true
    refresh_caches
    echo "Removed mghub. User data in ~/.local/share/mghub and firewall settings were left untouched."
}

case "${1:-}" in
    --uninstall)
        uninstall
        exit 0
        ;;
    -h|--help)
        usage
        exit 0
        ;;
    "")
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo is required to build mghub" >&2
    exit 1
fi

echo "Building mghub (release)…"
cargo build --release --manifest-path "$REPO_ROOT/core/Cargo.toml" \
    -p mghub-linux -p mghub-firewall-helper

echo "Installing system files (sudo may ask for your password)…"
"${SUDO[@]}" install -Dm755 "$REPO_ROOT/core/target/release/mghub" "$BIN_DIR/mghub"
"${SUDO[@]}" install -Dm755 "$REPO_ROOT/core/target/release/mghub-firewall-helper" \
    "$HELPER_DIR/mghub-firewall-helper"
"${SUDO[@]}" install -Dm644 "$SCRIPT_DIR/dev.mghub.Linux.policy" \
    "$POLKIT_DIR/dev.mghub.Linux.policy"
"${SUDO[@]}" install -Dm644 "$SCRIPT_DIR/dev.mghub.Linux.desktop" \
    "$APPS_DIR/dev.mghub.Linux.desktop"
"${SUDO[@]}" install -Dm644 "$SCRIPT_DIR/dev.mghub.Linux.svg" \
    "$ICON_DIR/dev.mghub.Linux.svg"
refresh_caches

echo "Installed. Launch mghub from your application menu, or run: mghub"
