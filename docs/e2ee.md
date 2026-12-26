# End-to-end encryption

Direct messages, group DMs, messages in server channels, their files and reactions, and all voice (DM
calls and space voice channels, with screen share video and sound, and cameras) are encrypted on the sender's device
and only readable on the devices of the people they are for. The server stores and forwards ciphertext.
Nobody types a code for it: the password you sign in with is enough.

The code: `crates/hermes-client-core/src/e2ee.rs` (the cryptography), `secure.rs` (keys and messages in
the client's flow), `channel_keys.rs` (server channels), `search_index.rs` (searching), `voice.rs` (sender keys
in a call), `crates/hermes-proto/src/e2ee.rs` (the wire format).

## Keys

Each device makes its own Ed25519 key (signs) and X25519 key (is encrypted to) per account per server. The
secrets stay in the OS credential store (the `tokens.toml` fallback where there is none). The public parts go
to the server (`PUT /users/@me/devices`), signed to the account; a device's ID is a hash of its signing key.

The server hands out those public keys, and could lie about them. So clients:

- check that each key signed itself to that account and fits its ID;
- **pin** the first keys seen for someone (`<config dir>/e2ee/<instance>-<user>.json`, public keys only),
  trusting them on first use;
- **warn** in the conversation when someone gets another device later, and also when I do;
- show a **safety number** (lock button in a DM) and a room code (the voice connection details), the same on
  everyone's screen if nobody put their own keys in between.

Signing out or revoking a session revokes its device. The rows stay, so old messages can still be checked.

## Messages and files

A message's content, attachment names and keys, and reply excerpt are sealed: JSON, padded to 256 bytes,
XChaCha20-Poly1305 under a random key. That key is sealed for each device of each recipient and for my own
with a one-time X25519 key, HKDF-SHA256 and ChaCha20-Poly1305. The sending device signs everything, including
the channel and the author, so a message cannot be moved, edited or passed off as someone else's. Files get a key of their
own, kept inside the message; on the server they are `encrypted.bin` of type `application/octet-stream`.
Before encrypting, the sender shrinks what compresses well (`compress.rs`: zstd, and PNGs that hold only pixels are
re-encoded), keeping the result only if it saves at least 5 %. The server can see the smaller size.

A file that was not compressed (media nearly always) is sealed in pieces since 2026-11-11 (`chunk_size`, 64 KiB,
inside the message, so the server cannot change it): each piece is XChaCha20-Poly1305 under the file's key with the
nonce `prefix (15 random bytes) | index (8 bytes) | last (1 byte)` and the AAD `hermes-e2ee/v1/file-chunk` (the
STREAM construction), so a piece cannot be moved, repeated, changed or the file cut short. Piece `i` is at
`i * (64 KiB + 16)` on the server, so a client fetches only the pieces it needs with HTTP ranges and opens each
alone (`remote_file.rs`): media plays while it downloads. Clients from before this cannot open such files; files
sealed as one block (and compressed ones) are still opened whole.

The server refuses plain DMs (`privacy.require_dm_encryption`, on by default). Clients refuse to send in clear,
and mark a DM message that is not encrypted with "not encrypted" beside its time: an old one, or one the server made up.
A message this device has no key for says "no key", one whose signature fails says "unverified".

A picture also gets a small preview (at most 400 px), encrypted and stored beside it, so that showing it in the
chat does not mean downloading all of it. A reaction is sealed with a key derived from its message's key. The same
emoji always seals the same way on the same message, so the server can count it without knowing which it is.

A poll's question and options are inside its envelope. The server counts votes for "option 2", so it knows who chose
which number, and that some people chose alike, but not what the options say. Other people get only the numbers.
A dishonest server could count wrongly.

Feed channels are the one kind of channel in a server that is not encrypted: other programs post there through the
server, which reads everything they send. Clients mark them as not encrypted, never send anything there, and keep what
kind a channel is once they know it. If a server passed an encrypted channel off as a feed after a restart, its new
messages in clear would show as "not encrypted by its author", and nothing written by people would go out.

A thread uses the keys of its channel, so whoever can read the channel can read it. The server knows which message a
thread belongs to, who writes in it and when. It can't move a thread to another channel: clients refuse one whose
channel changed, and envelopes name the thread they were written for.

## Server channels

Sealing a message to every device of every member would not scale and would leave new members with nothing to
read, so a channel has shared, numbered keys. A message is encrypted with a random key, that key is sealed under
the channel's current key, and the sending device signs everything as in a DM.

