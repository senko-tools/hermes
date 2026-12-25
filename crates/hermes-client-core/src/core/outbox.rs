//! The outbox: messages sent while the server is busy or away wait here, and one task per
//! instance sends them one at a time, in order. A message shows as pending right away and is
//! replaced by the real one when the server accepts it.

use super::*;

/// The messages waiting to be sent: `(channel, local id)`, oldest first.
#[derive(Debug, Default)]
pub(super) struct Outbox {
    queue: Mutex<VecDeque<(Id, LocalId)>>,
    wake: Notify,
}

impl Outbox {
    fn len(&self) -> usize {
        self.queue.lock_any().len()
    }

    /// Adds a message at the end and wakes the sending task.
    fn push(&self, channel: Id, local_id: LocalId) {
        self.queue.lock_any().push_back((channel, local_id));
        self.wake.notify_one();
    }

    /// Puts back a message that could not be sent yet, to be the next one tried.
    fn requeue_front(&self, channel: Id, local_id: LocalId) {
        self.queue.lock_any().push_front((channel, local_id));
    }

    fn pop(&self) -> Option<(Id, LocalId)> {
        self.queue.lock_any().pop_front()
    }

    fn remove(&self, local_id: LocalId) {
        self.queue.lock_any().retain(|&(_, id)| id != local_id);
    }

    /// Wakes the sending task, for one that waits for a reconnect.
    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }
}

/// What happens to a message whose send (or sealing) failed.
#[derive(Debug, PartialEq, Eq)]
enum AfterFailure {
    /// Tried again soon, still first in line; `queued`: it shows as waiting meanwhile.
    Retry { wait: Duration, queued: bool },
    /// The channel moved to a newer key: sealed again under that one and sent at once.
    Reseal,
    /// Not sent: the person sees why and can try again.
    Failed(String),
}

/// How many times in a row a message is sealed again for a channel whose key keeps changing.
const MAX_RESEALS: u8 = 3;

/// What to do after `err`: `sealed` says the message was encrypted, `reseals` how many times it
/// was sealed again already.
fn after_failure(err: &CoreError, sealed: bool, reseals: u8) -> AfterFailure {
    let api = match err {
        CoreError::Rest(rest::Error::Api(api)) => Some(api),
        _ => None,
    };
    match api {
        Some(api) if api.code == ErrorCode::Conflict && sealed && reseals < MAX_RESEALS => {
            AfterFailure::Reseal
        }
        Some(api) if api.code == ErrorCode::RateLimited => AfterFailure::Retry {
            wait: Duration::from_millis(api.retry_after_ms.unwrap_or(1000).clamp(100, 60_000)),
            queued: false,
        },
        _ if matches!(err, CoreError::Rest(e) if e.is_network()) => AfterFailure::Retry {
            wait: Duration::from_secs(2),
            queued: true,
        },
        _ => AfterFailure::Failed(err.to_string()),
    }
}

impl Core {
    /// Sends a message optimistically: it shows up as pending right away and is replaced by the
    /// real one when the server accepts it. While disconnected, up to [`MAX_QUEUED`] messages
    /// queue up.
    pub fn send_message(&self, inst: &str, channel: Id, draft: Draft) -> Result<LocalId> {
        self.refuse_feed(inst, channel)?;
        let handle = self.handle_or_err(inst)?;
        let local_id = self.inner.next_local.fetch_add(1, Ordering::Relaxed);
        let state = if handle.outbox.len() >= MAX_QUEUED {
            PendingState::Failed("Too many unsent messages".into())
        } else if *handle.connected.borrow() {
            PendingState::Sending
        } else {
            PendingState::Queued
        };
        let failed = matches!(state, PendingState::Failed(_));
        let pending = PendingMessage {
            local_id,
            nonce: uuid_v4(),
            channel_id: channel,
            content: draft.content,
            reply_to: draft.reply_to,
            attachments: draft.attachments,
            poll: draft.poll,
            state,
            created_at: now_ms(),
        };
        self.with_store(inst, |s| s.add_pending(pending));
        self.changed(inst, [Changed::Messages(channel)]);
        if !failed {
            handle.outbox.push(channel, local_id);
        }
        Ok(local_id)
    }

