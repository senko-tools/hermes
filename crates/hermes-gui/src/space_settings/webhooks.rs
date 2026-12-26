//! A feed channel's webhooks: the addresses other programs post to.

use super::*;
use hermes_client_core::proto::api::CreatedWebhook;
use hermes_client_core::proto::models::Webhook;

/// The webhooks of the feed channel whose page is open.
#[derive(Default)]
pub struct Webhooks {
    channel: Option<Id>,
    list: Remote<Vec<Webhook>>,
    /// The one just made: its address can be copied now, and never again.
    made: Option<CreatedWebhook>,
}

impl Shell {
    pub(super) fn load_webhooks(&mut self, inst: InstanceId, channel: Id, cx: &mut Context<Self>) {
        let Some(page) = self.open_page() else {
            return;
        };
        if page.webhooks.channel != Some(channel) {
            page.webhooks = Webhooks {
                channel: Some(channel),
                list: Remote::Loading,
                made: None,
            };
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let rest = core.rest(&inst)?;
                rest.webhooks(channel).await.map_err(|e| e.to_string())
            },
            move |this, result, _, cx| {
                if let Some(page) = this.open_page()
                    && page.webhooks.channel == Some(channel)
                {
                    page.webhooks.list = match result {
                        Ok(list) => Remote::Ready(list),
                        Err(err) => Remote::Failed(err),
                    };
                    cx.notify();
                }
            },
        );
    }

    /// The form made a webhook.
    pub fn webhook_made(&mut self, inst: InstanceId, made: CreatedWebhook, cx: &mut Context<Self>) {
        let channel = made.webhook.channel_id;
        self.load_webhooks(inst, channel, cx);
        if let Some(page) = self.open_page() {
            page.webhooks.made = Some(made);
        }
        cx.notify();
    }

    pub(super) fn webhook_section(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inst = page.inst.clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(made) = &page.webhooks.made {
            let address = self
                .core
                .rest(&inst)
                .map(|r| r.webhook_address(made.webhook.id, &made.token))
                .unwrap_or_default();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .font_family(theme::mono_font())
                                    .text_size(theme::secondary_size())
                                    .child(address.clone()),
                            )
                            .child(muted(format!(
                                "The address of {}. Copy it now: it isn't shown again, and whoever \
                                 has it can post here.",
                                made.webhook.name
                            ))),
                    )
                    .child(crate::ui::button(
                        self,
                        "webhook-copy",
                        self.copy_label("webhook-copy", "Copy address"),
                        ButtonKind::Primary,
                        true,
                        move |this, _, cx| {
                            this.copy_from("webhook-copy", address.clone(), "Webhook address", cx);
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        let list = &page.webhooks.list;
        match list {
            Remote::Idle | Remote::Loading => rows.push(muted("Loading…")),
            Remote::Failed(err) => rows.push(muted(format!("Could not load: {err}"))),
            Remote::Ready(list) if list.is_empty() => rows.push(
                div()
                    .py(px(8.))
                    .child(muted(
                        "None yet. Make one, and give its address to a program that posts to \
                         webhooks.",
                    ))
                    .into_any_element(),
            ),
            Remote::Ready(list) => rows.extend(list.iter().map(|webhook| {
                let id = webhook.id;
                let used = webhook.last_used_at.map_or_else(
                    || "never used".to_owned(),
                    |at| {
                        let ago = time::ago(now_ms(), at, self.utc_offset);
                        format!("last used {}", ago.replace("Just now", "just now"))
                    },
                );
                let by = s.display_name(Some(page.space), webhook.created_by);
                let (delete_inst, name) = (inst.clone(), webhook.name.clone());
                space_settings_list_row(
                    crate::ui::said(
                        div().truncate().child(webhook.name.clone()),
                        webhook.name.clone(),
                    ),
                    muted(format!("{used} · made by {by}")),
                )
                .child(crate::ui::button(
                    self,
                    format!("webhook-delete-{id}"),
                    "Delete",
                    ButtonKind::Danger,
                    true,
                    move |this, window, cx| {
                        let inst = delete_inst.clone();
                        this.open_form_delete_webhook(inst, channel, id, &name, window, cx);
                    },
                    cx,
                ))
                .into_any_element()
            })),
        }
        rows.push(
            div()
                .flex()
                .py(px(8.))
                .child(crate::ui::button(
                    self,
                    "webhook-new",
                    "New webhook…",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_new_webhook(inst.clone(), channel, window, cx);
                    },
                    cx,
                ))
                .into_any_element(),
        );
        group("Webhooks", rows)
    }

    /// A webhook was deleted.
    pub fn webhook_deleted(
        &mut self,
        inst: InstanceId,
        channel: Id,
        id: Id,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self.open_page()
            && page
                .webhooks
                .made
                .as_ref()
                .is_some_and(|m| m.webhook.id == id)
        {
            page.webhooks.made = None;
        }
        self.load_webhooks(inst, channel, cx);
    }
}
