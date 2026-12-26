//! Security, your data, and Administration.

use super::*;
use crate::ui::{ButtonKind, Segment};
use hermes_client_core::proto::api::{HealthCheck, HealthLevel, ServerHealth};
use hermes_client_core::proto::compat::features;
use hermes_client_core::view::human_size;

impl Shell {
    pub(super) fn is_instance_admin(&self) -> bool {
        let store = self.core.store();
        self.account_instance()
            .and_then(|inst| store.instance(&inst).and_then(|s| s.me.clone()))
            .is_some_and(|me| me.instance_admin)
    }

    /// Whether I am an owner of the instance whose Administration is open (#89).
    pub(super) fn is_instance_owner(&self) -> bool {
        let store = self.core.store();
        self.account_instance()
            .and_then(|inst| store.instance(&inst).and_then(|s| s.me.clone()))
            .is_some_and(|me| me.instance_owner)
    }

    /// For how many days a deleted account on `inst` can be restored by signing in (#87).
    pub(crate) fn deletion_grace_days(&self, inst: &InstanceId) -> u32 {
        self.core
            .store()
            .instance(inst)
            .and_then(|s| s.instance.as_ref())
            .map_or(0, |i| i.deletion_grace_days)
    }

    /// Two-factor login and connecting on start, for the Login group of the Account tab.
    pub(super) fn security_rows(
        &self,
        page: &SettingsPage,
        inst: &InstanceId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let on = page.two_factor == Some(true);
        let form_inst = inst.clone();
        let mut rows = Vec::new();
        rows.extend(self.email_row(page, inst, cx));
        rows.extend([
            setting_fit(
                "Two-factor login",
                if on {
                    "On: signing in also needs a code."
                } else {
                    "Signing in can also need a code from an authenticator app."
                },
                crate::ui::button(
                    self,
                    "two-factor",
                    if on { "Turn off" } else { "Turn on" },
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        if on {
                            this.open_form_two_factor_disable(form_inst.clone(), window, cx);
                        } else {
                            this.open_form_two_factor_begin(form_inst.clone(), window, cx);
                        }
                    },
                    cx,
                ),
            ),
            setting_fit("Connect when Hermes starts", "", {
                let on = self
                    .config
                    .instances
                    .iter()
                    .find(|e| e.id == *inst)
                    .is_none_or(|e| e.autoconnect);
                let inst = inst.clone();
                crate::ui::switch(
                    self,
                    "autoconnect",
                    on,
                    true,
                    move |this, _, cx| {
                        if let Err(err) = this.core.set_autoconnect(&inst, !on) {
                            this.error(err.to_string(), cx);
                        }
                        this.apply_config(cx);
                    },
                    cx,
                )
                .aria_label("Connect when Hermes starts")
            }),
        ]);
        rows
    }

    /// The account's email address, on a server that uses them.
    fn email_row(
        &self,
        page: &SettingsPage,
        inst: &InstanceId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use hermes_client_core::proto::api::EmailMode;
        let mode = self.core.email_mode(inst);
        if mode == EmailMode::Off {
            return None;
        }
        let now = page.email.as_ref()?.clone();
        let hint = match &now {
            Some(address) => {
                format!("{address}. For a forgotten password, and to tell you of new sign-ins.")
            }
            None => "Lets you set a new password if you forget yours.".to_owned(),
        };
        let (change, remove) = (inst.clone(), inst.clone());
        let has_one = now.is_some();
        Some(setting_fit(
            "Email address",
            &hint,
            div()
                .flex()
                .gap(px(8.))
                .when(has_one && mode == EmailMode::Optional, |row| {
                    row.child(crate::ui::button(
                        self,
                        "account-email-remove",
                        "Remove…",
                        ButtonKind::Danger,
                        true,
                        move |this, window, cx| {
                            this.open_form_remove_email(remove.clone(), window, cx);
                        },
                        cx,
                    ))
                })
                .child(crate::ui::button(
                    self,
                    "account-email",
                    if has_one { "Change…" } else { "Add…" },
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        let now = now.clone().unwrap_or_default();
                        this.open_form_email(change.clone(), &now, window, cx);
                    },
                    cx,
                )),
        ))
    }

    /// Taking your data with you, or deleting the account.
    pub(super) fn data_group(&self, inst: &InstanceId, cx: &mut Context<Self>) -> AnyElement {
        let (export_inst, delete_inst) = (inst.clone(), inst.clone());
        let text_inst = inst.clone();
        let delete_hint = match self.deletion_grace_days(inst) {
            0 => "This cannot be undone.".to_owned(),
            1 => "You can restore it by signing in within a day.".to_owned(),
            days => format!("You can restore it by signing in within {days} days."),
        };
        group(
            "Your data",
            vec![
                setting_fit(
                    "Export",
                    "A file with your profile, servers and messages as the server holds them.",
                    crate::ui::button(
                        self,
                        "export-account",
                        "Export…",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| this.export_account(export_inst.clone(), cx),
                        cx,
                    ),
                ),
                setting_fit(
                    "Your messages as text",
                    "Opened on this device. The file is not encrypted: anyone who has it can read it.",
                    crate::ui::button(
                        self,
                        "export-readable",
                        "Save as text…",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| this.export_readable(text_inst.clone(), cx),
                        cx,
                    ),
                ),
                setting_fit(
                    "Delete account",
                    &delete_hint,
                    crate::ui::button(
                        self,
                        "delete-account",
                        "Delete…",
                        ButtonKind::Danger,
                        true,
                        move |this, window, cx| {
                            this.open_form_delete_account(delete_inst.clone(), window, cx);
                        },
                        cx,
                    ),
                ),
            ],
        )
    }

    pub(super) fn export_account(&mut self, inst: InstanceId, cx: &mut Context<Self>) {
        let core = self.core.clone();
        self.run_status(cx, async move {
            let file = rfd::AsyncFileDialog::new()
                .set_file_name("hermes-export.json")
                .save_file()
                .await;
            let Some(file) = file else {
                return Ok("Export cancelled".to_owned());
            };
            let text = core.rest(&inst)?.export_account().await?;
            let path = file.path().to_path_buf();
            let written = path.clone();
            tokio::task::spawn_blocking(move || std::fs::write(written, text))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok(format!("Saved to {}", path.display()))
        });
    }

    pub(crate) fn load_admin(&mut self, cx: &mut Context<Self>) {
        let Some(inst) = self.account_instance() else {
            return;
        };
        if let Some(page) = &mut self.settings {
            page.admin_users = Remote::Loading;
            page.admin_log = Remote::Loading;
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let rest = core.rest(&inst)?;
                let users = rest.admin_users(None, 200).await?;
                let log = rest.admin_log().await?;
                let settings = rest.admin_settings().await?;
                Ok::<_, String>((users, log, settings))
            },
            |this, result, _, cx| {
                if let Some(page) = &mut this.settings {
                    match result {
                        Ok((users, log, settings)) => {
                            page.admin_users = Remote::Ready(users);
                            page.admin_log = Remote::Ready(log);
                            page.admin_settings = Some(settings);
                        }
                        Err(err) => {
                            page.admin_users = Remote::Failed(err.clone());
                            page.admin_log = Remote::Failed(err);
                        }
                    }
                }
                cx.notify();
            },
        );
        self.load_admin_health(cx);
        self.load_admin_checks(cx);
    }

    fn server_has(&self, inst: &InstanceId, feature: &str) -> bool {
        self.core
            .store()
            .instance(inst)
            .is_some_and(|s| s.has_feature(feature))
    }

    /// Has the server look at itself: seconds, as it tries its own public address.
    fn load_admin_checks(&mut self, cx: &mut Context<Self>) {
        let Some(inst) = self.account_instance() else {
            return;
        };
        if !self.server_has(&inst, features::SERVER_CHECKS) {
            return;
        }
        if let Some(page) = &mut self.settings {
            page.admin_checks = Remote::Loading;
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.rest(&inst)?
                    .admin_checks()
                    .await
                    .map_err(|e| e.to_string())
            },
            |this, result, _, cx| {
                if let Some(page) = &mut this.settings {
                    page.admin_checks = match result {
                        Ok(checks) => Remote::Ready(checks),
                        Err(err) => Remote::Failed(err),
                    };
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// "Health": what the server's host should look at, and what to do about it.
    fn checks_group(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let again = crate::ui::button(
            self,
            "admin-checks-again",
            "Check again",
            ButtonKind::Secondary,
            !matches!(page.admin_checks, Remote::Loading),
            |this, _, cx| this.load_admin_checks(cx),
            cx,
        )
        .into_any_element();
        let rows = match &page.admin_checks {
            Remote::Idle | Remote::Loading => vec![theme::skeleton("checks", 4)],
            Remote::Failed(err) => vec![muted(err.clone())],
            Remote::Ready(checks) => check_rows(checks),
        };
        section_with(
            "Health",
            "Whether people can reach this server, and what to look at.",
            Some(again),
            rows,
        )
    }

    /// Whether the server of the open Administration page reports its health (#103).
    fn reports_health(&self, inst: &InstanceId) -> bool {
        self.server_has(inst, features::SERVER_HEALTH)
    }

    /// Loads the "Server health" numbers; the ones shown stay until the new ones arrive.
    pub(super) fn load_admin_health(&mut self, cx: &mut Context<Self>) {
        let Some(inst) = self.account_instance() else {
            return;
        };
        if !self.reports_health(&inst) {
            return;
        }
        if let Some(page) = &mut self.settings
            && !matches!(page.admin_health, Remote::Ready(_))
        {
            page.admin_health = Remote::Loading;
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.rest(&inst)?
                    .admin_health()
                    .await
                    .map_err(|e| e.to_string())
            },
            |this, result, _, cx| {
                if let Some(page) = &mut this.settings {
                    page.admin_health = match result {
                        Ok(health) => Remote::Ready(health),
                        Err(err) => Remote::Failed(err),
                    };
                }
                cx.notify();
            },
        );
    }

    /// The read-only "Server health" group, with a Refresh button on its title.
    fn health_group(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let refresh = crate::ui::button(
            self,
            "admin-health-refresh",
            "Refresh",
            ButtonKind::Secondary,
            !matches!(page.admin_health, Remote::Loading),
            |this, _, cx| this.load_admin_health(cx),
            cx,
        )
        .into_any_element();
        let rows = match &page.admin_health {
            Remote::Idle | Remote::Loading => vec![theme::skeleton("health", 4)],
            Remote::Failed(err) => vec![muted(err.clone())],
            Remote::Ready(h) => health_rows(h),
        };
        group_with("Server health", refresh, rows)
    }

    pub(super) fn tab_admin(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        use hermes_client_core::proto::api::{RegistrationMode as Mode, UpdateAdminSettings};
        let Some(inst) = self.account_instance() else {
            return muted("Add an account first.");
        };
        let current = page.admin_settings.as_ref().map(|s| s.registration_mode);
        const MODES: [(Mode, &str); 3] = [
            (Mode::Open, "Open"),
            (Mode::InviteOnly, "Invite only"),
            (Mode::Closed, "Closed"),
        ];
        let registration = {
            let inst = inst.clone();
            crate::ui::segmented(
                self,
                "registration",
                MODES.iter().map(|(_, name)| Segment::new(*name)).collect(),
                current.and_then(|c| MODES.iter().position(|(m, _)| *m == c)),
                true,
                move |this, n, _, cx| {
                    let change = UpdateAdminSettings {
                        registration_mode: Some(MODES[n].0),
                        ..Default::default()
                    };
                    this.save_server_settings(inst.clone(), change, cx);
                },
                cx,
            )
        };
        let mut users: Vec<AnyElement> = Vec::new();
        match &page.admin_users {
            Remote::Idle | Remote::Loading => users.push(theme::skeleton("users", 4)),
            Remote::Failed(err) => users.push(muted(err.clone())),
            Remote::Ready(list) => {
                let i_own = self.is_instance_owner();
                for entry in list {
                    let id = entry.user.id;
                    let handle = entry.user.handle();
                    // Purged: what is left is a nameless account (#87).
                    let purged = entry.disabled && handle.starts_with("deleted-");
                    let mut flags = Vec::new();
                    if entry.instance_owner {
                        flags.push("owner".to_owned());
                    } else if entry.instance_admin {
                        flags.push("admin".to_owned());
                    }
                    if purged {
                        flags.push("deleted".to_owned());
                    } else if entry.disabled {
                        flags.push("disabled".to_owned());
                    }
                    if let Some(at) = entry.deletes_at {
                        flags.push(format!(
                            "deletes on {}",
                            hermes_client_core::time::short_date(at, self.utc_offset)
                        ));
                    }
                    let flags = flags.join(", ");
                    // Owners are changed only on the server's command line (#89).
                    if entry.instance_owner || purged {
                        users.push(setting_fit(&handle, &flags, div()));
                        continue;
                    }
                    let disabled = entry.disabled;
                    let admin = entry.instance_admin;
                    let (disable_inst, admin_inst, delete_inst) =
                        (inst.clone(), inst.clone(), inst.clone());
                    let delete_handle = handle.clone();
                    let messages_go = page
                        .admin_settings
                        .as_ref()
                        .is_some_and(|s| s.delete_messages_on_removal);
                    users.push(setting_fit(
                        &handle,
                        &flags,
                        div()
                            .flex()
                            .gap(px(8.))
                            .when(i_own, |row| {
                                row.child(crate::ui::button(
                                    self,
                                    format!("admin-delete-{id}"),
                                    "Delete…",
                                    ButtonKind::Danger,
                                    true,
                                    move |this, window, cx| {
                                        this.open_form_admin_delete_user(
                                            delete_inst.clone(),
                                            id,
                                            delete_handle.clone(),
                                            messages_go,
                                            window,
                                            cx,
                                        );
                                    },
                                    cx,
                                ))
                            })
                            .child(crate::ui::button(
                                self,
                                format!("admin-admin-{id}"),
                                if admin { "Remove admin" } else { "Make admin" },
                                ButtonKind::Secondary,
                                true,
                                move |this, _, cx| {
                                    this.admin_patch(
                                        admin_inst.clone(),
                                        id,
                                        None,
                                        Some(!admin),
                                        cx,
                                    );
                                },
                                cx,
                            ))
                            .child(crate::ui::button(
                                self,
                                format!("admin-disable-{id}"),
                                if disabled { "Enable" } else { "Disable" },
                                if disabled {
                                    ButtonKind::Secondary
                                } else {
                                    ButtonKind::Danger
                                },
                                true,
                                move |this, _, cx| {
                                    this.admin_patch(
                                        disable_inst.clone(),
                                        id,
                                        Some(!disabled),
                                        None,
                                        cx,
                                    );
                                },
                                cx,
                            )),
                    ));
                }
            }
        }
        let mut log: Vec<AnyElement> = Vec::new();
        match &page.admin_log {
            Remote::Idle | Remote::Loading => log.push(theme::skeleton("log", 5)),
            Remote::Failed(err) => log.push(muted(err.clone())),
            Remote::Ready(list) if list.is_empty() => {
                log.push(
                    div()
                        .py(px(12.))
                        .child(muted("Nothing yet."))
                        .into_any_element(),
                );
            }
            Remote::Ready(list) => {
                for entry in list {
                    log.push(log_entry(
                        entry.action.clone(),
                        entry.details.clone(),
                        time::format(entry.created_at, "%Y-%m-%d %H:%M", self.utc_offset),
                    ));
                }
            }
        }
        page_body(
            "Administration",
            None,
            vec![group(
                "Who can make an account",
                vec![
                    setting_fit(
                        "Registration",
                        "Takes effect at once, and over the config file.",
                        registration,
                    ),
                    setting_fit(
                        "Channels must be encrypted",
                        "Set in the server's config file.",
                        muted(
                            if self
                                .core
                                .store()
                                .instance(&inst)
                                .and_then(|s| {
                                    s.instance.as_ref().map(|i| i.limits.channels_encrypted)
                                })
                                .unwrap_or(false)
                            {
                                "Yes"
                            } else {
                                "No"
                            },
                        ),
                    ),
                ],
            )]
            .into_iter()
            .chain(
                self.server_has(&inst, features::SERVER_CHECKS)
                    .then(|| self.checks_group(page, cx)),
            )
            .chain(self.server_setting_groups(page, &inst, cx))
            .chain([group("Accounts", users), group("Log", log)])
            .chain(
                self.reports_health(&inst)
                    .then(|| self.health_group(page, cx)),
            )
            .collect(),
        )
    }

    pub(super) fn admin_patch(
        &mut self,
        inst: InstanceId,
        user: Id,
        disabled: Option<bool>,
        instance_admin: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.rest(&inst)?
                    .admin_update_user(
                        user,
                        &hermes_client_core::proto::api::AdminUserPatch {
                            disabled,
                            instance_admin,
                            tagless: None,
                        },
                    )
                    .await
                    .map_err(|e| e.to_string())
            },
            |this, result, _, cx| match result {
                Ok(()) => this.load_admin(cx),
                Err(err) => this.error(err, cx),
            },
        );
    }
}