Whoever writes first makes key 1. When someone who holds the current key can no longer read the channel (they left,
were removed, lost the permission, or a device was revoked), the next person to write makes a new one for those who
remain. The server refuses messages under the old key from the moment somebody loses it, so nothing goes out while an
app has not heard of it yet. A device that lacks a channel's keys asks for them; each key handed over is sealed for that one device and
signed by the device handing it over. They are kept in a key ring on disk, encrypted with a key from the OS
credential store. The server keeps the sealed copies and the requests, so the two devices never have to be online
at the same time: a request waits for a device that has the keys, and the sealed keys wait for the one that asked.

- A device asks for everything it lacks when it signs in (`POST /users/@me/key-requests`), except in channels that
  hide their past, where each request makes a new key and only opening the channel asks. A request says which keys
  the device has, and stays until it has all it may get.
- Each handover carries a **proof** made with the channel key over the device it is for. In an *Approved* channel the
  next key goes only to devices with such a proof, because a server could make up a device, but not a proof. (For
  handovers from clients before this, a device this client has long known counts.)
- The next key of an *Approved* channel comes from someone who holds this one, or from a member with Manage Server who
  starts anew. Server and apps both hold to it: a device nobody approved could otherwise let itself in that way.
- Whoever makes a key signs a **check**, a hash of it. A device handed a key that does not fit, or does not open,
  turns it down, and then only another device can hand over that one again.

Two rules decide who gets keys. A server sets them (only its owner); a channel may differ (the owner or an administrator):

- **Who shares keys.** *Automatic:* any member's client does it by itself. *Approved:* someone with Manage Server
  lets each new device in, in the server's Encryption settings.
- **Turning a device down** (*Approved* only) is told to it, and takes its request out of everyone's list. What the
  device asks by itself at each start does not bring it back; its person asking again does. The list shows the start of
  the device's ID and when it asked, not the computer's name: that name is for the person's own server, if anyone.
- **New members can read earlier messages.** When off, a new member's arrival starts a new key and they get only
  that one. This is enforced by the keys, not by the server hiding anything.
  There, a member asks for keys when they first open the channel, so what was written between joining and that moment
  stays closed to them too.

Changing a rule never takes back keys someone already has. Messages from before channels were encrypted stay readable,
marked "not encrypted". A server may turn the requirement off with `privacy.require_channel_encryption`.

## Bots

A bot has one device, like a person, but its program has no channel's key unless somebody let it read that channel. Its owner's device signs the
bot's keys (`vouch`), and an app sends a bot nothing unless the owner's known device did: a key the server made up gets
nothing. If the owner signed with a device that is new to me, the app asks me first, as the server could have made up
that device, too.

- **To the bot:** a command, with its options, is sealed to the bot's key and signed by the sender's device. The server
  passes it on and stores nothing. It says when it was made and has an ID, so the bot does not act on it twice, also not
  after a restart (it keeps the IDs of the last three hours). Times are the server's, so a wrong clock does no harm; an
  app whose clock is more than 5 minutes off says so.
- **From the bot, to a channel:** the bot writes into a channel it can't read through its **letterbox**. That is an X25519
  key pair derived from the channel's current key: whoever has the channel's key can make both halves, and the bot is
  given the public one, inside the sealed command. The bot seals its answer to it and signs it with its own key, so
  everyone in the channel can open it, sees that it is the bot's, and the bot itself can't open what others
  write, not even other bots' answers.
- When the channel gets a new key, so does the letterbox. A bot answering late asks the app of whoever
  used the command for the new one.
- **Presses and mentions** go the same way as commands. A mention holds only the message that names the bot, sent by its
  author's app after the message itself. Buttons are inside the message's envelope.
- **What nobody asked for**, like a reminder: the bot takes the letterbox from the server, signed by the device of the
  member whose app made the key. It checks that signature and never goes back to an older key, nor to another one for the
  same epoch, also after it was started again. **This is weaker:** a hostile server could make up a member with a device, sign a letterbox of its own
  before the bot has seen the real one, and read what the bot writes by itself.
- **Only for you:** sealed to the devices of whoever asked and passed on, never stored. The app takes one only as the
  answer to something it asked, from the bot it asked.
- **Reading a channel.** Someone with Manage Server lets a bot in, for one channel. Their app starts the next key and hands it
  to the bot's vouched device too, so the bot never has an older one; the server also refuses those. Whoever makes a later
  key includes the bot only if its copy of the current one has a valid proof, as in *Approved* channels, but in every channel: a
  server that says a bot reads somewhere gets it nothing. Apps ignore requests for keys in a bot's name. Taking it back
  starts a key without it, and if that app can't, the next one to write does. **Who holds a channel's key can pass it on**, and so
  can the program of a bot that reads: trust it like a member. Apps from before bots (1.5.1) go by what the server says when
  they make a key.
- **Direct messages** to a bot are sealed like any other, to its vouched key.

The server sees who used which bot, where and when, and the lists of commands bots give it. A bot's owner can read
what is sent to the bot.

## Searching

