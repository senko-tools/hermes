# Settings of the server

<!-- Made from crates/hermes-server/src/default-config.toml by `UPDATE_DOCS=1 cargo test -p hermes-server`; don't edit it here. -->

`hermes.toml` with every setting, its default and what it is for. `hermes-server setup` or `run` writes it, and `hermes-server config update` adds what a newer version brings.

```toml
# Hermes server configuration (written by `hermes-server init`).
#
# Every key can be overridden by an environment variable named HERMES__<SECTION>__<KEY>,
# for example HERMES__NETWORK__PORT=7700. Environment variables win over this file.
# SERVER_PORT (set by Pterodactyl/Pelican) is used for network.port when
# HERMES__NETWORK__PORT is not set, and wins over the port in this file.
#
# Run `hermes-server check-config` to validate this file and print the effective values.

[instance]
name = "Hermes"                     # shown in clients; also the default space name on first start
description = ""
public_host = ""                    # REQUIRED for correct invite links: domain or public IP clients use, e.g. "hermes.senko.tools"
public_port = 0                     # 0 = same as network.port (set this if behind NAT/port-mapping)

[network]
bind = "::"                         # all addresses, IPv4 and IPv6 (falls back to "0.0.0.0" where IPv6 is off); a list works too: ["0.0.0.0", "::"]
port = 7700                         # TCP (HTTPS/WSS) and UDP (QUIC voice) both use this port
trusted_proxies = []                # IPs whose X-Forwarded-For is trusted (when tls.mode = "off" behind a proxy)

[tls]
mode = "self_signed"                # "self_signed" | "files" | "off"
cert_file = ""                      # mode = "files": PEM certificate chain
key_file = ""                       # mode = "files": PEM private key
# "off" = plain HTTP/WS, only for running behind a TLS-terminating reverse proxy.
# The voice QUIC endpoint ALWAYS uses its own self-signed cert stored in data_dir;
# clients pin its fingerprint received over the authenticated gateway.

[storage]
data_dir = "./data"                 # hermes.db, files/, certs/ live here
max_upload_mb = 25
max_total_storage_gb = 0            # 0 = unlimited; uploads rejected when exceeded
max_user_storage_mb = 10240         # what one person's uploads may take up in all; 0 = unlimited
limit_includes_messages = false     # true: the database (message text) counts towards max_total_storage_gb
thumbnails = true

[registration]
mode = "invite_only"                # "open" | "invite_only" | "closed"
min_password_length = 8

[limits]
max_spaces_per_user = 10            # spaces a non-admin user may create; 0 = only instance admins
max_message_length = 4000
max_group_dm_size = 10
messages_per_5s = 5                 # per user per channel
requests_per_second = 30            # per session, REST
login_attempts_per_minute = 5       # per IP
actions_per_minute = 120            # per person and kind of action; rarer kinds get a fraction
max_connections = 4096
max_connections_per_ip = 128        # 0 = no limit; trusted proxies have none
session_idle_days = 60              # a session unused this long ends (and its device stops getting messages); 0 = never
max_sessions_per_user = 64          # the most recently used are kept; 0 = no limit
max_mentions_per_message = 20       # also works on encrypted messages; 0 = no limit
gateway_ops_per_minute = 120
gateway_identifies_per_minute = 12  # gateway sign-ins per person; one address gets 10x
max_inflight_requests = 512         # REST requests answered at once; more get 503 at once
resume_window_secs = 300            # how long a dropped connection can come back and catch up
resume_buffer_events = 2000
invite_default_days = 7             # how long an invite lasts when its maker picks no lifetime
invite_max_days = 30                # the longest an invite can last, other than "never"
max_files_per_message = 10
max_reactions_per_message = 20      # different emoji on one message
max_slowmode_minutes = 360          # the longest slow mode a channel can have
max_pins_per_channel = 500

[privacy]
dm_policy = "shared_space"          # "shared_space" | "anyone"
require_dm_encryption = true        # refuse DMs that are not end-to-end encrypted (old clients)
require_channel_encryption = true   # refuse server channel messages that are not end-to-end encrypted
message_retention_days = 0          # messages older than this are deleted for good; 0 = kept
deleted_message_retention_days = 0  # what is left of deleted messages goes after this long; 0 = kept
audit_retention_days = 0            # audit log entries older than this go; 0 = kept

[accounts]
deletion_grace_days = 14            # a deleted account can be restored by signing in for this long; 0 = at once
delete_messages_on_removal = false  # an account deleted by an instance owner loses its messages too

[bots]
enabled = true                      # false: no bots can be made or added; those there already go on
who_can_create = "everyone"         # everyone | admins (of this instance)
max_per_user = 10

[voice]
enabled = true
default_bitrate = 64000             # bits/s, per new voice channel
max_bitrate = 128000
max_users_per_room = 25
public_port = 0                     # UDP port clients reach voice at; 0 = network.port when tls.mode = "off" (a web server does not forward voice), else the public port

[log]
level = "info"                      # trace | debug | info | warn | error, or an EnvFilter string
format = "pretty"                   # "pretty" | "json"
# Shown on top of the level: connections (every TCP/TLS connection), requests (every HTTP request),
# gateway (sessions), voice (joins and leaves), auth (sign-ins). Type "help" in the console to
# switch them while the server runs.
topics = ["gateway", "voice", "auth"]

[updates]
enabled = false                     # serve the desktop app's updates at /updates (each app checks their signature)
accept_uploads = false              # take new releases, if signed with one of the keys
public_keys = []                    # base64; none = the keys this server was built with

[email]
mode = "off"                        # "off" | "optional" | "required" (new accounts need an address; counts once a test mail was sent in the app)
smtp_host = ""                      # your mail provider's SMTP server
smtp_port = 587
smtp_security = "starttls"          # "starttls" (587) | "tls" (465) | "none" (only a mail server on this machine)
smtp_user = ""
smtp_password_file = ""             # a file with only the password in it
from = ""                           # e.g. "Hermes <no-reply@example.org>"
ca_file = ""                        # empty = the system's certificate authorities
```