/// What needs doing first, each with how; what is fine shares one line.
fn check_rows(checks: &[HealthCheck]) -> Vec<AnyElement> {
    let mut found: Vec<&HealthCheck> = checks
        .iter()
        .filter(|c| c.level != HealthLevel::Good)
        .collect();
    found.sort_by_key(|c| c.level != HealthLevel::Problem);
    let row = |colour, title: String, text: String, fix: String| {
        div()
            .flex()
            .items_start()
            .gap(px(12.))
            .py(px(10.))
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(7.))
                    .size(px(8.))
                    .rounded_full()
                    .bg(colour),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_size(theme::body_size()).child(title))
                    .child(
                        div()
                            .text_size(theme::secondary_size())
                            .text_color(theme::text_secondary())
                            .child(text),
                    )
                    .when(!fix.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(theme::secondary_size())
                                .text_color(theme::text_tertiary())
                                .child(fix),
                        )
                    }),
            )
            .into_any_element()
    };
    let mut rows: Vec<AnyElement> = found
        .iter()
        .map(|c| {
            let colour = match c.level {
                HealthLevel::Problem => theme::danger(),
                _ => theme::warning(),
            };
            row(colour, c.about.clone(), c.text.clone(), c.fix.clone())
        })
        .collect();
    let good: Vec<&str> = checks
        .iter()
        .filter(|c| c.level == HealthLevel::Good)
        .map(|c| c.about.as_str())
        .collect();
    if !good.is_empty() {
        let title = if found.is_empty() { "All good" } else { "Fine" };
        let text = good.join(", ");
        rows.push(row(theme::success(), title.into(), text, String::new()));
    }
    rows
}

