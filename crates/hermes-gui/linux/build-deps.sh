#!/usr/bin/env bash
# Installs what building the Hermes desktop client needs on this system, on Debian, Ubuntu, Fedora
# and Arch (and systems based on them). It looks first and installs only what is missing, without
# recommended or weak extras; things for running Hermes rather than building it are asked about.
# To build without installing anything on the system, use ./build-linux.sh (a container) instead.
#
#   bash crates/hermes-gui/linux/build-deps.sh             asks, then installs what is missing
#   bash crates/hermes-gui/linux/build-deps.sh --check     only says what is missing
#   bash crates/hermes-gui/linux/build-deps.sh --minimal   only what the build needs, no questions
#   bash crates/hermes-gui/linux/build-deps.sh --yes       the build's needs and NASM, no questions
#
# It asks for sudo when it is not run as root. Rust itself comes from rustup, not from here.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)

check=0
minimal=0
yes=0
for arg in "$@"; do
    case "$arg" in
        --check) check=1 ;;
        --minimal) minimal=1 ;;
        --yes | -y) yes=1 ;;
        -h | --help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "Unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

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
if [ -z "$family" ]; then
    echo "${PRETTY_NAME:-This Linux} is not Debian, Ubuntu, Fedora or Arch (or based on one)." >&2
    echo "Build in a container with ./build-linux.sh, or install the packages by hand: the" >&2
    echo "pkg-config modules and programs this script looks for are listed in $0." >&2
    exit 1
fi

# One package per family: apt, dnf, pacman.
pkg() {
    case "$family" in
        apt) echo "$1" ;;
        dnf) echo "$2" ;;
        pacman) echo "$3" ;;
    esac
}

# Whether the package manager has a package installed.
installed() {
    case "$family" in
        apt) dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q 'ok installed' ;;
        dnf) rpm -q "$1" >/dev/null 2>&1 ;;
        pacman) pacman -Q "$1" >/dev/null 2>&1 ;;
    esac
}

have_cmd() { command -v "$1" >/dev/null 2>&1; }
have_lib() { ldconfig -p 2>/dev/null | grep -qE "$1"; }
have_module() { have_cmd pkg-config && pkg-config --exists "$1"; }

# What is missing, as package names and one line each on why.
needed=()
reasons=()
want() {
    local package="$1" why="$2" p
    for p in $package; do
        installed "$p" && continue
        case " ${needed[*]:-} " in *" $p "*) continue ;; esac
        needed+=("$p")
        reasons+=("$p: $why")
    done
}

# The build's needs. Keep in step with build.rs, the Containerfile and the CI lists.
have_cmd cc && have_cmd c++ && have_cmd make \
    || want "$(pkg build-essential 'gcc gcc-c++ make' 'gcc make')" "C and C++ compiler (Opus, OpenH264)"
have_cmd cmake || want cmake "builds Opus"
have_cmd pkg-config || want "$(pkg pkg-config pkgconf-pkg-config pkgconf)" "finds the system libraries"
# bindgen loads libclang to read PipeWire's headers.
have_lib 'libclang(-[0-9.]+)?\.so' && have_cmd clang || want clang "reads PipeWire's headers (bindgen)"
module() {
    have_module "$1" || want "$(pkg "$2" "$3" "$4")" "$5"
}
module alsa libasound2-dev alsa-lib-devel alsa-lib "sound (ALSA)"
module gtk+-3.0 libgtk-3-dev gtk3-devel gtk3 "the tray icon's menu"
module xkbcommon-x11 libxkbcommon-x11-dev libxkbcommon-x11-devel libxkbcommon-x11 "keyboard input"
module fontconfig libfontconfig-dev fontconfig-devel fontconfig "fonts"
module freetype2 libfreetype-dev freetype-devel freetype2 "fonts"
module wayland-client libwayland-dev wayland-devel wayland "Wayland windows"
module x11-xcb libx11-xcb-dev libX11-devel libx11 "X11 windows"
module libpipewire-0.3 libpipewire-0.3-dev pipewire-devel libpipewire "screen sharing and its sound"
module libspa-0.2 libspa-0.2-dev pipewire-devel libpipewire "screen sharing and its sound"
required=${#needed[@]}

# NASM: without it OpenH264 still builds, but screen sharing encodes about 3.5 times slower.
nasm_pkg=""
have_cmd nasm || installed nasm || nasm_pkg=nasm
# For running Hermes, not for building it.
ffmpeg_pkg=""
have_cmd ffmpeg || installed "$(pkg ffmpeg ffmpeg-free ffmpeg)" || ffmpeg_pkg=$(pkg ffmpeg ffmpeg-free ffmpeg)
tray_pkg=""
have_lib 'lib(ayatana-)?appindicator3\.so' \
    || tray_pkg=$(pkg libayatana-appindicator3-1 libayatana-appindicator-gtk3 libayatana-appindicator)

# The PipeWire headers this checkout builds with: the system's, or those build-deps.sh fetched.
config="$repo/.cargo/config.toml"
configured=""
if [ -f "$config" ]; then
    configured=$(sed -n 's/^PKG_CONFIG_PATH = { value = "\(.*\)", force = false }$/\1/p' "$config")
fi
pipewire_ok() {
    have_cmd pkg-config && PKG_CONFIG_PATH="${configured:-${PKG_CONFIG_PATH:-}}" \
        pkg-config --atleast-version=1.0 libpipewire-0.3
}

if [ "$check" -eq 1 ]; then
    status=0
    if [ "$required" -gt 0 ]; then
        echo "Missing for the build:"
        printf '  %s\n' "${reasons[@]}"
        status=1
    elif ! pipewire_ok; then
        echo "This system's PipeWire is older than 1.0; running this script without --check fetches newer headers."
        status=1
    fi
    [ -n "$nasm_pkg" ] && echo "Recommended: nasm (without it screen sharing encodes about 3.5 times slower)"
    [ -n "$ffmpeg_pkg" ] && echo "For running Hermes: $ffmpeg_pkg (videos and sounds in the chat)"
    [ -n "$tray_pkg" ] && echo "For running Hermes: $tray_pkg (the tray icon)"
    [ "$status" -eq 0 ] && echo "Everything the build needs is installed."
    exit "$status"
fi

# Yes or no from the terminal; the default when there is none to ask.
ask() {
    local question="$1" default="$2" answer
    if [ ! -t 0 ]; then
        [ "$default" = y ]
        return
    fi
    if [ "$default" = y ]; then
        read -r -p "$question [Y/n] " answer
        case "$answer" in [nN]*) return 1 ;; *) return 0 ;; esac
    fi
    read -r -p "$question [y/N] " answer
    case "$answer" in [yY]*) return 0 ;; *) return 1 ;; esac
}

