# Hosting the desktop app's updates

Any Hermes server can host the desktop app's updates at `/updates`. The app checks every update against a public key
that is built into it, so a host only stores files: it can hold an update back, but never change one. That works both
ways. A server takes a release only if a key it trusts signed it, and a file only if such a release names it, with the
right size and hash. No account, password or SSH key is needed to publish.

The app asks every store it knows and GitHub, and takes the newest version any of them has. If a store is down, behind
or has a damaged file, it goes on to the next one.

## Host updates
In `hermes.toml`:

```toml
[updates]
enabled = true
accept_uploads = true
# public_keys = ["..."]    # only for servers built without a key, or for a fork's own
```

Restart, and publish or copy a release into it. The server keeps the newest release and the one before, and clears
older files itself.

## Copy another server's updates
Run this now and then, for example from a timer. It needs no key, and copies only what is missing:

```
make-update copy --from https://chat.example.org/updates --to https://mine.example.org/updates
```

`make-update` comes from `cargo build --release -p hermes-client-core --bin make-update`.

## Publish from GitHub
The release workflow does it once these are set in the repository's settings:

| Name | Kind | What |
|---|---|---|
| `UPDATE_SIGNING_KEY` | secret | signs releases; `make-update keygen` prints it |
| `HERMES_UPDATE_PUBLIC_KEY` | variable | its public half, built into the app and the server; several with commas between them |
| `HERMES_UPDATE_SOURCES` | variable | the stores the app asks, with commas between them: `https://chat.example.org/updates` |
| `HERMES_UPDATE_ORIGINS` | variable | the stores a release is published to, written the same way |

Versions with a `-` (test versions) are not put into stores. Releases also keep their update files on GitHub, which apps
from before the stores need.

A second key, kept offline, is worth having: put its public half after the first in `HERMES_UPDATE_PUBLIC_KEY`. If the
first secret ever leaks, sign a release with the second one that no longer has the first key built in.

By hand, with the files `make-update build` made:

```
make-update publish --dir update --version 1.6.0 --url <release page> --to https://chat.example.org/updates
```

## A store's files
`latest.json` holds the newest version, its notes and the hashes of its manifests, with the signature. Everything else is
`objects/<SHA-256 of the file>`: manifests, compressed files and patches. `hermes_proto::updates` has the exact format.
