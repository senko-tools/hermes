Who shares is told only on the control stream, never on the gateway: only people in the call
know about a share or receive it. Each frame is one H.264 access unit (Annex B), sent on its own
**unidirectional stream**: a 12-byte header, the bitstream, then the end of the stream. Peers may
have at most 32 such streams open at once, and both sides read them one at a time in the order
they were opened, so frames stay in order. Both ends accept 4 MiB in flight per stream and 16 MiB
per connection, and buffer at most 4 MiB to send.

# Hermes protocol reference

Human-readable reference for everything on the wire. The source of truth is the `hermes-proto`
crate; this file is kept in sync with it. Protocol version: **1**.

- [Conventions](#conventions)
- [REST](#rest)
- [Gateway (WebSocket)](#gateway-websocket)
- [Voice](#voice)

---

## Conventions

- **IDs** are 64-bit snowflakes, sent as **decimal strings** (`"1234567890"`) because JavaScript
  numbers cannot hold them.
- **Timestamps** are Unix milliseconds (numbers).
- **Permissions** are a `u64` bit set sent as a decimal string (see PLAN.md section 8.1 for the
  bits).
- JSON field names are `snake_case`; enum values are `snake_case` strings.
- Default port **7700**: TCP for HTTPS/WSS, UDP for QUIC voice.

### Versions and compatibility

A server update must not break the clients people already have, and a new client must still
work on a server that hasn't been updated yet (`hermes_proto::compat`).

- `protocol_version` (now 2) changes only for a change that breaks older peers. A server accepts
  any client `>= MIN_CLIENT_PROTOCOL`, and a client accepts any server `>= MIN_SERVER_PROTOCOL`.
  Close code 4010 means the client is older than that floor.
- Everything else is additive: new fields (always optional, with a default), new ops (peers that
  don't know them skip the frame), and new enum values. Enums only a server sends fall back to a
  known value: an unknown status reads as `offline`, a message kind as `default` (its content is
  shown), an error code as `BAD_REQUEST` (its `message` still explains), a voice kick reason as
  `disconnected`. Channel kinds and audit actions get `unknown`, and clients hide unknown
  channels. Enums a client sends too stay strict, so a server refuses what it doesn't know. Where
  a client reads one, the field falls back instead: `ready.privacy` to the defaults and
  `registration_mode` to `invite_only`.
- Lists in `ready` and in REST answers are read item by item: an item a client can't read is
  dropped, and the rest of the list is kept.
- `GET /instance` and `ready.instance` carry `features: [string]`, what the server can do beyond
  protocol 2. A client only offers what the server lists. A server from before the list sends
  none, so a client treats it as having none of them.
- `crates/hermes-proto/tests/compat/<version>/` holds what each release's server sent, and the
  tests read every folder with the current types. Each release adds its own folder.

## REST

Base path `/api/v1`, JSON bodies, `Authorization: Bearer hms_…`. The endpoint list is PLAN.md
section 10.

Errors always look like:

```json
{ "error": { "code": "MISSING_PERMISSION", "message": "You need SPEAK in this channel", "retry_after_ms": null } }
```

`VALIDATION_FAILED` adds `"fields": { "name": "what is wrong" }`; `RATE_LIMITED` (HTTP 429) sets
`retry_after_ms`. It also answers when the server is too busy (`limits.max_inflight_requests`), with
`retry_after_ms: 1000`.

| Code | HTTP |
|---|---|
| `BAD_REQUEST`, `VALIDATION_FAILED` | 400 |
| `UNAUTHORIZED`, `INVALID_CREDENTIALS` | 401 |
| `ACCOUNT_DISABLED`, `MISSING_PERMISSION`, `REGISTRATION_CLOSED`, `BANNED`, `VOICE_DISABLED` | 403 |
| `NOT_FOUND`, `INVITE_INVALID` | 404 |
| `CONFLICT`, `VOICE_FULL` | 409 |
| `PAYLOAD_TOO_LARGE` | 413 |
| `RATE_LIMITED` | 429 |
| `STORAGE_FULL` | 507 |
| `INTERNAL` | 500 |

Spaces and channels you cannot see answer `NOT_FOUND`; missing permissions on visible ones answer
`MISSING_PERMISSION`.

### User, search and admin endpoints

| Request | Response | Notes |
|---|---|---|
| `PATCH /users/@me` `{display_name?, avatar_id?, status_text?}` | `CurrentUser` | `null` clears a field; `display_name` 1–32, `status_text` ≤ 128 chars; `avatar_id` must be an image you uploaded; sends `user_update` to everyone sharing a space or DM |
| `GET /users/{id}` | `User` + `{mutual_space_ids}` | yourself, or someone you share a space or DM with; else `NOT_FOUND` |
| `GET /users/@me/mentions` `?before&limit` | `[Message]`, newest first | messages in channels you can read that mention you, one of your roles, `@everyone` or `@here`; your own are left out (an addition to PLAN.md section 10) |
| `PUT /users/@me/notification-settings/{target_id}` `{level, muted_until?}` | 204 | a space you are in or a channel you can see; `muted_until`: `null`, `-1` (forever) or Unix ms; sends `notification_settings_update` |
| `DELETE /users/@me/notification-settings/{target_id}` | 204 | back to the default; sends `notification_settings_delete {target_id}` (an addition to PLAN.md section 10) |
| `GET /search` `?q&space_id?&channel_id?&author_id?&before?&limit?` | `{messages, total}`, newest first | every word must match as a prefix; only channels with `VIEW_CHANNEL` + `READ_HISTORY` (DMs you are in); deleted messages never match; an empty `q` is `VALIDATION_FAILED` |
| `GET /users/@me/privacy` | `{dm_from, message_requests}` | `dm_from`: `everyone` (default), `spaces` (people sharing a space with you) or `nobody`; `message_requests` (default `true`) (an addition to PLAN.md section 10) |
| `PATCH /users/@me/privacy` `{dm_from?, message_requests?}` | `{dm_from, message_requests}` | sends `privacy_update` to your sessions; existing DMs are unchanged |
| `GET /admin/users` `?after&limit` | `[User + {disabled, instance_admin}]` | instance admins only |
| `PATCH /admin/users/{id}` `{disabled?, instance_admin?}` | 204 | instance admins only; disabling signs the user out everywhere; admins cannot disable or demote themselves |

### Message endpoints

| Request | Response | Notes |
|---|---|---|
| `DELETE /channels/{id}/messages/{mid}/attachments/{aid}` | `{message}` | takes one file off a message: its author, or `MANAGE_MESSAGES` (audited as `attachment_remove`); the file is deleted. A message with text keeps it; one with no text and no files left is deleted (`message: null`, `message_delete`), else `message_update` and, unless encrypted, a new `edited_at`. An encrypted message's text is unknown to the server: its author's client deletes it when nothing would be left, and seals it again without the file (an addition to PLAN.md section 10) |
| `PATCH /channels/{id}/messages/{mid}` `{content}` | `Message` | `content` may be empty only while the message has files; a poll can't be edited |
| `PUT /channels/{id}/messages/{mid}/poll/votes` `{choices}` | 204 | all my choices, from 0; `[]` takes my vote back. Anyone who can read the channel; one choice unless `multiple`; refused once it ended (feature `polls`) |
| `POST /channels/{id}/messages/{mid}/poll/close` | 204 | ends the poll: its author, or `MANAGE_MESSAGES` |
| `POST /channels/{id}/messages/{mid}/thread` | `{channel, messages}` | the message's thread, started if there is none (starting one needs `SEND_MESSAGES`); only in a server's text channels (feature `threads`) |
| `GET /channels/{id}/threads` | `[{thread, root}]` | the channel's threads with the messages they start from, those written in last first, 100 at most |
| `GET /threads/{id}` | `{channel, messages}` | one thread, by its ID |
| `GET /admin/settings` | `{registration_mode, values, file_values, owner_only}` | instance admins (feature `live_settings`); `values` by config key, `file_values` what the config file says where it differs |
| `PATCH /admin/settings` `{registration_mode?, values?}` | as `GET` | only what is named changes, all or nothing; null goes back to the config file; `owner_only` keys need an instance owner. Sends `instance_update` to everyone |
| `GET /channels/{id}/webhooks` | `[{id, channel_id, name, created_by, created_at, last_used_at?}]` | a feed channel's webhooks (`MANAGE_CHANNELS`, feature `webhooks`) |
| `POST /channels/{id}/webhooks` `{name}` | `{webhook, token}` | the only time the token shows; 20 per channel at most |
| `DELETE /channels/{id}/webhooks/{wid}` | 204 | what it posted stays |
| `POST /webhooks/{wid}/{token}` `{content, username?}` | 204 | a post from another program, without an account; see "Feed channels" |

### DM endpoints

| Request | Response | Notes |
|---|---|---|
| `POST /dms` `{recipient_ids}` | `Channel` | a new DM to someone whose `dm_from` leaves you out is a message request for them (their copy has `request: true`), or `MISSING_PERMISSION` if their `message_requests` is off; an existing 1:1 DM is always reused; the server's `dm_policy` applies first |
| `POST /dms/{id}/accept` | `Channel` | accepts your message request (`dm_update`, or `dm_create` if you had ignored it); sending a message in it accepts it too; no-op for other DMs |
| `DELETE /dms/{id}` | 204 | closes a 1:1 DM for you: `dm_delete {id}` to your sessions, and it leaves `GET /dms` and `ready`; a message or call ring in it, or `POST /dms` to the same person, reopens it with `dm_create` first; group DMs answer `BAD_REQUEST` (leave them with `DELETE /channels/{id}`) (an addition to PLAN.md section 10) |

### Voice endpoints

| Request | Response | Notes |
|---|---|---|
| `POST /voice/join` `{channel_id, self_mute?, self_deaf?}` | `{token, expires_in_secs: 30, quic: {host, port, cert_sha256}}` | voice channel, DM or group DM; `CONNECT`; `user_limit` unless `MOVE_MEMBERS`; `voice.max_users_per_room` always |
| `POST /voice/leave` | 204 | the QUIC connection gets `kicked {reason: "disconnected"}` |
| `PATCH /voice/@me` `{self_mute?, self_deaf?}` | 204 | no-op when not in voice |
| `POST /spaces/{id}/emojis` `{name, picture_id}` | `CustomEmoji {id, name}` | `MANAGE_SPACE`; at most 200, pictures up to 512 kB, names of 2 to 24 `a-z 0-9 _`. The ID is the picture's |
| `PATCH`/`DELETE /spaces/{id}/emojis/{eid}` `{name}` | `CustomEmoji` / 204 | `MANAGE_SPACE` |
| `PATCH /spaces/{id}/voice-states/{uid}` `{server_mute?, server_deaf?, channel_id?}` | 204 | `MUTE_MEMBERS` / `DEAFEN_MEMBERS` / `MOVE_MEMBERS` in the user's channel; `channel_id: null` disconnects. A mute or deafen lasts until it is taken back, also when they rejoin |
| `POST /channels/{id}/call/ring` `{user_ids?}` | 204 | DMs only; rings recipients not in the call |

`cert_sha256` is the voice certificate's SHA-256 as upper-case hex pairs joined with `:`.

## Gateway (WebSocket)

`wss://host:port/api/v1/gateway`, one JSON text frame per message:

```json
{ "op": "message_create", "s": 1042, "d": { } }
```

`s` is the sequence number of dispatch events and `null` for control ops.

### Lifecycle

1. Server: `hello {heartbeat_interval_ms: 30000}`.
2. Client: `identify {token, protocol_version: 2, client: {name, version, os}}` or
   `resume {token, session_id, last_seq}`.
3. Server: `ready {…}` after identify; after resume, every missed event and then `resumed {}`, or
   `invalid_session {resumable: false}` (identify again and replace your state).
4. Client: `heartbeat {last_seq}` every interval (±10 %); server: `heartbeat_ack {}`.

Client ops: `identify`, `resume`, `heartbeat`, `presence_update {status}`. Everything else is REST.

### `ready`

```json
{
  "session_id": "…",
  "user": { "id": "1", "username": "alice", "instance_admin": false, "…": "…" },
  "spaces": [ { "space": {}, "roles": [], "channels": [], "members": [], "voice_states": [] } ],
  "dms": [],
  "read_states": [],
  "presences": [],
  "notification_settings": [],
  "dm_voice_states": [],
  "voice": { "enabled": true, "quic_port": 7700, "cert_sha256": "3F:A9:…" },
  "instance": { "name": "…", "limits": { "max_upload_mb": 25, "max_message_length": 4000 } }
}
```

`presences` lists only users who are not offline. `dm_voice_states` holds the voice states of DM
and group DM calls you are a recipient of.

### Dispatch events

`message_create`, `message_update`, `message_delete {id, channel_id}`,
`message_delete_bulk {ids, channel_id}`, `reaction_add` / `reaction_remove`
`{message_id, channel_id, emoji, user_id}`,
`poll_update {message_id, channel_id, votes, voters, closes_at, mine}` (`mine` only to the one who voted), `typing_start {channel_id, user_id, timestamp}`,
`thread_update {channel, messages}`, `read_state_update`, `channel_create` / `channel_update`, `channel_delete {id, space_id}`,
`space_create` (full snapshot), `space_update`, `space_delete {id}`, `role_create` /
`role_update`, `role_delete {id, space_id}`, `space_emojis_update {space_id, emojis}`, `member_add` / `member_update`,
`member_remove {space_id, user_id}`, `user_update`, `presence_update`, `voice_state_update`,
`call_ring {channel_id, caller_id}`, `call_ring_stop {channel_id}`, `dm_create`, `dm_update`,
`dm_delete {id}`, `notification_settings_update`, `notification_settings_delete {target_id}`,
`privacy_update {dm_from, message_requests}` (own sessions).
`instance_update {name, limits, features, deletion_grace_days}`: as `ready.instance`, after an admin changed a setting.

A DM in `ready.dms`, `GET /dms`, `dm_create` and `dm_update` carries `request: true` when it is
a message request for you (the field is left out otherwise). A request is never rung and shares
no presence until accepted; ignoring one (`DELETE /dms/{id}`) closes it for good: its events
stop and new messages do not reopen it. `ready.privacy` holds your privacy settings.

`voice_state_update` carries a full `VoiceState`
`{user_id, channel_id, self_mute, self_deaf, server_mute, server_deaf, joined_at}`, or
`{user_id, channel_id: null}` when the user left voice. Moving between rooms sends the "left"
update for the old channel's viewers, then the new state.

### Close codes

| Code | Meaning | Client |
|---|---|---|
| 4000 | unknown error | reconnect |
| 4001 | unknown op | reconnect |
| 4002 | decode error | reconnect |
| 4003 | not authenticated | reconnect |
| 4004 | authentication failed | stop, show login |
| 4005 | already authenticated | reconnect |
| 4007 | invalid seq | identify fresh |
| 4008 | rate limited (too many ops, or identify/resume too often) | reconnect after 5 s |
| 4009 | session timed out / queue overflow | resume |
| 4010 | unsupported protocol version | stop, ask to update |
| 4011 | session revoked | stop, show login |
| 4100 | server restarting | reconnect with backoff |

## Voice

QUIC on UDP, same port number as HTTPS. ALPN `hermes-voice/1`, TLS 1.3, the certificate pinned to
`cert_sha256` (it is always self-signed; host names are not checked). Idle timeout 15 s,
keep-alive 5 s. One connection per instance, reused across rooms.

### Joining

1. `POST /voice/join` → token (single use, 30 s).
2. Connect and open **one bidirectional stream** (the control stream).
3. Send `auth {token, self_mute, self_deaf}` within 10 s → `ready`.
4. To change rooms on the same connection: `POST /voice/join` for the new channel, then
   `switch {token}` → `ready` for the new room.

### Control stream

Each frame is a `u32` big-endian length (at most 65536) followed by a JSON body
`{ "op": "…", "d": { … } }`.

Client → server:

| op | d |
|---|---|
| `auth` | `{token, self_mute, self_deaf}` (first message) |
| `switch` | `{token}` |
| `set_state` | `{self_mute, self_deaf}` |
| `ping` | `{t}` (echoed in `pong`) |
| `leave` | `{}` (leave the room, keep the connection) |
| `share_start` | `{}`: share my screen (needs `STREAM`; frames follow, see below) |
| `share_stop` | `{}` |
| `watch` | `{participant_id, watching}`: start or stop receiving someone's share |
| `request_keyframe` | `{participant_id}`: a frame of their share was lost (only while watching) |
| `camera_start`, `camera_stop` | `{low_layer?}`, `{}`: my camera, beside a share or without one (needs `STREAM`). The four camera ops only go to a server that said `cameras` |
| `watch_camera` | `{participant_id, watching, layer?}` |
| `request_camera_keyframe` | `{participant_id}` |

Server → client:

| op | d |
|---|---|
| `ready` | `{participant_id, room_id, bitrate, participants: [{participant_id, user_id}], sharing?: [participant_id]}` (the others in the room; `sharing`: those of them sharing their screen, left out when empty; `cameras`: true where the server forwards cameras; `filming?`: those whose camera is on) |
| `participant_joined` | `{participant_id, user_id}` |
| `participant_left` | `{participant_id}` |
| `server_state` | `{server_mute, server_deaf}` |
| `bitrate_changed` | `{bitrate}` |
| `moved` | `{token}`: a moderator moved you; `switch` with it |
| `kicked` | `{reason}`: `joined_elsewhere`, `disconnected`, `channel_deleted`, `removed` |
| `pong` | `{t}` |
| `error` | `{code, message}` (`ErrorCode` names) |
| `share_started` | `{participant_id}` |
| `share_stopped` | `{participant_id}` (also implied by `participant_left`; watchers must `watch` again when it restarts) |
| `keyframe_requested` | `{}`: send your next screen share frame as a keyframe |
| `share_watchers` | `{count}`: how many members watch your share; sent after `share_start` and whenever it changes. While it is 0 frames go nowhere, and clients stop capturing (clients that never receive it, from an older server, keep sending) |
| `camera_started`, `camera_stopped` | `{participant_id}` |
| `camera_keyframe_requested` | `{layer?, recovery?}` |
| `camera_watchers` | `{count, low}`: always sent after `camera_start` |

An invalid or expired `auth` token, or any op before `auth`, answers `error {code: "UNAUTHORIZED"}`
and the server closes the connection. After `kicked` or `leave` the connection stays open.

### Audio datagrams

QUIC datagrams, all integers big-endian, 11-byte header + one 20 ms Opus frame (48 kHz, mono):

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | version (high nibble, 1) and type (low nibble, 1 = audio) |
| 1 | 1 | flags: bit 0 = voice active (gate open); other bits 0 |
| 2 | 2 | sender ID: the participant ID (the server overwrites it) |
| 4 | 4 | timestamp in 48 kHz samples, random start, +960 per frame |
| 8 | 2 | sequence, +1 per packet, wraps |
| 10 | 1 | audio level, 0 = loud … 127 = silent (−dBov) |
| 11 | … | Opus payload |

The server drops datagrams that are malformed, larger than 1000 bytes, or from senders who are
muted (self or server) or lack `SPEAK`, and forwards the rest to everyone else in the room who is
not deafened. It never waits for a slow receiver.

### Screen shares and cameras

A camera's frames are sent like a share's, with type 4 in the header instead of 2, always as H.264.
Apps and servers that predate cameras never get them: a client only sends to a server that said
`cameras`, and the server only forwards to who asked with `watch_camera`. A frame is at most 512 KiB
and its picture at most 1280 pixels on a side; the server drops larger ones.

Who shares is told only on the control stream, never on the gateway: only people in the call
know about a share or receive it. Each frame is one H.264 access unit (Annex B), sent on its own
**unidirectional stream**: a 12-byte header, the bitstream, then the end of the stream. Peers may
have at most 8 such streams open at once, and both sides read them one at a time in the order
they were opened, so frames stay in order.

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | version (high nibble, 1) and type (low nibble, 2 = video) |
| 1 | 1 | flags: bit 0 = keyframe |
| 2 | 2 | sender ID (the server overwrites it) |
| 4 | 2 | width, even, 2–3840 |
| 6 | 2 | height, even, 2–3840 |
| 8 | 4 | milliseconds since the share started |

The server drops frames over 2 MiB (header included), arriving slower than 5 s, with a bad
header, from someone who does not share or lacks `STREAM` (rechecked every second), or beyond 60
per second on average (a token bucket that allows 10 frames of burst, so a sharer at exactly 60
never loses a frame to timer jitter), and sends the rest to the members watching the sharer. A
watcher whose queue (16 frames) is full loses the frame. After a lost frame (or a frame over the
rate, or when someone starts watching) that watcher gets nothing from the sharer until their next
keyframe, which the sharer is asked for with `keyframe_requested` (at most every 500 ms): frames
before it could not be decoded anyway.

### DM calls

Every DM and group DM has a room keyed by its channel ID. "Start call" = `POST /voice/join` +
`POST /channels/{id}/call/ring`. Recipients get `call_ring`; it stops with `call_ring_stop` when
they join, or for everyone when the caller leaves or the room empties. Clients stop ringing after
30 s on their own. A system message `"<name> started a call"` is posted when the room fills, and
`"Call ended · N min"` when it empties.

## End-to-end encryption

See [e2ee.md](e2ee.md). On the wire: `PUT /users/@me/devices` publishes this device's public keys,
`POST /users/devices` (`user_ids`) returns users' devices, and the gateway sends `devices_update`
(`user_id`, `devices`). `POST` and `PATCH` of DM messages take `e2ee` (an envelope) with empty `content`, and
messages carry it back. The voice control stream relays `voice_key` (`to` from the client, `from` from the
server, `key` opaque). Audio and video are packet version 2.

### Passwords

On servers with the feature `easy_sign_in` a client does not send passwords. `POST /auth/prelogin` (`username`)
returns `kdf` (`salt`, `memory_kib`, `passes`, `lanes`: Argon2id), missing for accounts from before. The client sends
the sign-in secret made with it wherever a password is asked for: `POST /auth/login` with `derived: true`,
`POST /users/@me/username`, `/users/@me/2fa...`, `/users/@me/delete`. `POST /auth/register` takes `kdf` and
`password_lock` (the locked key of a backup that starts empty). `POST /users/@me/password` takes `kdf`, `backup` (as in
`PUT /users/@me/key-backup`, stored in the same transaction) and `keep_sessions`; without `backup`, an existing password
lock is removed and `locks.relock` is set. A key backup has `locks` (`password`, `recovery`, `relock`); a `PUT` without
them keeps those there are. `PUT /users/@me/devices` takes `account: true` for the account's own key pair, which belongs
to no session and replaces the one before it. Its `vouch` (`by`, `signature`) is a device of the account saying so, and
is handed on in the device lists; the clients check it, not the server.

Email (404 where `GET /instance` says `"email": "off"`): `POST /auth/email-code` mails a code that
`POST /auth/register` takes with the address (`email`, `email_code`); `POST /auth/reset` takes a name or an address
and always answers 204; `POST /auth/reset/finish` takes the code, the new password (`kdf` as when registering) and
`totp` if the account has it, and signs out all sessions. `GET`/`POST /users/@me/email`, `/users/@me/email/confirm` and
`/users/@me/email/remove` are my own address, `POST /admin/email/test` is for instance admins. Codes work for 30
minutes and are kept as hashes.

## Friends and tags

`POST /users/@me/username` (`username`, `current_password`), `GET` and `POST /users/@me/friends` (`handle`),
`PUT` and `DELETE /users/@me/friends/{id}`; `ready.relationships`, `relationship_update`, `relationship_remove`.
Users have `discriminator` next to `username`, absent for accounts without a tag. `PATCH /admin/users/{id}` takes
`tagless`.

## Polls

A message sent with `poll: {count, options, multiple, duration_secs}` is a poll: its text is the question, and it has
no files. There are 2 to 10 options of at most 100 characters; `duration_secs` is a year at most, and absent for no
end. In an encrypted message `options` is empty and the texts are inside the envelope (`poll_options`), so the server
knows only how many there are. `message.poll` has `votes` (how many chose each option), `voters`, and `mine`.

## Threads

The replies to one message, in a channel of their own: `kind` is `thread`, `id` is the first message's ID, `parent_id`
its channel, and there is no name. Messages, read marks and typing work as in any channel. Permissions, slow mode and
channel keys are those of `parent_id`; a thread can't be changed or deleted by itself. Threads are not among a space's
`channels`: the most recent ones come as `threads` in the space snapshot, new and changed ones as `thread_update`, so
older clients never see them. `message.thread` is `{messages, last_message_id}` on a message with replies. Having a read
mark in a thread means following it: its first author, who started it, who wrote or was mentioned in it, and who read
it.

## Feed channels

A channel of `kind: feed` holds what webhooks post, and people only read it. It is never encrypted, since the server gets
the posts in clear, so a channel is made a feed or not and never changes. `POST /webhooks/{id}/{token}` takes
`{content, username?}` as JSON (`text` works for `content`), 30 a minute per webhook. Posts mention nobody. Their
messages have `webhook: true`, and `author` is the webhook, with its ID and the name it posted under. A wrong token
answers 404. The server keeps only a hash of the token, and leaves tokens out of its request log.

## Bots

See [bots.md](bots.md) and `hermes_proto::bots`; feature `bots`. A bot is a `User` with `bot`, the ID of its owner. It signs in
with its token as `Authorization: Bearer`, on the gateway too, and only the routes under `/bot` are open to it: the
others answer `403`. Its gateway sends it calls, its direct messages, changes of the keys of people it dealt with, the events ticked for it, and
`bot_update {}` when `GET /bot` has changed; nothing else.

| Call | What it does |
| --- | --- |
| `GET`/`POST /users/@me/bots`, `PATCH`/`DELETE /users/@me/bots/{id}` | my bots |
| `PUT /users/@me/bots/{id}/key` `{device}` | the bot's keys, vouched for by my device; gives a new `token` and ends the bot's sessions |
| `GET /bots/{id or name}` | a bot, before adding it. 404 unless it is mine, public, or somewhere I can see it |
| `GET /spaces/{id}/bots`, `PUT`/`DELETE /spaces/{id}/bots/{bot}` | the bots of a server; `lacks_key` lists the channels a bot was let in to but has no current key of. Changing them needs `MANAGE_SPACE`. `PUT {permissions, hears: {joins, moderation}}` makes whoever sends it the one the bot is held to |
| `PUT /channels/{id}/letterbox` | a member's app says what the letterbox of the current key is, signed |
| `POST /channels/{id}/bots/{bot}/calls` `{call, sealed}` | a command, a press or a mention, sealed to the bot; `400` when it is not running |
| `PUT`/`DELETE /channels/{id}/bots/{bot}/reading` | lets a bot read a channel, or no longer; needs `MANAGE_SPACE`. `PUT` takes what `POST …/keys/epochs` does, with a key for the bot, and starts that epoch |
| `GET /bot` | the bot itself: its servers, rights, channels and their letterboxes, and which it reads |
| `GET /bot/channels/{id}/keys?device=` | the keys of a channel it reads, from the one it was let in with |
| `PUT /bot/commands`, `POST /bot/devices` | its commands; the keys of people it may answer |
| `POST /bot/channels/{id}/messages`, `PATCH`/`DELETE …/{message}` | writes, and with `MANAGE_MESSAGES` deletes others' where it reads; with `e2ee` for the letterbox; `409 CONFLICT` when the channel has a newer key |
| `DELETE /bot/spaces/{id}/members/{uid}`, `PUT …/timeout`, `PUT`/`DELETE /bot/spaces/{id}/bans/{uid}` | like the routes for people, with the bot's rights and only on whom whoever added it could act |
| `POST /bot/calls/{call}/replies` `{user_id, sealed}` | an answer for one person, within 15 minutes and at most 20 for each call; not stored |

Events: `space_bots_update {space_id}` to members, `bot_reply {call, bot_id, channel_id, sealed}` to whoever asked, `bot_call
{call, channel_id, space_id, user, permissions, sealed}`, `bot_event {space_id, user, what, by, …}`,
`bot_read {space_id, keys_of, what, message, permissions}` (`what`: `written`, `edited`, or `deleted` with `channel_id` and `messages`)
and `bot_update {}` to the bot.

## App updates

Outside `/api/v1`, on servers with `[updates] enabled`, without an account. See [update-hosting.md](update-hosting.md).

| Endpoint | Answer | |
|---|---|---|
| `GET /updates/latest.json` | `{signed, signature}` | `signed` is JSON text: `{version, url, manifests, notes}` |
| `GET /updates/objects/{sha256}` | the file | ranges work |
| `POST /updates/publish` `{signed, signature}` | `{live, missing: [{hash, size}]}` | needs `accept_uploads`; 403 without a trusted signature, 409 if it is not newer |
| `PUT /updates/objects/{sha256}` | 204 | only what the release being published names |

## Channel keys

Encrypted server channels, see `docs/e2ee.md`. The types are in `hermes_proto::e2ee`.

| Call | What it does |
| --- | --- |
| `GET /channels/{id}/keys?device=` | current epoch, whether it must be replaced, the rules, this device's sealed keys, and the `checks` they must fit |
| `PUT /channels/{id}/keys` | hands keys of existing epochs to devices (`MANAGE_SPACE` if the channel is approved) |
| `GET /channels/{id}/keys/members` | who can read the channel, who holds its current key, and the `handovers` that let each device in |
| `POST /channels/{id}/keys/epochs` | starts the next epoch; `409 CONFLICT` if someone else got there first. In an approved channel only for someone with a key of the current epoch, or with `MANAGE_SPACE`. Keys for devices that do not exist are left out |
| `POST /channels/{id}/keys/requests` | this device lacks keys of the channel: `held` are the epochs it has, `rejected` those it was handed wrong keys for |
| `POST /channels/{id}/keys/requests/decline` | turns a device's request down (*Manage server*): `{ user_id, device }`. The device gets `channel_key_declined` and `declined` in `GET …/keys`; its request is listed again only after it asks with `again: true` |
| `POST /users/@me/key-requests` | asks for all keys this device lacks, in channels that share their past (feature `key_safety`) |
| `GET /users/@me/key-requests` | devices waiting for keys of channels I can read, with what each has (`held`) |
| `GET`/`PUT`/`DELETE /users/@me/key-backup` | my keys sealed with my recovery key; `PUT` names the version it was made from (`base_version`, 0 for none) and gets `409 CONFLICT` if that is not the current one |
| `GET`/`PUT /spaces/{id}/key-policy` | a server's rules; only its owner can change them |
| `GET`/`PUT /channels/{id}/key-policy` | what a channel changes of them; the owner or an administrator |

Gateway events: `channel_key_request`, `channel_keys_delivered`, `channel_key_declined`, `channel_key_epoch`. A message in a channel carries
`e2ee` with an `epoch`, which must be the current one, and not held by someone who can't read there any more (else `409 CONFLICT`), and `mentions`, since the server cannot
read them from the text. A reaction on an encrypted message is sealed (`e2-` and hex). `GET /users/{id}` has
`last_online_at`. `ready.instance.limits.channels_encrypted` says whether channels have to be encrypted.
