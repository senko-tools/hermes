//! Reading themes: built-ins and files, a file's keys over `dark`, and what it left out.

use super::*;

impl Theme {
    /// The built-in `dark` theme.
    pub fn dark() -> Theme {
        Self::builtin(DEFAULT).expect("dark is built in")
    }

    pub fn builtin(name: &str) -> Option<Theme> {
        let (_, text) = BUILTIN.iter().find(|(n, _)| *n == name)?;
        let mut theme: Theme = toml::from_str(text).expect("built-in themes are valid");
        theme.name = name.to_owned();
        Some(theme)
    }

    /// Parses a theme file. Missing keys use the `dark` values and unknown keys are ignored;
    /// both are reported as warnings.
    pub fn parse(name: &str, text: &str) -> Result<Loaded, String> {
        let user: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut merged: toml::Table = toml::from_str(BUILTIN[0].1).expect("dark is valid");
        let mut warnings = Vec::new();
        overlay_keys(&mut merged, &user, "", &mut warnings);
        let base: toml::Table = toml::from_str(BUILTIN[0].1).expect("dark is valid");
        missing(&base, &user, "", &mut warnings);
        let mut theme: Theme = toml::Value::Table(merged)
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())?;
        theme.name = name.to_owned();
        theme.derive_missing(&user);
        theme.clamp_shape(&mut warnings);
        Ok(Loaded { theme, warnings })
    }

    /// Fills the [`DERIVED`] keys `user` leaves out from the theme's older keys.
    pub(super) fn derive_missing(&mut self, user: &toml::Table) {
        let d = self.derived();
        let has = |section: &str, key: &str| {
            user.get(section)
                .and_then(|s| s.as_table())
                .is_some_and(|s| s.contains_key(key))
        };
        macro_rules! fill {
            ($($section:ident . $key:ident),* $(,)?) => {
                $(if !has(stringify!($section), stringify!($key)) {
                    self.$section.$key = d.$section.$key.clone();
                })*
            };
        }
        fill!(
            surface.deep,
            surface.footer,
            surface.main,
            surface.sidebar,
            surface.raised,
            surface.overlay,
            surface.hover,
            accent.base,
            accent.highlight,
            accent.muted,
            accent.glow,
            accent.focus,
            icons.default,
            icons.active,
            channel.selected_border,
            channel.selected_bg,
            channel.selected_hover,
            channel.unread_border,
            channel.unread_bg,
            channel.unread_hover,
            channel.mention_border,
            channel.mention_bg,
            channel.mention_hover,
            channel.connected_border,
            channel.connected_bg,
            channel.connected_hover,
            channel.text,
            channel.category,
            shape.radius,
            shape.row_radius,
            shape.radius_large,
            shape.indicator_width,
        );
    }

    /// The [`DERIVED`] sections as the older keys imply them (how the app looked before they
    /// existed).
    pub(super) fn derived(&self) -> Theme {
        let none = Hex(TRANSPARENT);
        let accent = self.buttons.primary.background.0;
        let mut d = self.clone();
        d.surface = Surface {
            deep: Hex(mix(self.sidebar.background.0, BLACK, 0.12)),
            footer: self.sidebar.background,
            main: self.general.background,
            sidebar: self.sidebar.background,
            raised: self.text.code_bg,
            overlay: self.sidebar.background,
            hover: self.sidebar.hover,
        };
        d.accent = Accent {
            base: Hex(accent),
            highlight: self.buttons.primary.background_hover,
            muted: Hex(mix(accent, self.general.background.0, 0.35)),
            glow: Hex(alpha(accent, 0.15)),
            focus: Hex(accent),
        };
        d.icons = Icons {
            default: self.text.secondary,
            active: self.text.primary,
        };
        d.channel = Channel {
            selected_border: none,
            selected_bg: self.sidebar.selected,
            selected_hover: self.sidebar.selected,
            unread_border: self.general.unread_indicator,
            unread_bg: none,
            unread_hover: self.sidebar.hover,
            mention_border: self.general.unread_indicator,
            mention_bg: none,
            mention_hover: self.sidebar.hover,
            connected_border: self.voice.speaking_ring,
            connected_bg: Hex(alpha(self.voice.speaking_ring.0, 0.12)),
            connected_hover: Hex(alpha(self.voice.speaking_ring.0, 0.2)),
            text: self.text.secondary,
            category: self.text.tertiary,
        };
        d.shape = Shape {
            radius: 6,
            row_radius: 6,
            radius_large: 10,
            indicator_width: 3,
        };
        d
    }

    pub(super) fn clamp_shape(&mut self, warnings: &mut Vec<String>) {
        let mut clamp = |value: &mut u8, max: u8, key: &str| {
            if *value > max {
                warnings.push(format!("`shape.{key}` is at most {max} (using {max})"));
                *value = max;
            }
        };
        clamp(&mut self.shape.radius, Shape::MAX_RADIUS, "radius");
        clamp(&mut self.shape.row_radius, Shape::MAX_RADIUS, "row_radius");
        clamp(
            &mut self.shape.radius_large,
            Shape::MAX_RADIUS_LARGE,
            "radius_large",
        );
        clamp(
            &mut self.shape.indicator_width,
            Shape::MAX_INDICATOR,
            "indicator_width",
        );
    }

    /// [`Theme::load`], also from the folders of plugins: a file of one's own comes first.
    pub fn load_with(name: &str, themes_dir: Option<&Path>, more: &[PathBuf]) -> Loaded {
        let has = |dir: &Path| theme_file(dir, name).is_some_and(|f| f.is_file());
        let own = themes_dir.is_some_and(has) || Theme::builtin(name).is_some();
        let from = match more.iter().find(|dir| has(dir)) {
            Some(dir) if !own => Some(dir.as_path()),
            _ => themes_dir,
        };
        Theme::load(name, from)
    }

    /// Loads theme `name`: `<themes dir>/<name>.toml` first, then the built-ins. A theme that
    /// cannot be loaded falls back to the built-in of that name, else `dark`, with a warning.
    pub fn load(name: &str, themes_dir: Option<&Path>) -> Loaded {
        let mut warnings = Vec::new();
        if let Some(path) = themes_dir.and_then(|dir| theme_file(dir, name)) {
            match std::fs::read_to_string(&path) {
                Ok(text) => match Theme::parse(name, &text) {
                    Ok(mut loaded) => {
                        for w in &mut loaded.warnings {
                            *w = format!("theme `{name}`: {w}");
                        }
                        return loaded;
                    }
                    Err(err) => warnings.push(format!("theme `{name}` not loaded: {err}")),
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => warnings.push(format!("theme `{name}` not loaded: {err}")),
            }
        }
        let theme = match Theme::builtin(name) {
            Some(theme) => theme,
            None => {
                if warnings.is_empty() {
                    warnings.push(format!("theme `{name}` not found, using `{DEFAULT}`"));
                }
                Theme::dark()
            }
        };
        Loaded { theme, warnings }
    }
}

