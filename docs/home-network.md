# A server at home

A spare computer or a Raspberry Pi is plenty for a group of friends. It has to stay on, and people have to be
able to reach it. Which of these are you?

## Only people in the same home

1. Put `hermes-server` in a folder of its own and run `hermes-server setup` there. Choose **1**, *People in my home
   network*. It suggests this computer's address, such as `192.168.1.5`.
2. Let the port through the firewall, with the commands it prints.
3. In your router, give this computer a **fixed address** (often called *DHCP reservation* or *static lease*).
   Otherwise it gets another one some day, and the invite links stop working.
4. `hermes-server run`, and open the link it shows in the app.

## People elsewhere too

Your router keeps visitors out unless you tell it where they should go. That is called *port forwarding*.

1. Find your public address: search for "what is my IP" in a browser at home.
2. **Compare it** with the address your router shows for its internet connection (*WAN* or *Status* page).
   - The same: go on.
   - Different, or the router's starts with `10.` or `100.64.` to `100.127.`: your provider shares one address among many homes, and
     forwarding can't work. See [Without a public address](#without-a-public-address).
3. In the router, forward **TCP 7700** and **UDP 7700** to this computer's address at home, and give it a fixed
   address as above. UDP is for voice: without it everything works except calls.
4. Run `hermes-server setup` and choose **2**. As the address, type your public address or a name for it.
5. `hermes-server run`, then `hermes-server doctor` in a second window.

**Try it from outside**, for example from a phone on mobile data. Many routers don't let you use your own public
address from inside, so a failure at home proves nothing.

### When the address changes

Most homes get a new public address now and then. A *dynamic DNS* name follows it: your router probably supports one
(look for *DDNS*), and services such as DuckDNS or No-IP offer free ones. Use that name as the server's address from
the start, because invite links and saved accounts contain it.

### Without a public address

- **IPv6:** many providers that share IPv4 addresses give every home real IPv6 ones. Hermes listens on both. Allow
  TCP and UDP 7700 to this computer in the router's IPv6 firewall, and use a name with an AAAA record. People whose
  own connection has no IPv6 can't reach it.
- **A private network** such as Tailscale, ZeroTier or WireGuard: everyone installs it, and the server's address in
  that network becomes `public_host`. Nothing has to be opened in the router.
- **A small rented server** (VPS): the [install script](../README.md#way-1-install-script-linux) does everything there.
- Ask your provider for a public address; some give one for free or a small fee.

Tunnels made for websites, such as Cloudflare Tunnel, carry text but **not voice**, which uses UDP.

## Is that safe?

- Only Hermes becomes reachable, not the rest of your network. Keep it up to date.
- With the default *Invite only*, strangers can't make an account.
- Friends can see your home's public address, like with any server you run at home.