/// The "Server health" rows, in plain words.
fn health_rows(h: &ServerHealth) -> Vec<AnyElement> {
    let g = &h.gateway;
    let v = &h.voice;
    let lock = &v.lock;
    let row = |name: &str, hint: &str, value: String| setting_fit(name, hint, muted(value));
    vec![
        row(
            "Running for",
            "Since the server last started; the times below count from then.",
            uptime(h.uptime_secs),
        ),
        row(
            "Connected",
            "Open gateway connections; sessions also count those that may still reconnect.",
            format!("{} connections, {} sessions", g.connections, g.sessions),
        ),
        row(
            "Waiting events",
            &format!(
                "Events not yet written to clients. A connection closes at {} waiting.",
                g.queue_capacity
            ),
            format!("{} in all, {} at most on one", g.queue_total, g.queue_max),
        ),
        row(
            "Start-up snapshot",
            "The ready message each client gets when it connects.",
            format!(
                "{} last, {} largest",
                human_size(g.ready_bytes_last),
                human_size(g.ready_bytes_max)
            ),
        ),
        row(
            "Voice",
            "Voice channels in use, and the people and screen shares in them.",
            format!(
                "{} rooms, {} people, {} shares, {} connections",
                v.rooms, v.members, v.shares, v.connections
            ),
        ),
        row(
            "Voice lock wait",
            &format!(
                "Taken for every audio packet and video frame: {} times so far.",
                lock.samples
            ),
            format!(
                "{} typical, {} worst",
                nanos(lock.wait_p50_ns),
                nanos(lock.wait_max_ns)
            ),
        ),
        row(
            "Voice lock held",
            &format!(
                "1 in 100 waits took over {}, 1 in 100 holds over {}.",
                nanos(lock.wait_p99_ns),
                nanos(lock.hold_p99_ns)
            ),
            format!(
                "{} typical, {} worst",
                nanos(lock.hold_p50_ns),
                nanos(lock.hold_max_ns)
            ),
        ),
        row(
            "Storage",
            "The database file and the uploaded files.",
            format!(
                "Database {}, files {}",
                human_size(h.storage.database_bytes),
                human_size(h.storage.attachment_bytes)
            ),
        ),
    ]
}

/// `3 h 12 min`.
fn uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

/// `120 ns`, `3 µs`, `1.5 ms`.
fn nanos(ns: u64) -> String {
    match ns {
        0..1_000 => format!("{ns} ns"),
        1_000..1_000_000 => format!("{} µs", ns / 1_000),
        _ => format!("{:.1} ms", ns as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_in_plain_words() {
        assert_eq!(uptime(59), "0 min");
        assert_eq!(uptime(3 * 3600 + 720), "3 h 12 min");
        assert_eq!(uptime(86_400 * 2 + 3600), "2 d 1 h");
        assert_eq!(nanos(128), "128 ns");
        assert_eq!(nanos(4_096), "4 µs");
        assert_eq!(nanos(1_500_000), "1.5 ms");
    }
}
