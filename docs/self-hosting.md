# Hosting your own Hermes server

Installing the server is explained step by step in the
[README](../README.md#hosting-a-server): an install script, Docker, a game server panel, or by
hand. This page covers what comes after. More: [a server at home](home-network.md), [email](email.md),
[moving a server](moving-a-server.md), [every setting](settings-server.md).

- [Optional: behind Caddy or nginx](#optional-behind-caddy-or-nginx)
- [Inviting people](#inviting-people)
- [Day-to-day administration](#day-to-day-administration)
- [Backups and upgrades](#backups-and-upgrades)
- [Restoring a backup](#restoring-a-backup)
- [Going back to the version before](#going-back-to-the-version-before)
- [Settings worth knowing](#settings-worth-knowing)
- [Troubleshooting](#troubleshooting)
- [Limiting disk use](#limiting-disk-use)

---

## Optional: behind Caddy or nginx

Only for people who already run a web server with a certificate for the domain. Hermes then
speaks plain HTTP and the web server does TLS. **Voice still needs UDP 7700 open
directly to Hermes**: web servers cannot forward it.

In `/etc/hermes/hermes.toml`:

```toml
[instance]
public_host = "chat.example.com"
public_port = 443          # what clients connect to (the web server)

[network]
port = 7700                # the web server passes on to this one; voice uses it directly
trusted_proxies = ["127.0.0.1", "::1"]   # so rate limits see the real client address

[tls]
mode = "off"
```

**Caddy** (`/etc/caddy/Caddyfile`):

```
chat.example.com {
    reverse_proxy 127.0.0.1:7700
}
```

**nginx** (inside the `server { listen 443 ssl; … }` block of the domain):

```nginx
client_max_body_size 30m;            # at least storage.max_upload_mb

location / {
    proxy_pass http://127.0.0.1:7700;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto https;
    # The real-time connection (WebSocket) at /api/v1/gateway:
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 1h;
}
```

Voice goes around the web server, straight to Hermes: the app uses `network.port` over UDP (7700
here), so open **UDP 7700** in the firewall, and leave TCP 7700 closed. Don't set `bind` to
`127.0.0.1`: voice could then not be reached either. If your router or host maps another port to it, set
that one as `public_port` under `[voice]`.

## Inviting people

- In the app: right-click the space → **Invite people (copy link)**, or open **Space settings →
  Invites** to choose how long the link works and how many people can use it.
- From the server: `hermes-server invite create --space <space id> --uses 5 --expires 7d`
  (the space ID is in the space's right-click menu, *Copy space ID*).

With `registration.mode = "invite_only"` (the default) nobody can create an account without an
invite link, so random visitors cannot sign up.

## Day-to-day administration

Everything about a space — roles, channel permissions, kicking and banning, invites, the audit
log — is in the app: right-click the space → **Space settings**.

Account problems are fixed on the server (with the install script, prefix these with
`sudo -u hermes` and add `--config /etc/hermes/hermes.toml`; with Docker, prefix them with
`docker compose exec hermes /hermes-server`):

| Command | What it does |
|---|---|
| `hermes-server user list` | lists every account |
| `hermes-server user reset-password alice` | prints a new password for `alice` and signs her out everywhere |
| `hermes-server user set-admin alice true` | makes `alice` an instance admin (`false` takes it away) |
| `hermes-server user set-owner alice` | makes `alice` an instance owner, after a warning and typing her name (`--yes-i-understand` skips that, for scripts) |
| `hermes-server user unset-owner alice` | makes an owner an ordinary account again (admin rights stay) |
| `hermes-server user disable alice` / `enable alice` | blocks or unblocks an account |
| `hermes-server user set-tagless alice#1234 true` | lets the account go without a `#1234` tag (`false` gives it one again) |
| `hermes-server invite create` | a new invite link (also a new owner link if nobody has registered yet) |
| `hermes-server setup` | asks for the address, name and port, and writes the config file |
| `hermes-server doctor` | looks at everything that commonly goes wrong, and says how to fix it |
| `hermes-server check-config` | checks the config file and prints what is used, also what was changed in the app |
| `hermes-server config update` | adds settings a newer version brought to the config file; yours stay, and a copy is kept |
| `hermes-server version` | the installed version |

These commands are safe while the server runs; it notices the changes within 10 seconds.

### Settings in the app

Instance admins change most limits, the server's name, storage and clean-up in *Settings, Administration*, at once and
without a restart. What they set goes over `hermes.toml` and stays after a restart; leaving a field empty goes back to
the file. Settings that delete things (how long messages are kept, for one) are for instance owners. The network, TLS,
data folder, connection limits and whether messages must be encrypted are only in the file.

### Updates for the app

Your server can also host the desktop app's updates: see [update-hosting.md](update-hosting.md).

### Instance owners

An instance owner is an admin who can also delete accounts (Settings, Administration). Nobody can disable,
demote or delete an owner from the app, not even another owner, so a stolen session cannot take an instance
over: owners are made and unmade only with `set-owner` and `unset-owner` above. The first account becomes the
owner; on servers that existed before owners did, the oldest admin became the owner when it upgraded. There can be
several owners.

### Deleted accounts

Someone who deletes their account (or whose account an owner deletes) is signed out everywhere and shows to
others as "Deactivated account" for `[accounts] deletion_grace_days` (14 by default). Their name stays
taken, and their servers, roles, friends and device keys are kept but hidden. Signing in during that time
asks whether to restore the account; restoring brings everything back. After the grace period the hourly
maintenance deletes it for good, as `0` days does at once. An owner can also delete an account at once.
`[accounts] delete_messages_on_removal = true` makes accounts deleted by an owner lose their messages too;
people deleting their own account choose that themselves. `hermes-server user list` marks accounts waiting
to be deleted with `deleting`.


## Email (off by default)

Hermes sends mail through a mail provider (or your own mail server); it is not a mail server itself.
[email.md](email.md) has the settings of common providers. Mail is used for three things: confirming an address, setting a new password, and telling people of a new
sign-in. It never holds messages, names from chats or links.

```toml
[email]
mode = "optional"                  # "off", "optional", or "required" (new accounts need an address)
smtp_host = "smtp.example.org"
smtp_port = 587
smtp_security = "starttls"         # or "tls" for port 465
smtp_user = "hermes@example.org"
smtp_password_file = "/data/smtp-password"   # only the password, readable by the server alone
from = "Hermes <hermes@example.org>"
```

1. Restart the server, then send a test mail from Settings, *Administration*, *Email*. If it fails, the reason
   is shown.
2. Look that it arrived, and not in the spam folder. If it did land there, the sender's domain usually misses
   SPF, DKIM or DMARC records: your mail provider tells you which.
3. *Needed* can be chosen after that. A config file that says `required` counts as `optional` until a test
   mail went out, so a typing mistake cannot keep everyone from making an account.

- The certificate of the mail server is always checked. On a system without a list of certificate authorities
  (Windows), point `ca_file` at one in PEM format. `smtp_security = "none"` is accepted only for a mail server
  on the same machine.
- Instance admins can see people's addresses; other people cannot.
- **A new password by mail resets the sign-in only.** Older messages then need a recovery key or a device that
  still has the keys. Whoever can read someone's mail can take over the account, though not its older messages;
  two-factor login prevents that.

## Backups and upgrades

- **Backups:** the install script makes a copy of the database every night in
  `/var/backups/hermes` (the last 14 days). By hand: `hermes-server backup /path/to/backup.db` (safe while the
  server runs). Uploaded files live in `<data dir>/files`; copy that folder too, and `<data dir>/certs` and the
  config file. The install script saves all of them.
  Docker: `docker compose exec hermes /hermes-server backup /data/backup.db`.
- **Upgrades:** re-run the install script, `docker compose pull && docker compose up -d`, or
  reinstall the panel server. The database is upgraded automatically on start. Clients and
  servers of different versions work together as long as they speak the same protocol version;
  the app tells you when one of them needs an update.

## Restoring a backup

Stop the server, then run `hermes-server restore <file>`: it checks that the file is a whole Hermes database, keeps the
current one beside it and puts the backup in place. If anything is wrong, nothing is changed. Copy `<data_dir>/files` back as well. The nightly job keeps 14 days of the database, and
daily copies of the files that hard-link what has not changed, so they take little room.

## Going back to the version before

An upgrade can change the database, and the version before can't read it then. So before it changes anything, the server
saves the database as `before-<version>.db` in the data folder, for 14 days. If there is no room for that copy, the
server doesn't start and nothing is changed. **Going back loses what was written since the upgrade.**

With the install script, which also keeps the program from before (here for 1.6.0):

```sh
sudo systemctl stop hermes
sudo -u hermes hermes-server restore /var/lib/hermes/before-1.6.0.db --config /etc/hermes/hermes.toml
sudo mv /usr/local/bin/hermes-server.old /usr/local/bin/hermes-server
sudo systemctl start hermes
```

Anywhere else: stop the server, rename `hermes.db` in the data folder to something else, together with `hermes.db-wal` if
it is there, rename `before-1.6.0.db` to `hermes.db`, and start the older version (Docker: its number instead of `latest`
in `compose.yaml`; a panel: its number in *Version*, then *Reinstall*).

## Settings worth knowing

Every setting with its default is in [settings-server.md](settings-server.md).

- `network.bind` is `"::"` by default: every address, IPv4 and IPv6, on one socket (also where the system's
  `bindv6only` says otherwise). Where IPv6 is off it listens on `0.0.0.0` instead and says so in the log. It also
  takes a list, such as `["192.0.2.10", "2001:db8::10"]`; next to `"0.0.0.0"` in a list, `"::"` takes IPv6 only.
  Voice (QUIC) listens on the same addresses.
- `network.trusted_proxies` takes addresses or ranges, such as `10.0.0.0/8`.
- `[privacy]`: `message_retention_days`, `deleted_message_retention_days` and `audit_retention_days` delete for good
  what is older (0 keeps it). They run once an hour.
- `[limits]`: `session_idle_days` and `max_sessions_per_user` end unused sessions, `max_connections` and
  `max_connections_per_ip` cap sockets, `actions_per_minute` limits edits, reactions and the like per person, and
  `max_mentions_per_message` also works on encrypted messages. `invite_default_days`, `invite_max_days`,
  `max_files_per_message`, `max_reactions_per_message`, `max_slowmode_minutes` and `max_pins_per_channel` set what
  people may do in servers; clients are told them and show the real limits.
- What else is limited, so a flood of requests is turned away cheaply instead of slowing everyone down:
  - REST: `requests_per_second` per session (ten times that per address), and `max_inflight_requests` answered at
    once in all; more get `RATE_LIMITED` straight away.
  - Per person, as a fraction of `actions_per_minute`: opening profiles (1/2), search (1/4), uploads and video
    posters (1/5), the data export (1/120), and more.
  - Gateway: `gateway_ops_per_minute` per connection, `gateway_identifies_per_minute` sign-ins per person (ten
    times that per address), and 5 presence changes per 10 s per connection (the latest of the rest is applied
    later).
  - The landing page, invite pages and `/healthz`: 10 requests per second per address.
  - Voice (QUIC): `max_connections_per_ip` per address and 256 connections that have not authenticated yet; when
    many are waiting, new clients must first prove their address (a QUIC retry).
  - Once a minute, the log says what the limits turned away, if anything.
- Instance admins can change who may register in the app (Settings, Instance). That wins over the config file.
- Someone who lost their authenticator: `hermes-server user disable2fa <name>`.

Automatic moderation of message text cannot exist where channels are end-to-end encrypted, because the server cannot
read them. Reports carry what the reporter chooses to share.

## Troubleshooting

`hermes-server doctor` finds most problems and says how to fix them. The rest is in
[troubleshooting.md](troubleshooting.md#hosting-a-server).

## Limiting disk use

Message text is tiny next to files, so the limits are for attachments. In `[storage]`:

- `max_total_storage_gb`: everything uploaded together. Uploads are refused past it. 0 = no limit.
- `max_user_storage_mb`: what one person's uploads may take up. 0 = no limit.
- `limit_includes_messages`: `true` makes the database (the text of messages) count towards the total. Off by default,
  so text ignores the limit; a message's length is bounded by `limits.max_message_length` anyway.

Clients compress files before encrypting them when that saves at least 5 %. The server cannot do it for them: what it
stores is ciphertext. `privacy.require_channel_encryption` (on by default) refuses channel messages that are not
end-to-end encrypted; update clients together with the server.
