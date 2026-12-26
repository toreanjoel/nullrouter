# With your own WireGuard server

> [!TIP]
> Starting from nothing? [`nr share`](share.md) is much less work, and needs none of this.

nr runs WireGuard inside itself. The machine at home needs a normal WireGuard
server; the machine you use nr on needs nothing.

```
  any laptop                                 home
┌────────────┐    encrypted, UDP    ┌───────────────────┐
│ nr         │ ───────────────────▶ │ WireGuard 10.0.0.1 │
│ 10.0.0.5   │     port 51820       │ model server :8080 │
└────────────┘                      └───────────────────┘
```

Already have a WireGuard server? Go to [Connect nr](#2-connect-nr).

## 1. Set up the home machine

These commands are for Debian or Ubuntu, on the machine with the model server.

Install WireGuard and make its key:

```sh
sudo apt install wireguard
sudo sh -c 'umask 077; wg genkey > /etc/wireguard/home.key'
sudo sh -c 'wg pubkey < /etc/wireguard/home.key'     # the public key: nr asks for it
```

Write the config, with the private key filled in:

```sh
sudo sh -c 'umask 077; cat > /etc/wireguard/wg0.conf' <<CONF
[Interface]
Address = 10.0.0.1/24
ListenPort = 51820
PrivateKey = $(sudo cat /etc/wireguard/home.key)
CONF
```

Start it, now and at every boot:

```sh
sudo systemctl enable --now wg-quick@wg0
```

If the machine has a firewall, open the tunnel's port, and the model server's
port inside the tunnel only:

```sh
sudo ufw allow 51820/udp
sudo ufw allow in on wg0 to any port 8080 proto tcp
```

Last, in your router, forward **UDP port 51820** to this machine. The address nr
connects to is your router's public one, or a dynamic DNS name if it changes.

If your provider doesn't give you a public address (often called CGNAT), a
forwarded port can't be reached from outside. You then need a server in between that
does have one: that is what [`nr relay`](share.md) is for.

## 2. Connect nr

Start nr and answer `y` to the WireGuard question, or run `nr -wireguard` later.

**Let nr make the key.** Press Enter when it asks for a `.conf`, then give it:

| It asks for | Example |
|---|---|
| This machine's tunnel IP | `10.0.0.5`, one that nothing else uses |
| Home machine's public key | from `wg pubkey` above |
| Home machine's address and port | `home.example.com:51820` |
| Addresses to reach through the tunnel | `10.0.0.0/24` |

nr shows a `[Peer]` block. Add it to the end of `/etc/wireguard/wg0.conf` at home:

```ini
[Peer]
# nr
PublicKey = <shown by nr>
AllowedIPs = 10.0.0.5/32
```

and load it without cutting off anyone connected:

```sh
sudo bash -c 'wg syncconf wg0 <(wg-quick strip wg0)'
```

**Or bring a client `.conf`** that your WireGuard server made for this device. Put
it next to nr as `wg.conf` and nr connects at start, or point at it with
`/wg use <file.conf>`.

Then give nr the model server's address *inside* the tunnel: `10.0.0.1:8080`.

## 3. Lock it

The private key lets whoever has it into your network. Lock it with a password:

```
/wg lock
```

nr keeps only the encrypted tunnel (Argon2id and XChaCha20-Poly1305), offers to
delete the plain `.conf`, and asks for the password at each start. Enter on its own
starts without the tunnel. A lost password can't be recovered: set the tunnel up
again with a new key, and remove the old `[Peer]` at home.

## Several devices at once

A WireGuard key works on one device at a time. If several devices will be on
together, make a key for each:

```
/wg keys new 5
```

nr asks for the first tunnel IP and a password, makes five locked keys in
`wg-keys/`, and shows five `[Peer]` blocks to add at home. They are shown once.

Each nr borrows a free key while its tunnel is up and gives it back when it stops.
If a device disappears, its key is free again after about 40 seconds. `/wg keys`
shows who has which.

You can also put your own `.conf` files in `wg-keys/`; `/wg keys` offers to lock
them. While that folder has keys, the tunnel in `wg.conf` or `nr.json` isn't used.

One password opens all of them. To shut a device out, remove its `[Peer]` at home.

## When it doesn't work

`/wg` shows the tunnel's state and the time of the last handshake.

| What you see | What to check |
|---|---|
| No handshake | The port forward is UDP and points at the right machine; the `[Peer]` was added and loaded; both public keys match |
| It works on the home network but not outside | Your provider may not give you a public address |
| "answered, but nothing accepts connections" | The model server is stopped, or listens on 127.0.0.1 only. Start it with `--host 0.0.0.0` (Ollama: `OLLAMA_HOST=0.0.0.0`). At home, `ss -ltn` should show `0.0.0.0:8080` |
| It connects, but longer replies or images stall | Packets are too big for something on the way. Add `MTU = 1280` under `[Interface]` in the `.conf`. nr uses 1360 when it names none |
| It drops when a second device connects | Both use the same key. Make one for each |
| "is on the public internet" | nr was given the home machine's public address. Use the one inside the tunnel |

`/wg` prints your home's public address. Leave it out of screenshots and bug reports.
