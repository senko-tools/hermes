//! What an instance admin can change about the server without its config file, on the
//! Administration page.

use hermes_client_core::proto::api::{AdminSettings, SettingValue, UpdateAdminSettings};

use super::*;
use crate::ui::{ButtonKind, Segment};

/// How a number is shown and typed.
#[derive(Clone, Copy)]
enum Unit {
    /// Nothing after it.
    Count,
    Of(&'static str),
    /// Stored as bits per second, shown as kbit/s.
    Kbits,
}

/// One setting: its key on the server, and how it is told to people.
struct Row {
    key: &'static str,
    name: &'static str,
    hint: &'static str,
    unit: Unit,
    /// What 0 means, if it means something.
    zero: &'static str,
}

const fn row(key: &'static str, name: &'static str, hint: &'static str) -> Row {
    Row {
        key,
        name,
        hint,
        unit: Unit::Count,
        zero: "",
    }
}

impl Row {
    const fn unit(mut self, unit: &'static str) -> Row {
        self.unit = Unit::Of(unit);
        self
    }

    const fn zero(mut self, zero: &'static str) -> Row {
        self.zero = zero;
        self
    }

    /// A value the way it is shown.
    fn text(&self, value: &SettingValue) -> String {
        let Some(n) = value.as_u64() else {
            return value.as_str().unwrap_or_default().to_owned();
        };
        match self.unit {
            _ if n == 0 && !self.zero.is_empty() => self.zero.to_owned(),
            Unit::Count => n.to_string(),
            Unit::Of("MB") if n >= 1024 && n % 1024 == 0 => format!("{} GB", n / 1024),
            Unit::Of(unit) => format!("{n} {unit}"),
            Unit::Kbits => format!("{} kbit/s", n / 1000),
        }
    }

    /// The value as the form's field has it.
    fn typed(&self, value: &SettingValue) -> String {
        match (value.as_u64(), self.unit) {
            (Some(n), Unit::Kbits) => (n / 1000).to_string(),
            (Some(n), _) => n.to_string(),
            (None, _) => value.as_str().unwrap_or_default().to_owned(),
        }
    }
}

const GROUPS: &[(&str, &[Row])] = &[
    (
        "This server",
        &[
            row("instance.name", "Name", "Shown to everyone."),
            row(
                "instance.description",
                "Description",
                "On the server's web page.",
            ),
            row(
                "privacy.dm_policy",
                "Direct messages",
                "Who can write to someone, unless they chose less.",
            ),
            row(
                "limits.max_spaces_per_user",
                "Servers one person can make",
                "Admins can always make more.",
            )
            .zero("Only admins"),
        ],
    ),
    (
        "Files",
        &[
            row("storage.max_upload_mb", "Largest file", "").unit("MB"),
            row(
                "storage.max_user_storage_mb",
                "Space for one person",
                "All of their files together.",
            )
            .unit("MB")
            .zero("No limit"),
            row(
                "storage.max_total_storage_gb",
                "Space for everyone",
                "New files are refused when it is full.",
            )
            .unit("GB")
            .zero("No limit"),
            row(
                "storage.limit_includes_messages",
                "Messages count too",
                "The database takes from the space for everyone.",
            ),
            row(
                "storage.thumbnails",
                "Make small previews",
                "Of pictures that are not encrypted.",
            ),
            row("limits.max_files_per_message", "Files in one message", ""),
        ],
    ),
    (
        "Messages",
        &[
            row("limits.max_message_length", "Longest message", "").unit("characters"),
            row(
                "limits.messages_per_5s",
                "Messages in 5 seconds",
                "By one person in one channel.",
            ),
            row(
                "limits.max_mentions_per_message",
                "Mentions in one message",
                "",
            )
            .zero("No limit"),
            row(
                "limits.max_reactions_per_message",
                "Different reactions",
                "On one message.",
            ),
            row(
                "limits.max_pins_per_channel",
                "Pinned messages",
                "In one channel.",
            ),
            row("limits.max_slowmode_minutes", "Longest slow mode", "").unit("minutes"),
            row("limits.max_group_dm_size", "People in a group", ""),
        ],
    ),
    (
        "Invites and devices",
        &[
            row(
                "limits.invite_default_days",
                "Invites last",
                "When their maker chooses nothing.",
            )
            .unit("days"),
            row(
                "limits.invite_max_days",
                "Longest invite",
                "Other than one that never ends.",
            )
            .unit("days"),
            row(
                "limits.session_idle_days",
                "Sign out unused devices",
                "After this long without use.",
            )
            .unit("days")
            .zero("Never"),
            row(
                "limits.max_sessions_per_user",
                "Devices of one person",
                "The least used are signed out first.",
            )
            .zero("No limit"),
        ],
    ),
    (
        "Voice",
        &[
            Row {
                unit: Unit::Kbits,
                ..row("voice.default_bitrate", "Quality of new channels", "")
            },
            Row {
                unit: Unit::Kbits,
                ..row("voice.max_bitrate", "Best quality", "")
            },
            row("voice.max_users_per_room", "People in one call", ""),
        ],
    ),
    (
        "Email",
        &[row(
            "email.mode",
            "Email addresses",
            "For forgotten passwords and news of sign-ins. The mail server is set in the config \
             file; \"needed\" can be chosen once a test mail went out.",
        )],
    ),
    (
        "What gets deleted",
        &[
            row(
                "privacy.message_retention_days",
                "Delete old messages",
                "Everyone's, in every channel, for good.",
            )
            .unit("days")
            .zero("Never"),
            row(
                "privacy.deleted_message_retention_days",
                "Clear deleted messages",
                "The empty \"deleted\" lines.",
            )
            .unit("days")
            .zero("Never"),
            row("privacy.audit_retention_days", "Clear audit logs", "")
                .unit("days")
                .zero("Never"),
            row(
                "accounts.deletion_grace_days",
                "Deleted accounts can come back",
                "By signing in again.",
            )
            .unit("days")
            .zero("Never"),
            row(
                "accounts.delete_messages_on_removal",
                "Removed accounts lose their messages",
                "When an owner deletes the account.",
            ),
        ],
    ),
];

fn row_of(key: &str) -> Option<&'static Row> {
    (GROUPS.iter().flat_map(|(_, rows)| rows.iter())).find(|r| r.key == key)
}

