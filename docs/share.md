# Your model, from anywhere

<p align="center">
  <img src="images/share.png" alt="Any laptop with a flash drive connects to a small server, and so does your machine with the model. The server passes the encrypted traffic on and can't read it.">
</p>

`nr` does all three parts. You need the machine your model runs on, and a small server
with a public address: the cheapest VPS there is will do. Nothing is opened on your
router, and there is no WireGuard to install anywhere.

| | Where | Run |
|---|---|---|
| **1** | The small server | `./nr relay` |
| **2** | The machine with the model | `./nr share` |
| **3** | Your flash drive | `./nr` |

`nr` here is the file [built](../README.md#1-build-it) for that machine. No VPS yet? A virtual
machine works for [a first try](#try-it-without-a-vps).

# 1. The small server

Copy the Linux file from `dist/` to it and start it:

```sh
scp dist/nr-linux-amd64 you@your-server:nr
ssh you@your-server
./nr relay
```

<p align="center">
  <img src="images/relay-start.png" width="760" alt="nr relay names the port to open and prints a code">
</p>

**Open the port.** This is the one thing people miss. Your provider has a firewall of its
own, on its website, next to any on the server. Allow **inbound UDP, port 51820, from
0.0.0.0/0**.

<details>
<summary><b>Where to find that, per provider</b></summary>
<br>

| Provider | Where |
|---|---|
| **AWS** | EC2 → the instance → Security → its security group → Edit inbound rules → Custom UDP |
| **Google Cloud** | VPC network → Firewall → Create firewall rule → Ingress, UDP |
| **Azure** | The virtual machine → Networking → Inbound port rule → UDP |
| **Oracle Cloud** | Virtual cloud network → Security list → Ingress rule → UDP, *destination* port 51820. Its Ubuntu images also block it on the server: `sudo iptables -I INPUT -p udp --dport 51820 -j ACCEPT && sudo netfilter-persistent save` |
| **Hetzner, DigitalOcean, Linode** | Open already, unless you put a cloud firewall on the server |
| **Vultr** | Its Ubuntu images can have `ufw` on: `sudo ufw allow 51820/udp`. If you use a Vultr firewall group, open it there too |

On any server, `sudo ufw status` shows whether `ufw` is on. If it is: `sudo ufw allow 51820/udp`

</details>

**Copy the code.** It starts with `nr1-`. `./nr relay code` shows it again.

# 2. The machine with the model

Start your model server as usual, then:

```sh
./nr share
```

<p align="center">
  <img src="images/share-start.png" width="760" alt="nr share takes the code, finds the model server, makes a key and offers to keep running">
</p>

It takes the code and tells you at once if the port is still closed. It finds Ollama,
LM Studio and llama.cpp by itself; any other OpenAI-compatible server works by its address.

> [!TIP]
> The model server can stay on `127.0.0.1`. It only needs `0.0.0.0` when it runs on
> another machine than `nr share`.

# 3. Your flash drive

Put the key next to nr on the drive and start nr:

```
STICK/nr/
  nr-darwin-arm64
  laptop.key
```

It asks for the password, connects, and lists your models. That's all.

# Keys

| On the machine with the model | |
|---|---|
| `nr share key phone` | make another key |
| `nr share key phone -to /Volumes/STICK/nr` | make it right on the drive |
| `nr share keys` | list them |
| `nr share remove phone` | it stops working at once |
| `nr share key phone -conf` | a `.conf` for the WireGuard app, for apps other than nr; not locked |

- **One key, one device at a time.** For a drive that several devices use at once, make one
  for each: `nr share key one two three`.
- **Lost the drive?** The key on it is locked with your password. Remove it anyway.
- **Another model or model server** needs no new keys: `nr share model`.

# Try it without a VPS

A virtual machine on your own network can play the small server. Give it a **bridged**
network, so that your other devices reach it, run `./nr relay` in it, and answer with the
address it has on your network, such as `192.168.1.50`. This works at home only, but every
step is the same as with a real one.

On macOS 15 or newer, `nr share` in the background may not reach your own network until
you allow it: System Settings → Privacy & Security → Local Network. A relay on the
internet is not affected.

# More

<details>
<summary><b>What each part can see</b></summary>
<br>

| | |
|---|---|
| **The relay** | that packets pass, when, how many, and between which addresses. Not what is in them: it never has a key |
| **A device with a key** | your model server, all of it. Nothing else on that machine or your network, and no other device |
| **Anyone else** | nothing. To a stranger the relay's port looks closed |

The tunnel is WireGuard, from the laptop to the machine with the model. The relay's code
only lets a machine use the relay; it opens no model. Who has it could get in the way of
your connection, so if it leaks, `nr relay new-code` makes a new one and `nr share relay`
takes it.

</details>

<details>
<summary><b>Keep it running</b></summary>
<br>

Both ask on their first run, and `nr relay install` or `nr share install` does it later:
with systemd on Linux and launchd on a Mac, no more rights than it needs, and started
again after a restart. `uninstall` undoes it. Run `nr relay` or `nr share` at any time to
see how it is doing.

On a Mac it starts when you log in, and keeps the Mac from going to sleep by itself. For
one that nobody logs in to: `sudo ./nr share install`.

On Windows, have Task Scheduler start `nr share` at startup.

</details>

<details>
<summary><b>With Docker</b></summary>
<br>

```sh
docker build -t nr https://github.com/toreanjoel/nullrouter.git
```

The relay, with your server's public address in place of `203.0.113.7`:

```sh
docker run -d --name nr-relay --restart unless-stopped --cap-drop ALL --read-only \
  -p 51820:51820/udp -v nr-relay:/data nr relay -address 203.0.113.7
docker logs nr-relay
```

The machine with the model, on Linux. The first line asks the questions; leave it with
Ctrl-C once it says it is ready. The second makes a key in the current folder, and the
third keeps it running:

```sh
docker run -it --rm --network host -v nr-share:/data nr share
docker run -it --rm -v nr-share:/data -v "$PWD:/here" nr share key laptop -to /here
docker run -d --name nr-share --restart unless-stopped --network host -v nr-share:/data nr share
```

With Docker Desktop on a Mac or Windows leave `--network host` out, and give
`host.docker.internal` and the port as the model server's address.

Building takes about 2 GB of memory. On a small VPS, use the program itself.

</details>

<details>
<summary><b>Without a relay</b></summary>
<br>

Press Enter when `nr share` asks for the code. Your devices then connect to that machine
directly: on the same network, or from outside if your router forwards UDP port 51820 to it.

</details>

# When it doesn't work

| What you see | What to check |
|---|---|
| `nr share` says the relay doesn't answer | The provider's firewall, first of all: **UDP**, not TCP. Then that `nr relay` runs, and that this is its newest code |
| nr connects, but the model server doesn't answer | On the machine with the model, `nr share` shows how things are. Is the model server running? |
| No handshake | Is `nr share` running, and the machine awake? Has the key been removed? Some networks block UDP: try your phone's hotspot |
| It drops when a second device connects | Both use the same key. Make one for each |
| UDP 51820 is blocked where you are | `nr relay -port 443`, open UDP 443, give `nr share relay` the new code, and make the keys again: they hold the old port |
