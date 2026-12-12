//! Puts the app icon in the Windows executable (gpui takes the window's icon from there), lists
//! the bundled Material icons for `src/assets.rs`, and on Linux says which system packages a
//! build lacks before the libraries' own build scripts fail one at a time.

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    println!("cargo:rerun-if-changed=hermes.rc");
    println!("cargo:rerun-if-changed=assets/icons/hermes.ico");
    println!("cargo:rerun-if-changed=assets/icons/mdi");
    let host = std::env::var("HOST").unwrap_or_default();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") && host.contains("linux") {
        check_linux_packages();
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("hermes.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("the app icon compiles");
    }

    let root = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets this");
    let dir = Path::new(&root).join("assets/icons/mdi");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the icons exist")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != "svg" {
                return None;
            }
            path.file_stem()?.to_str().map(str::to_owned)
        })
        .collect();
    names.sort();
    let mut code = String::from("const ICONS: &[(&str, &[u8])] = &[\n");
    for name in names {
        let file = dir.join(format!("{name}.svg"));
        let _ = writeln!(
            code,
            "    (\"hermes/{name}.svg\", include_bytes!({:?})),",
            file.display().to_string()
        );
    }
    code.push_str("];\n");
    let out = std::env::var("OUT_DIR").expect("cargo sets this");
    std::fs::write(Path::new(&out).join("icons.rs"), code).expect("OUT_DIR is writable");
}

/// Fails with one list of what is missing, pointing at `build-linux.sh` (the container build) and
/// `linux/build-deps.sh`, and warns when NASM
/// is missing: OpenH264 then quietly builds without its assembly (screen sharing encodes about
/// 3.5 times slower) instead of failing.
fn check_linux_packages() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=NASM");
    const SCRIPT: &str = "bash crates/hermes-gui/linux/build-deps.sh";

    let runs = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };

    let mut missing = Vec::new();
    // Opus (opusic-sys) builds with CMake.
    if !runs("cmake", &["--version"]) {
        missing.push("cmake".to_owned());
    }
    if runs("pkg-config", &["--version"]) {
        // The pkg-config names of the libraries the build links.
        for module in [
            "alsa",
            "gtk+-3.0",
            "xkbcommon-x11",
            "fontconfig",
            "wayland-client",
            "x11-xcb",
            "libspa-0.2",
        ] {
            if !runs("pkg-config", &["--exists", module]) {
                missing.push(module.to_owned());
            }
        }
        if !runs("pkg-config", &["--exists", "libpipewire-0.3"]) {
            missing.push("libpipewire-0.3".to_owned());
        } else if !runs("pkg-config", &["--atleast-version=1.0", "libpipewire-0.3"]) {
            missing.push(
                "libpipewire-0.3 headers 1.0 or newer (the script fetches them and says how to \
                 use them)"
                    .to_owned(),
            );
        }
    } else {
        missing.push("pkg-config".to_owned());
    }
    if !missing.is_empty() {
        panic!(
            "\n\nThis system lacks what building Hermes needs:\n  {}\n\nEither build in a \
             container, which installs nothing on the system (needs podman or docker):\n  \
             ./build-linux.sh\nor, on Debian, Ubuntu, Fedora or Arch, install only what is missing \
             and build again:\n  {SCRIPT}\n\n",
            missing.join("\n  ")
        );
    }

    let nasm = std::env::var("NASM").unwrap_or_else(|_| "nasm".to_owned());
    if std::env::var_os("OPENH264_NO_ASM").is_none() && !runs(&nasm, &["-v"]) {
        println!(
            "cargo:warning=NASM is not installed: OpenH264 builds without its assembly and screen \
             sharing encodes about 3.5 times slower. Install nasm (or run {SCRIPT}), then run \
             `cargo clean --release -p openh264-sys2` and build again."
        );
    }
}