/// `<dir>/<name>.toml`, or `None` if `name` could leave the directory.
pub(super) fn theme_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ' ');
    valid.then(|| dir.join(format!("{name}.toml")))
}

/// Names of every theme: the built-ins, then the files in `themes_dir`, sorted.
pub fn available(themes_dir: Option<&Path>) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(n, _)| (*n).to_owned()).collect();
    let mut user: Vec<String> = themes_dir
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != "toml" {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_owned();
            theme_file(Path::new(""), &stem).map(|_| stem)
        })
        .filter(|name| !names.contains(name))
        .collect();
    user.sort();
    user.dedup();
    names.append(&mut user);
    names
}

/// [`available`], with the themes in the folders of plugins.
pub fn available_with(themes_dir: Option<&Path>, more: &[PathBuf]) -> Vec<String> {
    let mut names = available(themes_dir);
    for name in more.iter().flat_map(|dir| available(Some(dir))) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Copies the keys of `user` into `base`; keys `base` does not have become warnings.
pub(super) fn overlay_keys(
    base: &mut toml::Table,
    user: &toml::Table,
    path: &str,
    warnings: &mut Vec<String>,
) {
    for (key, value) in user {
        let key_path = join(path, key);
        match (base.get_mut(key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(u)) => {
                overlay_keys(b, u, &key_path, warnings);
            }
            (Some(toml::Value::Table(_)), _) => {
                warnings.push(format!("`{key_path}` must be a table (ignored)"));
            }
            (Some(slot), _) => *slot = value.clone(),
            (None, _) => warnings.push(format!("unknown key `{key_path}` (ignored)")),
        }
    }
}

/// Warns about every key of `base` that `user` leaves out ([`DERIVED`] sections excepted).
pub(super) fn missing(
    base: &toml::Table,
    user: &toml::Table,
    path: &str,
    warnings: &mut Vec<String>,
) {
    for (key, value) in base {
        if path.is_empty() && DERIVED.contains(&key.as_str()) {
            continue;
        }
        let key_path = join(path, key);
        match (value, user.get(key)) {
            (toml::Value::Table(b), Some(toml::Value::Table(u))) => {
                missing(b, u, &key_path, warnings);
            }
            (_, None) => warnings.push(format!("`{key_path}` not set, using the `dark` value")),
            _ => {}
        }
    }
}

pub(super) fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}
