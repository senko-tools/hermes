//! What this computer is, so the person can tell their signed-in devices apart (#81): the app
//! and its version, the system, and (when allowed) the computer's name.

use hermes_proto::api::DeviceDetails;

/// `client_name` is the app's own name (`hermes-gui`, `hermes-tui`); `with_hostname` follows
/// the Privacy setting.
pub fn details(client_name: &str, with_hostname: bool) -> DeviceDetails {
    let app = if client_name.contains("tui") {
        "Hermes terminal"
    } else {
        "Hermes"
    };
    DeviceDetails {
        client_version: Some(format!("{app} {}", env!("CARGO_PKG_VERSION"))),
        os: Some(os()),
        hostname: with_hostname.then(hostname).flatten(),
    }
}

/// The system's name and version, e.g. "Windows 11" or "Arch Linux".
fn os() -> String {
    #[cfg(windows)]
    if let Some(build) = windows_build() {
        // Windows 11 still says 10 in its version number; its builds start at 22000.
        return if build >= 22_000 {
            "Windows 11"
        } else {
            "Windows 10"
        }
        .to_owned();
    }
    #[cfg(target_os = "linux")]
    if let Some(name) = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| pretty_name(&text))
    {
        return name;
    }
    match std::env::consts::OS {
        "windows" => "Windows".into(),
        "linux" => "Linux".into(),
        "macos" => "macOS".into(),
        other => other.into(),
    }
}

/// `PRETTY_NAME` of an os-release file.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pretty_name(os_release: &str) -> Option<String> {
    os_release.lines().find_map(|line| {
        let value = line.strip_prefix("PRETTY_NAME=")?.trim().trim_matches('"');
        (!value.is_empty()).then(|| value.to_owned())
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_build() -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buffer = [0u16; 16];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: the buffer and its size in bytes are passed together; the strings are constants.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if read.is_err() {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).parse().ok()
}

fn hostname() -> Option<String> {
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .or_else(|_| std::fs::read_to_string("/etc/hostname"))
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok())
    }?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_names() {
        let text = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n";
        assert_eq!(pretty_name(text).as_deref(), Some("Arch Linux"));
        assert_eq!(pretty_name("ID=x\n"), None);
    }

    #[test]
    fn the_computer_name_only_when_allowed() {
        let details = details("hermes-gui", false);
        assert!(details.hostname.is_none());
        assert!(details.client_version.unwrap().starts_with("Hermes "));
        assert!(details.os.is_some());
    }
}
