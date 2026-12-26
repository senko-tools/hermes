//! My messages as text anyone can read. The server's export holds encrypted messages as they are
//! stored; here they are fetched again and opened on this device.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use hermes_proto::api::HistoryQuery;
use hermes_proto::e2ee::MessageLock;
use hermes_proto::id::Id;
use hermes_proto::models::Message;
use serde::Deserialize;

use crate::core::{Core, CoreError, Result};
use crate::progress::Progress;
use crate::{time, view};

/// Messages asked for at once, and the pause after each page, so the server hardly notices.
const PAGE: u32 = 100;
const PAUSE: Duration = Duration::from_millis(100);

/// What is read of the server's export.
#[derive(Deserialize)]
struct Exported {
    messages: Vec<ExportedMessage>,
}

#[derive(Deserialize)]
struct ExportedMessage {
    id: Id,
    channel_id: Id,
    content: String,
    sealed: bool,
    deleted: bool,
}

/// One place's part of the text.
#[derive(Default)]
struct Place {
    title: String,
    lines: BTreeMap<Id, String>,
    /// Encrypted, and this device cannot open them.
    closed: usize,
}

impl Core {
    /// Everything I wrote that can still be read, by place, oldest first.
    pub async fn readable_export(&self, inst: &str, offset_secs: i64) -> Result<String> {
        let rest = self.rest(inst)?;
        let bytes = rest.export_account().await?;
        let export: Exported = serde_json::from_slice(&bytes)
            .map_err(|err| CoreError::Refused(format!("the export could not be read: {err}")))?;
        let mut by_channel: BTreeMap<Id, Vec<ExportedMessage>> = BTreeMap::new();
        for message in export.messages.into_iter().filter(|m| !m.deleted) {
            by_channel
                .entry(message.channel_id)
                .or_default()
                .push(message);
        }
        let watched = Progress::watched();
        if let Some(progress) = &watched {
            progress.expect(by_channel.values().map(|m| m.len() as u64).sum());
        }
        let mut places = Vec::new();
        for (channel, messages) in by_channel {
            let title = self.place_title(inst, channel);
            let mut place = Place {
                title: (title.clone()).unwrap_or_else(|| "Places you are no longer in".to_owned()),
                ..Place::default()
            };
            let count = messages.len();
            let mut wanted: BTreeSet<Id> = messages.iter().map(|m| m.id).collect();
            // What the export says in clear needs no second look, except for its files.
            for m in messages
                .iter()
                .filter(|m| !m.sealed && !m.content.is_empty())
            {
                place
                    .lines
                    .insert(m.id, line(m.id, &m.content, &[], offset_secs));
                wanted.remove(&m.id);
            }
            if title.is_some() {
                self.open_wanted(inst, channel, wanted, offset_secs, &mut place)
                    .await?;
            } else {
                place.closed = wanted.len();
            }
            if let Some(progress) = &watched {
                progress.add(count);
            }
            places.push(place);
        }
        Ok(text(&places))
    }

    fn place_title(&self, inst: &str, channel: Id) -> Option<String> {
        let store = self.store();
        let s = store.instance(inst)?;
        let title = view::channel_title(s, s.channel(channel)?);
        let space = s.space_of(channel).and_then(|id| s.spaces.get(&id));
        Some(match space {
            Some(space) => format!("{title} in {}", space.space.name),
            None => title,
        })
    }

    /// Fetches the messages `wanted` of a channel, whole pages at a time, and opens them.
    async fn open_wanted(
        &self,
        inst: &str,
        channel: Id,
        mut wanted: BTreeSet<Id>,
        offset_secs: i64,
        place: &mut Place,
    ) -> Result<()> {
        let rest = self.rest(inst)?;
        while let Some(first) = wanted.pop_first() {
            let query = HistoryQuery {
                // The page starts with the first one still missing.
                after: Some(Id(first.0.saturating_sub(1))),
                limit: Some(PAGE),
                ..HistoryQuery::default()
            };
            let mut page = rest.messages(channel, &query).await?;
            page.retain(|m| m.id == first || wanted.remove(&m.id));
            self.open_messages(inst, &mut page).await;
            for m in &page {
                match m.lock {
                    MessageLock::Plain | MessageLock::Sealed | MessageLock::Unsealed => {
                        let files = files(m);
                        let line = line(m.id, &m.content, &files, offset_secs);
                        place.lines.insert(m.id, line);
                    }
                    MessageLock::NotForThisDevice | MessageLock::Tampered => place.closed += 1,
                }
            }
            tokio::time::sleep(PAUSE).await;
        }
        Ok(())
    }
}

fn files(m: &Message) -> Vec<String> {
    m.attachments.iter().map(|a| a.filename.clone()).collect()
}

/// A message's line: when, what, and the names of its files. More lines are set in.
fn line(id: Id, content: &str, files: &[String], offset_secs: i64) -> String {
    let at = i64::try_from(id.timestamp_ms()).unwrap_or(0);
    let mut out = time::format(at, "%Y-%m-%d %H:%M", offset_secs);
    out.push_str("  ");
    out.push_str(&content.replace('\n', "\n                  "));
    for file in files {
        let _ = write!(out, " [file: {file}]");
    }
    out
}

fn text(places: &[Place]) -> String {
    let mut out = String::from(
        "My messages in Hermes. This file is not encrypted: anyone who has it can read it.\n",
    );
    for place in places {
        let _ = write!(out, "\n== {} ==\n", place.title);
        for line in place.lines.values() {
            out.push_str(line);
            out.push('\n');
        }
        match place.closed {
            0 => {}
            1 => out.push_str("(1 encrypted message can't be opened on this device)\n"),
            n => {
                let _ = writeln!(
                    out,
                    "({n} encrypted messages can't be opened on this device)"
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_by_place_and_says_what_is_missing() {
        let id = Id::min_at_unix_ms(1_790_000_000_000);
        let mut place = Place {
            title: "#general in Home".into(),
            closed: 2,
            ..Place::default()
        };
        (place.lines).insert(id, line(id, "hello\nthere", &["cat.png".into()], 0));
        let text = text(&[place]);
        assert!(text.contains("not encrypted"));
        assert!(text.contains("== #general in Home ==\n2026-09-21 14:13  hello\n"));
        assert!(text.contains("                  there [file: cat.png]\n"));
        assert!(text.contains("(2 encrypted messages can't be opened"));
    }
}