/// The settings with a few fixed values: each value and its name.
fn choices(key: &str) -> Option<&'static [(&'static str, &'static str)]> {
    match key {
        "privacy.dm_policy" => Some(&[
            ("shared_space", "People in a shared server"),
            ("anyone", "Anyone"),
        ]),
        "email.mode" => Some(&[
            ("off", "Off"),
            ("optional", "If they want"),
            ("required", "Needed"),
        ]),
        _ => None,
    }
}

/// What the form's text means, ready for the server; nothing goes back to the config file's.
pub(crate) fn parse_setting(key: &str, text: &str) -> Result<SettingValue, String> {
    let words = key.starts_with("instance.");
    if words && (key != "instance.name" || !text.is_empty()) {
        return Ok(text.into());
    }
    if text.is_empty() {
        return Ok(SettingValue::Null);
    }
    let n: u32 = text
        .parse()
        .map_err(|_| "Please enter a whole number.".to_owned())?;
    let kbits = row_of(key).is_some_and(|r| matches!(r.unit, Unit::Kbits));
    Ok(if kbits { n.saturating_mul(1000) } else { n }.into())
}

impl Shell {
    pub(super) fn server_setting_groups(
        &self,
        page: &SettingsPage,
        inst: &InstanceId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(settings) = page.admin_settings.as_ref() else {
            return Vec::new();
        };
        GROUPS
            .iter()
            .filter_map(|(title, rows)| {
                let mut rows: Vec<AnyElement> = rows
                    .iter()
                    .filter_map(|row| self.server_setting(row, settings, inst, cx))
                    .collect();
                if *title == "Email" && !rows.is_empty() {
                    rows.push(self.test_email_row(inst, cx));
                }
                (!rows.is_empty()).then(|| group(title, rows))
            })
            .collect()
    }

    fn test_email_row(&self, inst: &InstanceId, cx: &mut Context<Self>) -> AnyElement {
        let inst = inst.clone();
        setting_fit(
            "Test mail",
            "Shows whether this server can send mail.",
            crate::ui::button(
                self,
                "server-test-email",
                "Send…",
                ButtonKind::Secondary,
                true,
                move |this, window, cx| this.open_form_test_email(inst.clone(), window, cx),
                cx,
            ),
        )
    }

