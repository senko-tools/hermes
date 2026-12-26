# Troubleshooting

- [Using the app](#using-the-app)
- [Hosting a server](#hosting-a-server)
- [Asking for help](#asking-for-help)

## Using the app

**Start with *Settings → Diagnostics*.** It tests your connection to each server, voice, your microphone and your speakers,
and says what is wrong.

### Connecting

| The app says | What to do |
|---|---|
| No server is called … | A typing mistake, or your internet connection is down. Try the invite link instead of typing. |
| Nothing answers at … | The server is off, or the port is wrong. Ask whoever runs it. A server behind a website needs `:443` after its name. |
| … does not answer | The server is off, or a firewall blocks it. Some school and office networks allow websites only. |
| There is something at …, but it is not a Hermes server | The address belongs to a website. Ask for the right one, often with a port, such as `chat.example.com:7700`. |
| The certificate changed | The server got a new certificate, or someone is in between. Ask whoever runs it, **in another way than through that server**, before you trust the new one. |
| Hermes can't read its settings | A line in `config.toml` is mistyped. The window shows which; *Start without this line* keeps everything else. |

### Voice

- **Nobody hears me:** look whether the microphone in the panel at the bottom is crossed out. Then *Settings → Voice &
  Audio*: is it the right microphone, and does the bar move when you speak? If it moves but stays below the mark,
  move the sensitivity to the left. On Windows, also allow desktop apps to use the microphone (*Settings → Privacy →
  Microphone*).
- **I hear nobody:** check the output device there, and right-click the person: *Mute for me* may be on.
- **Text works, voice doesn't connect:** the network or the server blocks UDP. Try another network, such as a phone's.
  If it works there, it is yours; if not, tell whoever runs the server.
- **Others hear themselves:** you use speakers. Turn on *Echo cancellation*, or use headphones.

### Messages I can't read

A message that shows scrambled was encrypted for devices that don't include this one, for example because you signed
in here later. It says why, with a button: get the keys from another device of yours, use your recovery key, or ask
again. If you have neither another device nor the recovery key, those messages are gone for you; nobody can open them,
also not the server's owner. More in the [user guide](user-guide.md#encryption).

### I forgot my password

*Forgot your password?* shows where you sign in, if the server uses email and your account has an address. Otherwise
whoever runs the server can give you a new one. Older messages then still need your recovery key or another device.

### Hermes doesn't start, or crashed

- It may be running already: look in the tray, next to the clock.
- *Settings → About → Logs* opens the folder with the logs. When Hermes doesn't start, that is `%APPDATA%\Hermes\logs`
  on Windows and `~/.local/state/hermes/logs` on Linux. For a portable copy it is `logs` beside the program.
- To start with fresh settings, rename `config.toml` in `%APPDATA%\Hermes` or `~/.config/hermes`. Your accounts are listed in it, so you sign in
  again; keys and passwords stay in the system's credential store.

## Hosting a server

**Start with `hermes-server doctor`.** It checks the settings, the address, the certificate, whether Hermes and voice can
be reached, the disk, email and backups, and says how to fix what it finds. Administrators see the same in the app:
*Settings → Administration → Health*.

| Installed with | Command |
|---|---|
| The install script | `sudo -u hermes hermes-server doctor --config /etc/hermes/hermes.toml` |
| Docker | `docker compose exec hermes /hermes-server doctor` |
| By hand | `./hermes-server doctor` in its folder |

It runs on the server itself, so it can't see a firewall that blocks only visitors from outside. A phone on mobile data can.

| Problem | Fix |
|---|---|
| The app can't reach the server | Open TCP 7700 in every firewall: the machine's own, the provider's, and at home the router's forwarding. Check `public_host`. |
| Text works but voice does not | Open **UDP** 7700 too. Behind a web server, UDP goes straight to Hermes; `network.bind` must not be `127.0.0.1`. |
| Voice works for some people only | The domain has an IPv6 address (AAAA record) that the server does not listen on. Leave `network.bind` at `"::"`, see the README's IPv6 steps for game server panels, or remove the AAAA record. |
| *port 7700 is already in use* | Another program has it, often a second Hermes. `sudo ss -tulpn \| grep 7700` shows which (Windows: `netstat -ano \| findstr 7700`). |
| *there is no setting …* on start | A misspelled name in `hermes.toml`; the message says which, and what was probably meant. |
| A setting in `hermes.toml` has no effect | It was changed in the app, which wins, or an environment variable is set. `hermes-server check-config` shows what counts and what was changed in the app. |
| People see a certificate warning | The `certs` folder was lost, for example when moving. If you have a backup of it, put it back. Otherwise tell people it was you. |
| The setup link ran out | `hermes-server invite create` prints a new one while nobody has registered. |
| Let's Encrypt failed | Port 80 must be reachable and the domain must point here. Run the installer again; until then the server uses its own certificate. |
| *address already in use* in a panel | Choose another allocation. Another server on the machine holds that port. |
| An owner lost their authenticator | `hermes-server user disable2fa NAME` |
| New settings after an upgrade | `hermes-server config update` adds them to `hermes.toml` with their explanation and keeps a copy of the old file. |

## Asking for help

1. App: *Settings → About → Debug info → Copy*, and *Settings → Diagnostics → Copy report*. Neither holds messages or passwords.
2. Server: `hermes-server doctor`, and the last lines of the log: `journalctl -u hermes -n 100` or
   `docker compose logs --tail 100 hermes`. **Read them first:** they can hold people's names and addresses.
3. Open an [issue](https://github.com/senko-tools/hermes/issues) with these, what you did, and what you expected.