if [ "$minimal" -eq 0 ]; then
    if [ -n "$nasm_pkg" ] && { [ "$yes" -eq 1 ] || ask "Install NASM? Without it screen sharing encodes about 3.5 times slower." y; }; then
        needed+=(nasm)
        reasons+=("nasm: fast screen-share encoding")
    fi
    if [ "$yes" -eq 0 ]; then
        if [ -n "$ffmpeg_pkg" ] && ask "Install $ffmpeg_pkg? Hermes uses it at run time for videos and sounds in the chat." n; then
            needed+=("$ffmpeg_pkg")
            reasons+=("$ffmpeg_pkg: videos and sounds in the chat")
        fi
        if [ -n "$tray_pkg" ] && ask "Install $tray_pkg? Hermes uses it at run time for the tray icon." n; then
            needed+=("$tray_pkg")
            reasons+=("$tray_pkg: the tray icon")
        fi
    fi
fi

sudo=""
if [ "$(id -u)" -ne 0 ]; then
    if ! have_cmd sudo; then
        echo "Run this as root, or install sudo first." >&2
        exit 1
    fi
    sudo=sudo
fi

install() {
    local assume=()
    [ "$yes" -eq 1 ] && assume=(-y)
    case "$family" in
        apt)
            $sudo apt-get update
            $sudo apt-get install --no-install-recommends "${assume[@]}" "$@"
            ;;
        dnf)
            $sudo dnf install --setopt=install_weak_deps=False "${assume[@]}" "$@"
            ;;
        pacman)
            # Arch has no partial upgrades: when this fails with "404", run `sudo pacman -Syu` first.
            [ "$yes" -eq 1 ] && assume=(--noconfirm)
            $sudo pacman -S --needed "${assume[@]}" "$@"
            ;;
    esac
}

if [ ${#needed[@]} -gt 0 ]; then
    echo "Installing:"
    printf '  %s\n' "${reasons[@]}"
    install "${needed[@]}"
else
    echo "The build's packages are all installed already."
fi

echo
todo=0

# PipeWire before 1.0 (Ubuntu 22.04, Debian 12): the pipewire crate needs newer headers. Ubuntu
# 24.04's are used while the program still runs on the older library. This checkout's
# .cargo/config.toml (gitignored) points cargo at them, so builds need no export.
if ! pipewire_ok; then
    if [ "$family" = apt ] && [ "$(uname -m)" = x86_64 ]; then
        # ca-certificates is only a recommendation of curl's, so it is named too.
        have_cmd curl && installed ca-certificates || install curl ca-certificates
        dir="${XDG_CACHE_HOME:-$HOME/.cache}/hermes-pipewire-headers"
        pc=$(bash "$here/pipewire-headers.sh" "$dir")
        rm -f "$dir"/*.deb
        line="PKG_CONFIG_PATH = { value = \"$pc\", force = false }"
        mkdir -p "$repo/.cargo"
        if [ ! -f "$config" ]; then
            printf '%s\n%s\n%s\n' \
                "# Written by crates/hermes-gui/linux/build-deps.sh; not in git. Newer PipeWire headers" \
                "# than this system's, for building Hermes (see pipewire-headers.sh)." \
                "[env]" > "$config"
            echo "$line" >> "$config"
        elif grep -q '^PKG_CONFIG_PATH = ' "$config"; then
            sed -i "s|^PKG_CONFIG_PATH = .*|$line|" "$config"
        elif grep -q '^\[env\]' "$config"; then
            sed -i "/^\[env\]/a $line" "$config"
            echo "Added PKG_CONFIG_PATH to the [env] section of $config."
        else
            printf '\n[env]\n%s\n' "$line" >> "$config"
            echo "Added an [env] section to $config."
        fi
        echo "This system's PipeWire is older than 1.0: newer headers are in $dir, and cargo in"
        echo "this checkout uses them ($config)."
    else
        echo "This system's PipeWire is older than 1.0; Hermes needs at least 1.0's headers."
        echo "Build in a container instead: ./build-linux.sh"
        todo=1
    fi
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
