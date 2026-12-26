# Moving a server

Everything a server is lives in four places. Move all of them and nobody notices: accounts, messages, keys and
sign-ins go on.

| What | Install script | Docker | By hand |
|---|---|---|---|
| Settings | `/etc/hermes/` | `compose.yaml` | `hermes.toml` |
| Database | `/var/lib/hermes/hermes.db` | `data/hermes.db` | `data/hermes.db` |
| Files | `/var/lib/hermes/files/` | `data/files/` | `data/files/` |
| Certificates | `/var/lib/hermes/certs/` | `data/certs/` | `data/certs/` |

Forget `certs` and everyone is warned that the certificate changed.

## To another machine, same address

1. **Old machine:** stop the server (`sudo systemctl stop hermes`, `docker compose stop`, or Ctrl+C). Copying a
   database that is in use gives a broken copy.
2. Pack it. With the install script:

   ```sh
   sudo tar -czf hermes-move.tar.gz -C / etc/hermes var/lib/hermes
   ```

3. **New machine:** install Hermes the same way, with the same domain and port, then stop it again.
4. Unpack over it and give the files to the server's account:

   ```sh
   sudo systemctl stop hermes
   sudo rm -f /var/lib/hermes/hermes.db*          # the empty one the installer made
   sudo tar -xzf hermes-move.tar.gz -C /
   sudo chown -R hermes:hermes /var/lib/hermes
   sudo systemctl start hermes
   ```

   With Docker: copy the `data` folder and `compose.yaml`, then `sudo chown -R 10001:10001 data`.
5. Point the domain's A and AAAA records to the new machine, and open TCP and UDP 7700 there.
6. Run `hermes-server doctor`. Keep the old copy until people have used the new one for a few days, but **don't
   start both**: messages sent to the old one would be lost.
7. If the server has a Let's Encrypt certificate, let the new machine renew it. Once the domain points there, run the
   install script again with `--reconfigure`: it gets a certificate of its own and sets up the renewal. Without this, the
   copied one runs out within three months.

The archive holds private keys and everyone's messages. Copy it over SSH (`scp`) and delete it afterwards.

## To another address

People's apps know the server by its address, so a new one is a new server to them. The data stays, the way in changes.

1. Set `instance.public_host` (and `public_port`), or run `hermes-server setup` again. Restart.
2. Tell everyone the new address **before** the old one goes away. They remove the account in *Settings → Account*
   and add it again at the new address, with the same name and password.
3. They need their **recovery key**, or their password if it opens their messages, to read older encrypted messages
   there. Ask them to look that up first: *Settings → Privacy & safety*.
4. Old invite links stop working; make new ones.

If you can, keep the old name pointing to the server too, so nobody is locked out while people move.

## From a backup only

The nightly backups of the install script (`/var/backups/hermes`) have all of this: `hermes-DATE.db`, `files-DATE` and
`config-DATE.tar.gz`. Install Hermes, stop it, then:

```sh
sudo tar -xzf config-DATE.tar.gz -C /
sudo -u hermes hermes-server restore hermes-DATE.db --config /etc/hermes/hermes.toml
sudo cp -a files-DATE/. /var/lib/hermes/files/
sudo chown -R hermes:hermes /var/lib/hermes
sudo systemctl start hermes
```

Then go on with steps 5 to 7 from above.