    /// `None` on a server that does not have the setting.
    fn server_setting(
        &self,
        row: &'static Row,
        settings: &AdminSettings,
        inst: &InstanceId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let value = settings.values.get(row.key)?;
        let locked = settings.owner_only.iter().any(|k| k == row.key) && !self.is_instance_owner();
        let mut hint = row.hint.to_owned();
        let mut say = |text: String| {
            if !hint.is_empty() {
                hint.push(' ');
            }
            hint.push_str(&text);
        };
        if locked {
            say("Only an owner of the server can change this.".into());
        }
        let file = settings.file_values.get(row.key);
        let id = format!("server-setting-{}", row.key);
        let inst = inst.clone();
        let control = if let Some(on) = value.as_bool() {
            let change = move |this: &mut Shell, _: &mut Window, cx: &mut Context<Shell>| {
                this.change_server_setting(inst.clone(), row.key, (!on).into(), cx);
            };
            crate::ui::switch(self, id, on, !locked, change, cx)
                .aria_label(row.name)
                .into_any_element()
        } else if let Some(choices) = choices(row.key) {
            crate::ui::segmented(
                self,
                id,
                choices
                    .iter()
                    .map(|(_, name)| Segment::new(*name))
                    .collect(),
                choices.iter().position(|(v, _)| value.as_str() == Some(v)),
                !locked,
                move |this, n, _, cx| {
                    this.change_server_setting(inst.clone(), row.key, choices[n].0.into(), cx);
                },
                cx,
            )
            .into_any_element()
        } else {
            if let Some(file) = file {
                say(format!("The config file says {}.", row.text(file)));
            }
            let shown = match row.text(value) {
                text if text.is_empty() => "Add…".to_owned(),
                text if text.chars().count() > 28 => {
                    format!("{}…", text.chars().take(27).collect::<String>())
                }
                text => text,
            };
            let now = row.typed(value);
            crate::ui::button(
                self,
                id,
                shown,
                ButtonKind::Secondary,
                !locked,
                move |this, window, cx| {
                    let inst = inst.clone();
                    this.open_form_server_setting(inst, row.key, &now, window, cx);
                },
                cx,
            )
            .into_any_element()
        };
        Some(setting_fit(row.name, &hint, control))
    }

    fn open_form_server_setting(
        &mut self,
        inst: InstanceId,
        key: &'static str,
        now: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = row_of(key) else { return };
        let unit = match row.unit {
            Unit::Count => String::new(),
            Unit::Of(unit) => format!("In {unit}. "),
            Unit::Kbits => "In kbit/s. ".to_owned(),
        };
        let zero = match row.zero {
            "" => String::new(),
            zero => format!("0 means: {}. ", zero.to_lowercase()),
        };
        let empty = match key {
            "instance.description" => "",
            _ => "Leave it empty to use the server's config file.",
        };
        let text = format!("{unit}{zero}{empty}");
        // Lowering this one deletes messages nobody can bring back.
        let deletes = key == "privacy.message_retention_days";
        let text = if deletes {
            format!(
                "Messages older than this are deleted for everyone within the hour, and cannot be \
                 brought back. {text}"
            )
        } else {
            text
        };
        self.open_form_setting(inst, key, row.name, text, now, deletes, window, cx);
    }

    pub(crate) fn change_server_setting(
        &mut self,
        inst: InstanceId,
        key: &'static str,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) {
        let change = UpdateAdminSettings {
            values: [(key.to_owned(), value)].into(),
            ..Default::default()
        };
        self.save_server_settings(inst, change, cx);
    }

    /// Saves a change made right on the page; what the server answers is shown.
    pub(super) fn save_server_settings(
        &mut self,
        inst: InstanceId,
        change: UpdateAdminSettings,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let from = inst.clone();
        self.run(
            cx,
            async move {
                core.rest(&from)?
                    .set_admin_settings(&change)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |this, result, _, cx| match result {
                Ok(settings) => this.server_settings_saved(&inst, settings, cx),
                Err(err) => this.error(err, cx),
            },
        );
    }

    pub(crate) fn server_settings_saved(
        &mut self,
        inst: &InstanceId,
        settings: AdminSettings,
        cx: &mut Context<Self>,
    ) {
        // Another account may have been picked on the page meanwhile.
        if self.account_instance().as_ref() == Some(inst)
            && let Some(page) = &mut self.settings
        {
            page.admin_settings = Some(settings);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_shown_and_typed_in_their_unit() {
        let bitrate = row_of("voice.max_bitrate").unwrap();
        assert_eq!(bitrate.text(&128_000.into()), "128 kbit/s");
        assert_eq!(bitrate.typed(&128_000.into()), "128");
        assert_eq!(parse_setting("voice.max_bitrate", "96"), Ok(96_000.into()));
        let kept = row_of("privacy.message_retention_days").unwrap();
        assert_eq!(kept.text(&0.into()), "Never");
        assert_eq!(kept.text(&30.into()), "30 days");
        assert_eq!(parse_setting(kept.key, ""), Ok(SettingValue::Null));
        assert!(parse_setting(kept.key, "-1").is_err());
        assert_eq!(parse_setting("instance.name", "7"), Ok("7".into()));
        assert_eq!(parse_setting("instance.name", ""), Ok(SettingValue::Null));
        assert_eq!(parse_setting("instance.description", ""), Ok("".into()));
    }
}
