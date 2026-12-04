#!/usr/bin/env bash
# Installs what building the Hermes desktop client needs, on Debian, Ubuntu, Fedora and Arch (and
# systems based on them), then says what is still missing. Run it once before the first build:
#
#   bash crates/hermes-gui/linux/build-deps.sh
#   cargo build --release -p hermes-gui
#
# It asks for sudo when it is not run as root. Rust itself comes from rustup, not from here.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)

# The libraries the build links, plus a C compiler, CMake (Opus), clang (bindgen, for PipeWire),
# NASM (OpenH264's assembly: without it screen sharing builds and works, but encodes about 3.5
# times slower) and,
# for running Hermes rather than building it, appindicator (the tray icon) and FFmpeg (videos and
# sound files in the chat). libxdo, in CI's lists, is no longer used.
apt_pkgs=(build-essential cmake pkg-config curl git clang nasm
    libasound2-dev libgtk-3-dev libayatana-appindicator3-dev
    libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev libwayland-dev libx11-xcb-dev
    libpipewire-0.3-dev libspa-0.2-dev ffmpeg)
# ffmpeg-free is Fedora's own FFmpeg. RPM Fusion's ffmpeg plays more video formats.
dnf_pkgs=(gcc gcc-c++ make cmake pkgconf-pkg-config curl git clang clang-devel nasm
    alsa-lib-devel gtk3-devel libayatana-appindicator-gtk3
    libxkbcommon-x11-devel fontconfig-devel freetype-devel wayland-devel libX11-devel libxcb-devel
    pipewire-devel ffmpeg-free)
pacman_pkgs=(base-devel cmake curl git clang nasm
    alsa-lib gtk3 libayatana-appindicator
    libxkbcommon-x11 fontconfig freetype2 wayland libx11 libxcb
    libpipewire ffmpeg)

if [ ! -r /etc/os-release ]; then
    echo "Cannot tell which Linux this is (no /etc/os-release)." >&2
    exit 1
fi
. /etc/os-release
family=""
for id in ${ID:-} ${ID_LIKE:-}; do
    case "$id" in
        debian | ubuntu) family=apt ;;
        fedora) family=dnf ;;
        arch) family=pacman ;;
    esac
    [ -n "$family" ] && break
done

sudo=""
if [ "$(id -u)" -ne 0 ]; then
    if ! command -v sudo >/dev/null 2>&1; then
        echo "Run this as root, or install sudo first." >&2
        exit 1
    fi
    sudo=sudo
fi

case "$family" in
    apt)
        $sudo apt-get update
        $sudo apt-get install "${apt_pkgs[@]}"
        ;;
    dnf)
        $sudo dnf install "${dnf_pkgs[@]}"
        ;;
    pacman)
        # Arch has no partial upgrades: when this fails with "404", run `sudo pacman -Syu` first.
        $sudo pacman -S --needed "${pacman_pkgs[@]}"
        ;;
    *)
        echo "${PRETTY_NAME:-This Linux} is not Debian, Ubuntu, Fedora or Arch (or based on one)." >&2
        echo "Install the same packages by hand; the lists are at the top of $0." >&2
        exit 1
        ;;
esac

echo
todo=0

# PipeWire before 1.0 (Ubuntu 22.04, Debian 12): the pipewire crate needs newer headers. Ubuntu
# 24.04's are used while the program still runs on the older library.
if ! pkg-config --atleast-version=1.0 libpipewire-0.3; then
    if [ "$family" = apt ] && [ "$(uname -m)" = x86_64 ]; then
        dir="${XDG_CACHE_HOME:-$HOME/.cache}/hermes-pipewire-headers"
        pc=$(bash "$here/pipewire-headers.sh" "$dir")
        echo "This system's PipeWire is older than 1.0. Newer headers are in $dir."
        echo "Build with them (in every new terminal, before cargo build):"
        echo "  export PKG_CONFIG_PATH=$pc"
    else
        echo "This system's PipeWire is older than 1.0; Hermes needs at least 1.0's headers."
    fi
    todo=1
fi

# Rust: the workspace's rust-version or newer.
need=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$repo/Cargo.toml")
have=$(rustc --version 2>/dev/null | awk '{print $2}' || true)
if [ -z "$have" ]; then
    echo "Rust is not installed. Install it with rustup (https://rustup.rs):"
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    echo "then open a new terminal."
    todo=1
elif [ "$(printf '%s\n%s\n' "$need" "$have" | sort -V | head -n1)" != "$need" ]; then
    echo "Rust $have is older than the $need Hermes needs. Update it with: rustup update"
    echo "(If rustc came from the system's packages, install rustup instead: https://rustup.rs)"
    todo=1
fi

if [ "$todo" -eq 0 ]; then
    echo "Everything is installed. Build with:"
    echo "  cargo build --release -p hermes-gui"
fi
