#!/usr/bin/env bash
# Builds the Hermes desktop client on Linux with one command, inside a container, so nothing but
# podman or docker has to be installed on the system:
#
#   ./build-linux.sh                    builds target/container/release/hermes
#   ./build-linux.sh --debug            the same, unoptimised (faster to build)
#   ./build-linux.sh -- <command>       runs any command in the build container instead,
#                                       e.g. ./build-linux.sh -- cargo test -p hermes-gui
#   ./build-linux.sh --clean-image      removes the build image and the crate cache
#
# What it leaves on the system: a container image (hermes-build, about 2 GB, made once and again
# only when the build environment changes), a volume with the downloaded crates (hermes-cargo) and
# the build output in target/container. --clean-image removes the first two; delete the folder
# by hand. To build without a container instead: bash crates/hermes-gui/linux/build-deps.sh
set -eu

repo=$(cd "$(dirname "$0")" && pwd)
context="$repo/crates/hermes-gui/linux"
image=hermes-build
volume=hermes-cargo

usage() { sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; }

profile=release
clean=0
command=()
while [ $# -gt 0 ]; do
    case "$1" in
        --debug) profile=debug ;;
        --clean-image) clean=1 ;;
        -h | --help) usage; exit 0 ;;
        --) shift; command=("$@"); break ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

# Podman first: it needs no daemon and no root.
engine=""
if command -v podman >/dev/null 2>&1; then
    engine=podman
elif command -v docker >/dev/null 2>&1; then
    engine=docker
    if ! docker info >/dev/null 2>&1; then
        echo "Docker is installed but cannot be used by $(id -un): start its service, or add" >&2
        echo "yourself to the docker group (then log in again). Podman needs neither." >&2
        exit 1
    fi
else
    echo "Building in a container needs podman (or docker). Install podman with your package manager," >&2
    echo "for example: sudo apt install podman / sudo dnf install podman / sudo pacman -S podman" >&2
    echo >&2
    echo "Or build without a container: bash crates/hermes-gui/linux/build-deps.sh" >&2
    exit 1
fi

if [ "$clean" -eq 1 ]; then
    for old in $($engine images --format '{{.Repository}}:{{.Tag}}' | grep -E "(^|/)$image:" || true); do
        $engine rmi "$old" >/dev/null && echo "Removed image $old"
    done
    if $engine volume inspect "$volume" >/dev/null 2>&1; then
        $engine volume rm "$volume" >/dev/null && echo "Removed volume $volume"
    fi
    [ -d "$repo/target/container" ] && echo "The build output is still in $repo/target/container."
    exit 0
fi

# The image's tag follows its inputs, so it is built again only when one of them changes.
rust=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$repo/Cargo.toml")
tag=$(cat "$context/Containerfile" "$context/pipewire-headers.sh" <(echo "$rust") \
    | sha256sum | cut -c1-12)
if ! $engine image inspect "$image:$tag" >/dev/null 2>&1; then
    echo "Making the build image (once; it takes a few minutes)..."
    $engine build -t "$image:$tag" --build-arg "RUST_VERSION=$rust" \
        -f "$context/Containerfile" "$context"
    # Older build images are no longer needed.
    for old in $($engine images --format '{{.Repository}}:{{.Tag}}' | grep -E "(^|/)$image:" || true); do
        case "$old" in *":$tag") ;; *) $engine rmi "$old" >/dev/null 2>&1 || true ;; esac
    done
fi

# Files the build writes belong to the caller, not to root.
user=()
if [ "$(id -u)" -ne 0 ]; then
    if [ "$engine" = podman ]; then
        user=(--userns=keep-id)
    elif ! docker info -f '{{.SecurityOptions}}' 2>/dev/null | grep -q rootless; then
        user=(--user "$(id -u):$(id -g)")
    fi
fi
# SELinux (Fedora and others) keeps containers out of home folders unless the mount is labelled.
label=""
if [ -e /sys/fs/selinux/enforce ]; then
    label=":z"
fi
tty=()
[ -t 0 ] && [ -t 1 ] && tty=(-it)

if [ ${#command[@]} -eq 0 ]; then
    command=(cargo build --locked -p hermes-gui --bin hermes)
    [ "$profile" = release ] && command+=(--release)
fi

$engine run --rm "${tty[@]}" "${user[@]}" \
    -v "$repo:/src$label" -v "$volume:/cargo" \
    -e CARGO_TARGET_DIR=/src/target/container -e HOME=/tmp \
    "$image:$tag" "${command[@]}"

if [ "${command[0]}" = cargo ] && [ "${command[1]:-}" = build ] && [ -x "$repo/target/container/$profile/hermes" ]; then
    echo
    echo "Built: $repo/target/container/$profile/hermes"
    echo "(The build image and crate cache stay for the next build; ./build-linux.sh --clean-image removes them.)"
fi