    /// Sends a failed message again.
    pub fn retry_message(&self, inst: &str, channel: Id, local_id: LocalId) -> Result<()> {
        let handle = self.handle_or_err(inst)?;
        let found = self.with_store(inst, |s| {
            s.pending_mut(channel, local_id)
                .map(|p| p.state = PendingState::Queued)
                .is_some()
        });
        if found == Some(true) {
            handle.outbox.push(channel, local_id);
            self.changed(inst, [Changed::Messages(channel)]);
        }
        Ok(())
    }

    /// Deletes a pending (failed or queued) message without sending it.
    pub fn discard_message(&self, inst: &str, channel: Id, local_id: LocalId) {
        if let Some(handle) = self.handle(inst) {
            handle.outbox.remove(local_id);
        }
        self.with_store(inst, |s| s.remove_pending(channel, local_id));
        self.changed(inst, [Changed::Messages(channel)]);
    }

    fn set_pending_state(&self, inst: &str, channel: Id, local_id: LocalId, state: PendingState) {
        self.with_store(inst, |s| {
            if let Some(p) = s.pending_mut(channel, local_id) {
                p.state = state;
            }
        });
        self.changed(inst, [Changed::Messages(channel)]);
    }

    /// The request for a pending message, marked as sending; `None` if it was discarded.
    fn take_for_sending(
        &self,
        inst: &str,
        channel: Id,
        local_id: LocalId,
    ) -> Option<(hermes_proto::api::SendMessageRequest, Vec<Attachment>)> {
        let request = self.with_store(inst, |s| {
            s.pending_mut(channel, local_id).map(|p| {
                p.state = PendingState::Sending;
                let attachment_ids = p
                    .attachments
                    .iter()
                    .flat_map(|a| {
                        // A sealed file's encrypted thumbnail is an upload of its own.
                        let thumb = a.sealed.as_ref().and_then(|s| s.thumb.as_ref());
                        std::iter::once(a.id).chain(thumb.map(|t| t.id))
                    })
                    .collect();
                let request = hermes_proto::api::SendMessageRequest {
                    content: p.content.clone(),
                    nonce: p.nonce.clone(),
                    reply_to_id: p.reply_to,
                    attachment_ids,
                    e2ee: None,
                    mentions: None,
                    poll: p.poll.clone(),
                };
                (request, p.attachments.clone())
            })
        });
        let found = request.flatten();
        if found.is_some() {
            self.changed(inst, [Changed::Messages(channel)]);
        }
        found
    }

    /// Seals `request` for an encrypted channel: what is encrypted here leaves this device
    /// sealed, or not at all.
    async fn seal_request(
        &self,
        inst: &str,
        channel: Id,
        request: &mut hermes_proto::api::SendMessageRequest,
        attachments: &[Attachment],
    ) -> Result<()> {
        let options = request
            .poll
            .as_mut()
            .map(|p| std::mem::take(&mut p.options));
        let envelope = self
            .seal(
                inst,
                channel,
                &request.content,
                attachments,
                request.reply_to_id,
                None,
                options.unwrap_or_default(),
            )
            .await?;
        if !self.channel_is_private(inst, channel) {
            request.mentions = Some(markup::extract_mentions(&request.content));
        }
        request.content.clear();
        request.e2ee = Some(envelope);
        Ok(())
    }