The server cannot search what it cannot read. Each device keeps its own index of the words in the encrypted messages
it can open (word to message IDs, not the messages), compressed and encrypted on disk with a key from the credential
store. It is loaded by the first search and let go when idle, and a slow pass fills it in from the history. It finds
whole words and the starts of words. Older plain messages are still searched on the server.

## Voice

Every participant has a random sender key, sent to each other participant's devices sealed as above and
signed over the room, the sender and the recipient. It is replaced whenever who is in the room or anyone's devices
change, so someone who leaves cannot follow what comes after and someone who joins cannot read what came
before. Only people the gateway also shows in the room get it.

Voice, stream sound, stream video and camera video each use a key derived from it, with ChaCha20-Poly1305 and a counter that
never repeats under a key. The clear header of an audio datagram keeps only its type, sequence and timestamp, which
are authenticated; loudness moved inside, and the content is padded to 32 bytes. Packet version 2 keeps
clients from before this out, in both directions, so nothing is ever sent or played in clear.

## Keeping your keys

Each device makes its own keys, and a direct message is sealed to the devices that existed when it was
written. Two ways bring the keys of earlier devices to a new one, so it reads the past too. Both are under
*Settings, Privacy*, and the server only ever passes on ciphertext.

- **From another device** (a link): the new device asks; every other signed-in device of the same account
  asks the person whether to answer. Both devices make one-time X25519 keys. The answering device first sends
  only a SHA-256 commitment to its key, then the new device shows its key, then the answering device reveals
  its own. Both show the same six-digit number, taken from the shared secret; the person checks they match
  and only then is the bundle sent, sealed with XChaCha20-Poly1305 under that secret. The commitment means a
  server in the middle cannot try keys until the numbers happen to agree. A link lasts five minutes
  (`/users/@me/key-links`, `key_link_update` events, only to the account's own devices).
- **With a recovery key**, for when every device is gone. It is 32 random bytes shown as 52 Crockford base32
  characters (`XXXX-XXXX-...`). The bundle is sealed with XChaCha20-Poly1305 under HKDF of that key (the user
  id as salt) and kept on the server as an opaque blob (`/users/@me/key-backup`, up to 1 MiB, versioned). It
  follows new keys a few seconds after they arrive, and is tried again until that works. A device always takes in what
  the backup has before it writes, and names the version it started from; the server refuses the write if another
  device was quicker. A device whose recovery key no longer opens the backup drops that key and writes nothing. Setting it up asks for the key's last four characters
  back, so it is not turned on unsaved. Turning it off deletes the server's copy; a new key replaces it.
  The key itself is kept in the system's credential store on the device that made it, and nowhere else.
- **Checking the recovery key.** A device where it was typed or made keeps its last four characters beside its public
  half, in the credential store, and asks for them every half year. They give away 20 of its 256 bits. When the key is
  replaced on another device the public half differs, and the question stops.

The bundle holds this device's identity, the identities of earlier devices it inherited, and every channel
key it holds. A message sealed for an earlier device opens with that device's key. A device brought keys this
way backs them up as well, if the recovery key is on there.

### Easy sign-in: one password, two secrets

*On for new accounts; off with Settings, Privacy.* Name and password are then enough to read older messages on a new
device, and the server still cannot. A copy of the keys locked with a password the server is sent at every sign-in
would be locked with nothing, so the server is no longer sent the password:

- The device runs **Argon2id** over the password (64 MiB, 3 passes, a random 16-byte salt per account) and splits the
  result with HKDF-SHA256 into a **sign-in secret** and an **unlock secret**. The sign-in secret takes the place of the
  password in every request that asks for one, and the server hashes it again like any password. The unlock secret
  never leaves the device.
- Salt and settings come from `POST /auth/prelogin`, for any name: one nobody has gets a made-up salt that stays the
  same, so asking does not tell who exists. A device refuses settings weaker than the above, and absurdly strong ones.

The backup is sealed with a random **account key**, and that key is kept beside it in up to two **locks**: one opens
with the unlock secret, one with the recovery key. Each secret gives an X25519 key pair; a lock is the account key
sealed to its public half with a one-time key (as message keys are sealed to devices). The public halves are kept
*inside* the backup, so any device that opens it can renew both locks without asking for the password or the recovery
key, and the server, which never sees them, cannot make a lock of its own. Devices keep the account key in the
credential store, and no longer the recovery key.

- **Changing the password** makes a new account key and new locks, saved in the same transaction as the password.
- **A new recovery key, or turning a lock off,** makes a new account key too, so an old copy of the old lock opens
  nothing written later. Other devices are then asked for the password or the recovery key.
- **`hermes-server user reset-password`**, and a new password by email, cannot renew the password's lock. It is removed, and the next device that
  signs in and still holds the account key makes a new one by itself; else the recovery key does.
- **Older accounts** move when their person types the password once, on a device that is signed in or when changing the
  password. A backup from before is taken over on the way.
- **The last lock** cannot be removed without deleting the backup.

**The account's own inbox.** With a backup, an account also has a key pair that belongs to no device: it is registered
like a device (`account` in `PUT /users/@me/devices`), its secret is in the backup, and others seal to it as to any
device. So what is written while every device is signed out can still be read later. In an *Approved* channel one of my
approved devices hands it the channel's key: approving a person's device lets in all of that person's devices. *Someone
may know my password* replaces it when changing the password.

The device that registers the account's key pair signs it (`vouch`). Whoever already knows that device checks the
signature and gets no "new device" notice for the pair; without a valid one, or signed by a device they were not told
about yet, it is a new device like any other. My own devices take no one's word: a pair is mine if its secret is here.

What it costs, said plainly:

- Whoever steals the server's data can guess passwords against the lock, each guess costing the Argon2id work above. A
  weak password falls; with *Recovery key only* there is nothing to guess. Hermes refuses the weakest ones.
- A malicious server can say an account is an old one, to be sent the password itself. A device that has signed in the
  new way remembers and refuses. A new device cannot know.

## What a device holds a server to

A hostile server is the case all of this is for, so a device remembers what it has seen and does not
take the server's word for less:

- **Key rules:** a channel seen to need approval, or to hide its past, stays that way on this device
  until someone changes the rule from this device. A server claiming otherwise gets a warning.
- **Encryption stays on:** an instance seen to encrypt its channels keeps being treated as encrypted.
- **Older keys:** a key this device holds is never replaced, and a server offering an older channel key
  than the newest held gets nothing sent. Restoring a server from a backup older than a key rotation
  therefore stops sending in that channel, on purpose; *Start a new key* (asked first) then drops the
  keys newer than the server's on this device and starts over from the server's.
- **Messages in clear:** a plain message after a conversation's first sealed one is not shown and does
  not notify, because the server could have written it under any name.
- **Replays:** a sealed message says when it was written and which message it edits. One the server
  moved, or posted again later (over an hour off), or rolled back from an edit, is not shown.
- **Devices:** a device that comes back after being removed with the same key is not news: it raises no
  notice and holds nothing back. One with a key never seen counts as new, and what any device signs while
  removed does not verify. Marking a conversation as verified holds sending while someone has an
  unseen device.
- **Damage:** a damaged record file is set aside and reported, rather than silently starting over.
- **Removing an instance** deletes this device's keys, channel keys, search index and records for it.
  Signing out keeps them, so signing back in on this device still reads the history.

## What the server still sees of a sealed message

Besides what is listed below, the server sees which message a reply answers and that a file has a thumbnail, and file
sizes are not padded.

## What this does not protect

Said plainly, because promising more would be worse than saying nothing:

- **What the server can still see:** who talks to whom and when, how large messages and files are (after
  compression), who is in which call and when they talk, how many reactions a message has, who is typing, who a channel
  message mentions (it has to, to notify them), and profiles, avatars, the names of servers and channels, and
  servers' own emoji: their names and pictures, though not which encrypted messages or reactions use them. Someone
  who has not seen an emoji before downloads its picture, which hints that it was used where they are reading.
- **Automatic key sharing trusts the server about who is a member.** A server that is actively malicious could add a
  member of its own and be handed a channel's keys. It protects against a stolen disk or backup and a curious host.
  Only *Approved* stops that, because a person decides.
- **Trust on first use:** a server that is already malicious the first time two people meet can give each its
  own keys. Comparing safety numbers is what catches that; the warning catches every later attempt.
- **A device added later reads older direct messages only if keys are brought to it** (see Keeping your keys):
  the server cannot add a device to get the history. With easy sign-in the password brings them. Losing every device
  and the password, without a recovery key, loses the history. Anyone with the password (and the two-factor code), or
  with the recovery key and a session, can read it all. In a server channel a new
  device gets older keys from another member, if the channel's rules allow it and someone is online to share them.
- **No forward secrecy for messages:** messages stay on the server to be read later on any device, so whoever steals
  a device's key can open the messages sealed for it, given a copy of the server's data. Voice keys are not stored.
- **Inside a call**, everyone holding a sender key could forge that person's audio. They are all in the room anyway.
- **Search** on a device only finds what that device can open, and pins and replies work only from what it can open.
  The index protects against a copied config folder or a stolen disk, not against malware running as the user.
- **A compromised device or client binary** defeats all of it, as with any such system.

This is our own protocol from reviewed primitives (`x25519-dalek`, `ed25519-dalek`, `chacha20poly1305`, `hkdf`), and it
has not been audited by anyone outside.
