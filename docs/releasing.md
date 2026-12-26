# Releasing

What to do on the day of a release, in this order. The workflow (`.github/workflows/release.yml`) builds and publishes
everything; it stops by itself when CI did not pass for that commit, when the version has no notes, or when a setting
that updates need is missing.

## Before
1. CI is green on `dev`, and the open "to check by eye" lists have been looked at.
2. `CHANGELOG.md` says everything a user would notice under `## Unreleased`.
3. Try a dry run: *Actions → release → Run workflow* on `dev` without a version. It builds everything and publishes
   nothing. Take the installer from its files, install it on one PC and sign in.
4. **Rehearse the upgrade** if there are new files in `crates/hermes-server/migrations`: make a copy of the real database
   with `hermes-server backup`, give the new server its own config with that copy, another port and `[tls] mode = "off"`,
   and start it. It has to say *Hermes is ready*. Note how long it took: people are offline that long. Delete the copy.

## The release
1. **Update store** (only the first time): set it up as in [update-hosting.md](update-hosting.md), then set the variables
   `HERMES_UPDATE_SOURCES` and `HERMES_UPDATE_ORIGINS` in the repository.
2. **Commit:** the version in `Cargo.toml`, `cargo update -w`, `## Unreleased` renamed to `## X.Y.Z` in `CHANGELOG.md`.
   Push `dev`.
3. **Merge `dev` into `main`.** The app's help links and the install script lead to `main`.
4. **The server first:** back up the database, then upgrade it. It keeps `before-X.Y.Z.db` by itself
   ([going back](self-hosting.md#going-back-to-the-version-before)). Older apps go on working with it; what they can't do
   is in the notes.
5. **The app:** `gh workflow run release.yml --ref dev -f version=X.Y.Z`, right after the server when the notes say that
   older apps miss something. With `-f refresh_ffmpeg=true` now and then, for FFmpeg's fixes.

## After
1. An installed app of the version before finds the update, takes it and starts again.
2. If the job *update stores* failed, run it again on its own. Until then apps download all of Hermes.
3. Record what this version's server sends and stores, for the upgrade tests of the next one: a filled database as
   `crates/hermes-server/tests/fixtures/X.Y.Z.db`, its answers in `crates/hermes-proto/tests/compat/X.Y.Z/`.

## If it goes wrong
- **The app:** delete the release on GitHub, so that nobody new gets it, and release the fix as the next version. Apps
  never go back to an older one by themselves.
- **The server:** [go back to the version before](self-hosting.md#going-back-to-the-version-before). What was written
  since is lost, so decide early.

## For 1.6.0
- Two things in 1.5.1 don't work with the new server: saving a key backup, and signing in to an account that was changed
  to the new sign-in. So release the app right after upgrading the server.
- Apps on 1.5.1 update by themselves, with the update files that this release still carries for them. Later that part of
  the workflow can go.
