# Email

Off by default. With it, people can set a new password when they forgot theirs, and hear of new sign-ins. Hermes sends
through a mail provider; it is not a mail server itself. What is mailed and what is not is in
[self-hosting.md](self-hosting.md#email-off-by-default).

1. Pick a provider below, and put its `[email]` section in `hermes.toml`.
2. Put the password, and nothing else, in the file `smtp_password_file` names. Only the server should be able to read
   it: `sudo chown hermes: FILE && sudo chmod 600 FILE`.
3. Restart the server. In the app: *Settings → Administration → Email*, send a test mail.
4. `hermes-server doctor` says whether the mail server can be reached.

Providers change their names and ports now and then. If one of these doesn't work, look for "SMTP" in their help.

## A mailbox you already have

Good for a small group. The mails come from your own address, and the provider limits how many go out a day.

| Provider | `smtp_host` | `smtp_port` | `smtp_security` | Password |
|---|---|---|---|---|
| Gmail | `smtp.gmail.com` | 587 | `starttls` | an *app password* (needs two-step sign-in) |
| iCloud | `smtp.mail.me.com` | 587 | `starttls` | an *app-specific password* |
| Fastmail | `smtp.fastmail.com` | 465 | `tls` | an *app password* |
| Mailbox.org | `smtp.mailbox.org` | 587 | `starttls` | your password, or an app password |

```toml
[email]
mode = "optional"
smtp_host = "smtp.gmail.com"
smtp_port = 587
smtp_security = "starttls"
smtp_user = "you@gmail.com"
smtp_password_file = "/etc/hermes/smtp-password"
from = "Hermes <you@gmail.com>"      # the mailbox's own address
```

## A sending service

Better for a domain of your own and more people. They ask you to prove that the domain is yours.

| Service | `smtp_host` | `smtp_port` | `smtp_user` |
|---|---|---|---|
| Amazon SES | `email-smtp.REGION.amazonaws.com` | 587 | from the SES console |
| Brevo | `smtp-relay.brevo.com` | 587 | your login |
| Mailgun | `smtp.mailgun.org` (EU: `smtp.eu.mailgun.org`) | 587 | `postmaster@YOUR-DOMAIN` |
| Postmark | `smtp.postmarkapp.com` | 587 | the server token |

## A mail server on the same machine

```toml
[email]
mode = "optional"
smtp_host = "localhost"
smtp_port = 25
smtp_security = "none"               # accepted only for this machine
from = "Hermes <no-reply@example.org>"
```

## When mails land in the spam folder

The receiving side looks whether your domain allows the server that sent the mail. Three DNS records say so, and your
provider shows their exact values:

- **SPF**: which servers may send for the domain. One record only; add to it instead of making a second.
- **DKIM**: the key the mails are signed with. Long keys are split into several quoted pieces; a missing piece
  breaks it without a visible error.
- **DMARC**: what to do with mails that fail. `v=DMARC1; p=none` is a start.

If you run the mail server yourself, its address also needs a reverse DNS entry (PTR) with the mail server's name. A
new domain or address is distrusted for a while whatever you do.

**"Can't be reached" on a rented server:** many hosts block port 25, some also 465 and 587, until you ask them.
