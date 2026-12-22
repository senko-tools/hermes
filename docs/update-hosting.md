# Hosting the desktop app's updates

Updates come from two places:

- **Update stores** hold small updates: only what changed since the version someone has, usually a few megabytes.
- **The release page** (GitHub) has the whole app. The app downloads that when no store can help, about 100 MB.

The app checks everything against a public key that is built into it, so a host only stores files: it can hold an
update back, but never change one. That works both ways. A store takes a release only if a key it trusts signed it, and
a file only if such a release names it, with the right size and hash. No account, password or SSH key is needed to
publish.

The app asks every store it knows and GitHub, and takes the newest version any of them has. If a store is down, behind
or has a damaged file, it goes on to the next one, and at last to the whole app.

## For forks: where your updates come from
All of it is set in the repository's settings on GitHub (*Secrets and variables → Actions*); no code changes.

| Name | Kind | What |
|---|---|---|
| `UPDATE_SIGNING_KEY` | secret | signs releases; `make-update keygen` prints it |
| `HERMES_UPDATE_PUBLIC_KEY` | variable | its public half, built into the app and the server; several with commas between them |
| `HERMES_UPDATE_SOURCES` | variable | small updates: the stores the app asks, with commas between them: `https://chat.example.org/updates` |
| `HERMES_UPDATE_ORIGINS` | variable | small updates: the stores a release is published to, written the same way |
| `HERMES_UPDATE_DOWNLOADS` | variable | whole app: only if it is not on the GitHub releases of this repository |

- New versions and full downloads come from the releases of the repository the workflow runs in, so a fork follows its
  own without any setting.
- Without `HERMES_UPDATE_SOURCES` the app always downloads the whole app. That works fine, it is only larger.
- Without a key the app can't update itself and only links to the release page.
- `HERMES_UPDATE_DOWNLOADS` is an address that `/v<version>/<file>` is added to, for the files `SHA256SUMS`,
  `SHA256SUMS.sig` and the portable zip or Linux tarball.
- Builds by hand take the same names from the environment, and `HERMES_UPDATE_REPO=owner/name` for the repository.

`make-update` comes from `cargo build --release -p hermes-client-core --bin make-update`.

A second key, kept offline, is worth having: put its public half after the first in `HERMES_UPDATE_PUBLIC_KEY`. If the
first secret ever leaks, sign a release with the second one that no longer has the first key built in.

## Host a store on its own
This keeps updates apart from the chat server, so they go on while that one is off. nginx gives out the files, and
`hermes-server updates` only takes in new releases; it needs no config or database.

1. Copy the `hermes-server` program to `/usr/local/bin/hermes-updates` (a copy of its own, so replacing the chat server
   doesn't touch it).
2. Make a user and the folder:
   ```
   useradd --system --home-dir /var/lib/hermes-updates --shell /usr/sbin/nologin hermes-updates
   install -d -o hermes-updates -g hermes-updates -m 755 /var/lib/hermes-updates/updates
   ```
3. Install [`deploy/updates/hermes-updates.service`](../deploy/updates/hermes-updates.service) to `/etc/systemd/system`,
   put your public key into it, and run `systemctl enable --now hermes-updates`.
4. Install [`deploy/updates/nginx-updates.conf`](../deploy/updates/nginx-updates.conf) to `/etc/nginx/snippets`, add
   `include snippets/nginx-updates.conf;` to the `server` block of your site, and run `nginx -t && systemctl reload nginx`.

`https://<your site>/updates/latest.json` answers 404 until the first release is published. The two newest releases are
kept, 200-300 MB in all; older files are cleared by themselves.

## Or host it in a chat server
In `hermes.toml`:

```toml
[updates]
enabled = true
accept_uploads = true
# public_keys = ["..."]    # only for servers built without a key, or for a fork's own
```

Restart. The store is at `/updates` on the server's own address, and is there only while the server runs.

## Copy another store's updates
Run this now and then, for example from a timer. It needs no key, and copies only what is missing:

```
make-update copy --from https://chat.example.org/updates --to https://mine.example.org/updates
```

## Publish
The release workflow does it before it makes the GitHub release, so apps find the small update first. If a store can't be
reached, the release comes out all the same, with an error on the *update stores* job: run that job again later. Versions
with a `-` (test versions) are not put into stores.

By hand, with the files `make-update build` made:

```
make-update publish --dir update --version 1.6.0 --url <release page> --to https://chat.example.org/updates
```

## A store's files
`latest.json` holds the newest version, its notes and the hashes of its manifests, with the signature. Everything else is
`objects/<SHA-256 of the file>`: manifests, compressed files and patches. `hermes_proto::updates` has the exact format.
