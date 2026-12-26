//! Forwarding a message: to one or several chats, with its files and a comment.

use crate::ui::Named as _;
use std::path::PathBuf;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, Subscription, Window, div};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::Attachment;
use hermes_client_core::proto::permissions::Permissions;
use hermes_client_core::secure::FileInfo;
use hermes_client_core::{Core, Draft, InstanceId, view};

use crate::command_bar::{Command, Entry, forward_entries, matching};
use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};

/// How many chats the list shows; typing finds the rest.
const SHOWN: usize = 6;

pub struct Forward {
    inst: InstanceId,
    from: Id,
    message: Id,
    entries: Vec<Entry>,
    chosen: Vec<Id>,
    find: Entity<InputState>,
    comment: Entity<InputState>,
    error: Option<String>,
    busy: bool,
    _events: [Subscription; 2],
}

fn chat(entry: &Entry) -> Option<Id> {
    match entry.command {
        Command::Open(_, id) => Some(id),
        _ => None,
    }
}

impl Shell {
    pub fn open_forward(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = forward_entries(&self.core.store(), &inst);
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find a chat"));
        let comment = cx.new(|cx| InputState::new(window, cx).placeholder("Add a comment"));
        let events = [
            cx.subscribe_in(
                &find,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        let query = input.read(cx).value().trim().to_owned();
                        let first = (this.forward.as_ref()).and_then(|f| {
                            matching(&f.entries, &query).first().copied().and_then(chat)
                        });
                        match first.filter(|_| !query.is_empty()) {
                            Some(first) => this.choose_chat(first, window, cx),
                            None => this.submit_forward(cx),
                        }
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe_in(&comment, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_forward(cx);
                }
            }),
        ];
        find.update(cx, |input, cx| input.focus(window, cx));
        self.cancel_closing("forward");
        self.forward = Some(Forward {
            inst,
            from: channel,
            message,
            entries,
            chosen: Vec::new(),
            find,
            comment,
            error: None,
            busy: false,
            _events: events,
        });
        cx.notify();
    }

    fn choose_chat(&mut self, chat: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &mut self.forward else {
            return;
        };
        state.error = None;
        match state.chosen.iter().position(|id| *id == chat) {
            Some(at) => {
                state.chosen.remove(at);
            }
            None => state.chosen.push(chat),
        }
        let find = state.find.clone();
        find.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn submit_forward(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.forward.as_ref().filter(|f| !f.busy) else {
            return;
        };
        if state.chosen.is_empty() {
            return;
        }
        let (inst, from, message) = (state.inst.clone(), state.from, state.message);
        let comment = state.comment.read(cx).value().trim().to_owned();
        let to = state.chosen.clone();
        let refused = {
            let store = self.core.store();
            let Some(s) = store.instance(&inst) else {
                return;
            };
            let Some(m) = s.window(from).and_then(|w| w.get(message)) else {
                return;
            };
            let place = s
                .channel(from)
                .map(|c| view::channel_title(s, c))
                .unwrap_or_default();
            let author = s.author_name(s.space_of(from), m);
            let link = format!(
                "hermes://{}/channels/{from}/{message}",
                self.core.server_address(&inst)
            );
            let text = |files: usize| {
                let quoted =
                    crate::channel::forwarded_text(&m.content, &author, &place, files, &link);
                if comment.is_empty() {
                    quoted
                } else {
                    format!("{comment}\n{quoted}")
                }
            };
            // Where I may not send files, a link leads to them.
            let mut jobs = Vec::new();
            for id in to {
                let with_files = view::can(s, id, Permissions::ATTACH_FILES);
                let left = if with_files { 0 } else { m.attachments.len() };
                jobs.push((id, text(left), with_files));
            }
            let refused = jobs.iter().find_map(|(_, text, _)| s.message_refusal(text));
            refused.map_or_else(|| Ok((jobs, m.attachments.clone())), Err)
        };
        let (jobs, files) = match refused {
            Ok(work) => work,
            Err(why) => {
                if let Some(state) = &mut self.forward {
                    state.error = Some(why);
                }
                cx.notify();
                return;
            }
        };
        if let Some(state) = &mut self.forward {
            state.busy = true;
            state.error = None;
        }
        cx.notify();
        self.next_upload += 1;
        let dir = crate::open::paste_dir().join(format!(
            "forward-{}-{}",
            std::process::id(),
            self.next_upload
        ));
        let core = self.core.clone();
        let target = inst.clone();
        self.run(
            cx,
            async move {
                let done = carry(&core, &target, &dir, &files, jobs).await;
                // What was said in an encrypted chat should not stay readable on the disk.
                let _ = tokio::fs::remove_dir_all(&dir).await;
                done
            },
            move |this, result, _, cx| this.forwarded(&inst, result, cx),
        );
    }

    fn forwarded(
        &mut self,
        inst: &InstanceId,
        result: Result<Vec<(Id, String, Vec<Attachment>)>, String>,
        cx: &mut Context<Self>,
    ) {
        let ready = match result {
            Ok(ready) => ready,
            Err(err) => {
                match &mut self.forward {
                    Some(state) => {
                        state.busy = false;
                        state.error = Some(err);
                    }
                    None => self.error(format!("could not forward: {err}"), cx),
                }
                return;
            }
        };
        let mut failed = None;
        for (to, content, attachments) in ready {
            let draft = Draft {
                content,
                reply_to: None,
                attachments,
                poll: None,
            };
            if let Err(err) = self.core.send_message(inst, to, draft) {
                failed = Some(err.to_string());
            }
            let key = (inst.clone(), to);
            if self.chats.contains_key(&key) {
                self.sync_rows(&key);
            }
        }
        self.close_later("forward", |s| s.forward = None, cx);
        match failed {
            None => self.success("Forwarded", cx),
            Some(err) => self.error(format!("could not forward: {err}"), cx),
        }
    }

    pub fn render_forward(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.forward.as_ref()?;
        let query = state.find.read(cx).value().trim().to_owned();
        let found: Vec<(Id, String, String)> = matching(&state.entries, &query)
            .into_iter()
            .filter_map(|e| Some((chat(e)?, e.label.clone(), e.detail.clone())))
            .filter(|(id, ..)| !state.chosen.contains(id))
            .collect();
        let more = found.len().saturating_sub(SHOWN);
        let list: Vec<AnyElement> = (found.into_iter().take(SHOWN))
            .map(|(id, name, detail)| {
                crate::ui::list_row(self, format!("forward-{id}"), false, 36., cx)
                    .aria_label(format!("{name}, {detail}"))
                    .child(div().min_w_0().truncate().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(detail),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_chat(id, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let nothing = list.is_empty().then(|| paragraph("No other chat found."));
        let chosen: Vec<AnyElement> = (state.chosen.iter())
            .filter_map(|id| {
                let id = *id;
                let entry = state.entries.iter().find(|e| chat(e) == Some(id))?;
                let chip = crate::ui::chip(
                    self,
                    format!("forward-to-{id}"),
                    entry.label.clone(),
                    true,
                    cx,
                );
                Some(
                    chip.tip("Take out")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_chat(id, window, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect();
        // What was encrypted would not be any more: said before it goes out, not after.
        let store = self.core.store();
        let open_chats: Vec<String> = (store.instance(&state.inst))
            .filter(|s| s.channel_encrypted(state.from))
            .map(|s| {
                (state.chosen.iter())
                    .filter(|id| !s.channel_encrypted(**id))
                    .filter_map(|id| state.entries.iter().find(|e| chat(e) == Some(*id)))
                    .map(|e| e.label.clone())
                    .collect()
            })
            .unwrap_or_default();
        drop(store);
        let warning = (!open_chats.is_empty()).then(|| {
            div()
                .text_size(theme::secondary_size())
                .text_color(theme::warning())
                .child(format!(
                    "Not encrypted: {}. The server can read what you forward there.",
                    open_chats.join(", ")
                ))
        });
        Some(dialog(
            "forward",
            440.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(heading("Forward"))
                .when(!chosen.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap(px(6.)).children(chosen))
                })
                .child(
                    crate::ui::TextField::new(&state.find)
                        .large()
                        .render(self, cx),
                )
                .child(div().flex().flex_col().children(list).children(nothing))
                .children((more > 0).then(|| paragraph(format!("{more} more: type a name."))))
                .child(
                    crate::ui::TextField::new(&state.comment)
                        .large()
                        .render(self, cx),
                )
                .children(warning)
                .children((state.error.clone()).map(|e| error_line(self, "forward-error", e, cx)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            crate::ui::Button::new("forward-cancel", "Cancel")
                                .on_click(|this, _, cx| {
                                    this.close_later("forward", |s| s.forward = None, cx);
                                    cx.notify();
                                })
                                .render(self, cx),
                        )
                        .child(
                            crate::ui::Button::new(
                                "forward-go",
                                if state.busy {
                                    "Please wait…"
                                } else {
                                    "Forward"
                                },
                            )
                            .primary()
                            .disabled(state.busy || state.chosen.is_empty())
                            .on_click(|this, _, cx| this.submit_forward(cx))
                            .render(self, cx),
                        ),
                ),
        ))
    }
}

/// Uploads the message's files again for each chat: a file belongs to one message, and in an
/// encrypted chat to its key. Each is downloaded once.
async fn carry(
    core: &Core,
    inst: &str,
    dir: &std::path::Path,
    files: &[Attachment],
    jobs: Vec<(Id, String, bool)>,
) -> Result<Vec<(Id, String, Vec<Attachment>)>, String> {
    let mut here: Vec<(PathBuf, FileInfo, &Attachment)> = Vec::new();
    if jobs.iter().any(|(_, _, with_files)| *with_files) {
        for (n, file) in files.iter().enumerate() {
            let bytes = (core.download(inst, file).await).map_err(|e| e.to_string())?;
            // A folder each: two files may have one name, which is the name they are sent with.
            let folder = dir.join(n.to_string());
            (tokio::fs::create_dir_all(&folder).await).map_err(|e| e.to_string())?;
            let path = folder.join(crate::open::safe_filename(&file.filename));
            (tokio::fs::write(&path, bytes).await).map_err(|e| e.to_string())?;
            let video = file.content_type.starts_with("video/");
            let poster = match video && crate::channel::has_poster(file) {
                true => core.thumbnail(inst, file).await.ok(),
                false => None,
            };
            let info = FileInfo {
                size: file.width.zip(file.height),
                poster,
                waveform: file.waveform.clone(),
                duration_ms: file.duration_ms,
            };
            here.push((path, info, file));
        }
    }
    let mut out = Vec::new();
    for (to, text, with_files) in jobs {
        let mut sent = Vec::new();
        for (path, info, original) in here.iter().filter(|_| with_files) {
            let mut new = (core.upload_to(inst, to, path, info.clone()).await)
                .map_err(|e| format!("{}: {e}", original.filename))?;
            if let (Some(new), Some(old)) = (&mut new.sealed, &original.sealed) {
                new.spoiler = old.spoiler;
                new.alt.clone_from(&old.alt);
            }
            sent.push(new);
        }
        out.push((to, text, sent));
    }
    Ok(out)
}
