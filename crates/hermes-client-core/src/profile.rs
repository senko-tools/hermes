//! Which Hermes this is (#68): the official build, a local release build or a local debug
//! build. Each keeps its own config folder and its own sign-ins and keys in the credential
//! store, so they can run side by side without overwriting each other's files, and each is its
//! own device to the server. Fixed when the program is built, never guessed at run time.

use std::path::Path;

/// A build's settings folder, credential store service and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// What windows and the tray are called: "Hermes", "Hermes Dev", "Hermes Dev Debug".
    pub title: &'static str,
    /// The credential store service, and the folder name on Linux: "hermes", "hermes-dev",
    /// "hermes-dev-debug".
    pub service: &'static str,
}

/// This program's profile. The release workflow builds with `HERMES_OFFICIAL` set.
pub const PROFILE: Profile = Profile::of_build(
    option_env!("HERMES_OFFICIAL").is_some(),
    cfg!(debug_assertions),
);

/// The official one, whose folder the others start from.
pub const DEFAULT: Profile = Profile::of_build(true, false);

impl Profile {
    pub const fn of_build(official: bool, debug: bool) -> Profile {
        match (official, debug) {
            (true, _) => Profile {
                title: "Hermes",
                service: "hermes",
            },
            (false, false) => Profile {
                title: "Hermes Dev",
                service: "hermes-dev",
            },
            (false, true) => Profile {
                title: "Hermes Dev Debug",
                service: "hermes-dev-debug",
            },
        }
    }

    pub fn is_default(self) -> bool {
        self == DEFAULT
    }

    /// The config folder's name: "Hermes Dev" on Windows and macOS, "hermes-dev" on Linux.
    pub fn folder(self) -> &'static str {
        if cfg!(any(windows, target_os = "macos")) {
            self.title
        } else {
            self.service
        }
    }
}

/// What a new profile takes from the default one on its first start: settings, trusted
/// servers, read marks, volumes, collapsed categories and themes. Never sign-ins or encryption
/// keys: the new profile is a device of its own and signs in again.
const SEEDED: [&str; 6] = [
    crate::config::CONFIG_FILE,
    crate::config::KNOWN_HOSTS_FILE,
    crate::read_marks::READ_MARKS_FILE,
    crate::volumes::USER_VOLUMES_FILE,
    "collapsed.toml",
    "themes",
];

/// Copies [`SEEDED`] from `from` into `to` if `to` does not exist yet, so this happens once.
/// Returns whether it copied. Failures are logged; a profile that starts empty still works.
pub fn seed(from: &Path, to: &Path) -> bool {
    if to.exists() || !from.is_dir() {
        return false;
    }
    if let Err(err) = std::fs::create_dir_all(to) {
        tracing::warn!("could not create {}: {err}", to.display());
        return false;
    }
    for name in SEEDED {
        let (source, target) = (from.join(name), to.join(name));
        let copied = if source.is_dir() {
            copy_dir(&source, &target)
        } else if source.is_file() {
            std::fs::copy(&source, &target).map(drop)
        } else {
            continue;
        };
        if let Err(err) = copied {
            tracing::warn!("could not copy {}: {err}", source.display());
        }
    }
    tracing::info!("new profile: settings copied from {}", from.display());
    true
}

/// Copies the files of a folder (one level: themes are flat).
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_build_has_its_own_folder_and_service() {
        let all = [
            Profile::of_build(true, false),
            Profile::of_build(true, true),
            Profile::of_build(false, false),
            Profile::of_build(false, true),
        ];
        assert_eq!(all[0], all[1], "official is official, debug or not");
        assert!(all[0].is_default());
        assert!(!all[2].is_default() && !all[3].is_default());
        assert_ne!(all[2].folder(), all[3].folder());
        assert_ne!(all[0].service, all[2].service);
        assert_ne!(all[2].service, all[3].service);
    }

    #[test]
    fn a_new_profile_copies_settings_once_and_never_sign_ins() {
        let base = std::env::temp_dir().join(format!("hermes-profile-{}", std::process::id()));
        let (from, to) = (base.join("Hermes"), base.join("Hermes Dev"));
        std::fs::create_dir_all(from.join("themes")).unwrap();
        std::fs::create_dir_all(from.join("e2ee")).unwrap();
        std::fs::write(from.join("config.toml"), "[general]\n").unwrap();
        std::fs::write(from.join("tokens.toml"), "secret").unwrap();
        std::fs::write(from.join("themes").join("mine.toml"), "x").unwrap();
        std::fs::write(from.join("e2ee").join("key.json"), "k").unwrap();

        assert!(seed(&from, &to));
        assert!(to.join("config.toml").is_file());
        assert!(to.join("themes").join("mine.toml").is_file());
        assert!(!to.join("tokens.toml").exists());
        assert!(!to.join("e2ee").exists());

        // Once: later changes to the default stay there.
        std::fs::write(from.join("config.toml"), "changed").unwrap();
        assert!(!seed(&from, &to));
        assert_eq!(
            std::fs::read_to_string(to.join("config.toml")).unwrap(),
            "[general]\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