    /// Sends queued messages one at a time, in order, while connected.
    pub(super) async fn outbox(self, inst: InstanceId, handle: Arc<InstanceHandle>) {
        let mut connected = handle.connected.subscribe();
        // Times in a row the channel had a newer key than the message was sealed with.
        let mut reseals = 0u8;
        loop {
            // Stop when the instance was removed or replaced.
            if !self.handle(&inst).is_some_and(|h| Arc::ptr_eq(&h, &handle)) {
                return;
            }
            if !*connected.borrow_and_update() {
                tokio::select! {
                    r = connected.changed() => if r.is_err() { return },
                    () = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                continue;
            }
            let Some((channel, local_id)) = handle.outbox.pop() else {
                tokio::select! {
                    () = handle.outbox.wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                continue;
            };
            let Some((mut request, attachments)) = self.take_for_sending(&inst, channel, local_id)
            else {
                continue; // discarded meanwhile
            };
            let sealed = self.channel_is_encrypted(&inst, channel);
            let text = request.content.clone();
            let sent = if let Err(err) = self.refuse_feed(&inst, channel) {
                Err(err)
            } else if sealed {
                match self
                    .seal_request(&inst, channel, &mut request, &attachments)
                    .await
                {
                    Ok(()) => handle
                        .rest
                        .send_message(channel, &request)
                        .await
                        .map_err(CoreError::from),
                    Err(err) => Err(err),
                }
            } else {
                handle
                    .rest
                    .send_message(channel, &request)
                    .await
                    .map_err(CoreError::from)
            };
            let err = match sent {
                Ok(mut message) => {
                    reseals = 0;
                    self.open_message(&inst, &mut message).await;
                    let id = message.id;
                    self.with_store(&inst, |s| s.resolve_pending(local_id, message));
                    self.changed(
                        &inst,
                        [Changed::Messages(channel), Changed::ReadState(channel)],
                    );
                    self.mark_read(&inst, channel, id);
                    if sealed {
                        self.tell_named_bots(&inst, channel, id, &text);
                    }
                    continue;
                }
                Err(err) => err,
            };
            match after_failure(&err, request.e2ee.is_some(), reseals) {
                AfterFailure::Reseal => {
                    reseals += 1;
                    self.key_epoch_changed(&inst, channel);
                    handle.outbox.requeue_front(channel, local_id);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                AfterFailure::Retry { wait, queued } => {
                    handle.outbox.requeue_front(channel, local_id);
                    if queued {
                        self.set_pending_state(&inst, channel, local_id, PendingState::Queued);
                    }
                    tokio::time::sleep(wait).await;
                }
                AfterFailure::Failed(why) => {
                    self.set_pending_state(&inst, channel, local_id, PendingState::Failed(why));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(code: ErrorCode, retry_after_ms: Option<u64>) -> CoreError {
        let mut err = hermes_proto::ApiError::new(code, "no");
        err.retry_after_ms = retry_after_ms;
        CoreError::Rest(rest::Error::Api(err))
    }

    #[test]
    fn a_changed_key_seals_again_a_few_times_then_fails() {
        let conflict = api(ErrorCode::Conflict, None);
        assert_eq!(after_failure(&conflict, true, 0), AfterFailure::Reseal);
        assert_eq!(after_failure(&conflict, true, 2), AfterFailure::Reseal);
        assert!(matches!(
            after_failure(&conflict, true, MAX_RESEALS),
            AfterFailure::Failed(_)
        ));
        // A plain message has no key to change.
        assert!(matches!(
            after_failure(&conflict, false, 0),
            AfterFailure::Failed(_)
        ));
    }

    #[test]
    fn a_rate_limit_waits_as_long_as_the_server_says_within_bounds() {
        let wait = |ms| match after_failure(&api(ErrorCode::RateLimited, ms), false, 0) {
            AfterFailure::Retry { wait, queued } => {
                assert!(!queued, "it is still being sent");
                wait.as_millis()
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(wait(Some(2500)), 2500);
        assert_eq!(wait(None), 1000);
        assert_eq!(wait(Some(5)), 100);
        assert_eq!(wait(Some(10_000_000)), 60_000);
    }

    #[test]
    fn other_refusals_fail_with_the_reason() {
        let err = api(ErrorCode::MissingPermission, None);
        assert_eq!(
            after_failure(&err, false, 0),
            AfterFailure::Failed(err.to_string())
        );
    }

    #[test]
    fn the_queue_keeps_order_and_puts_retries_first() {
        let outbox = Outbox::default();
        outbox.push(Id(1), 10);
        outbox.push(Id(1), 11);
        outbox.push(Id(2), 12);
        let first = outbox.pop().unwrap();
        assert_eq!(first, (Id(1), 10));
        outbox.requeue_front(first.0, first.1);
        outbox.remove(11);
        assert_eq!(outbox.len(), 2);
        assert_eq!(outbox.pop(), Some((Id(1), 10)));
        assert_eq!(outbox.pop(), Some((Id(2), 12)));
        assert_eq!(outbox.pop(), None);
    }
}
