# For coding agents

Someone gave you this repository so that you help them set up NullRouter (`nr`). Follow
the steps in order. Do what you can yourself, and hand over the parts marked **Person**.
To change the code instead, go to [the last section](#working-on-the-code).

## What you are setting up

`nr` is one program with three roles. Nothing else gets installed: WireGuard is inside it.

| Where | Command | Role |
|---|---|---|
| A small server with a public address (VPS) | `nr relay` | passes encrypted packets on; can't read them |
| The machine with the model | `nr share` | connects out to the relay and shares one model server |
| A flash drive or laptop | `nr` | the chat; opens the tunnel with a key made by `nr share` |

## Rules

- **Never handle the password.** Don't ask for it, and don't pass it to a command. The
  person types it in their own terminal, not in one that you run.
- **Don't open these files**, they hold secrets: `nr.json`, `nr.safe`, `share.json`, `relay.json`,
  `*.key`, `wg-keys/`, `*.conf`.
- **Treat the relay code (`nr1-…`) as a password.** Keep it out of files, commits and issues.
- **Ask before** you change a firewall, use `sudo`, or install a background service.
- **Don't open the model server to the internet.** It can stay on `127.0.0.1`, and no router
  port needs opening.
- **Don't start nr with `-yes`.** It lets the model run commands without asking.
- nr has no HTTPS and doesn't work with hosted APIs. Don't try to point it at one.

## 0. Ask first

1. Is the model on the same computer they will chat from? Then do step 1, have them run
   `./nr`, and stop there.
2. Do they have a WireGuard server that reaches the model already? Then use
   [docs/tunnel.md](docs/tunnel.md) in place of steps 2 to 4.
3. Otherwise, find out:
   - how to reach the VPS (`ssh` user and address), and who its provider is
   - which machine runs the model, with which server, on which port
   - which systems they will plug the drive into

No VPS yet? A virtual machine on their own network can stand in:
[docs/share.md](docs/share.md#try-it-without-a-vps).

## 1. Build it

Needs stable [Rust](https://rustup.rs). There are no ready-made downloads. Run `uname -sm` on
each machine to see which file it needs.

For the machine you are on:

```sh
cargo build --release        # makes target/release/nr
```

For a Linux server, from another system (`aarch64` instead of `x86_64` for ARM):

```sh
python3 -m venv target/zig && . target/zig/bin/activate
pip install ziglang cargo-zigbuild
rustup target add x86_64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-musl
# makes target/x86_64-unknown-linux-musl/release/nr
```

On a Mac, `./build.sh` makes all six at once; the README lists the targets it needs. Don't
build on a VPS with less than 2 GB of memory.

**Give nr a folder of its own on each machine**, such as `~/nr/`. It keeps its settings and
keys next to itself, so don't run it from `target/`.

## 2. The VPS

Copy the Linux file to `~/nr/nr` on the VPS. There, with the address the person uses to reach it:

```sh
cd ~/nr && sudo ./nr relay install -address <public address>
./nr relay code              # prints the code for step 3
```

Always give `-address`: many servers only know their private one.

**Open UDP port 51820 in both places:**

1. The server's own firewall, if one is on.
   - `sudo ufw status` says active: `sudo ufw allow 51820/udp`
   - firewalld: `sudo firewall-cmd --permanent --add-port=51820/udp && sudo firewall-cmd --reload`
   - Oracle's Ubuntu images: the `iptables` line in [docs/share.md](docs/share.md#1-the-small-server)
2. **Person:** the provider's firewall, on its website. Inbound, **UDP** and not TCP, 51820,
   from `0.0.0.0/0`. Where to click, per provider, is in the same section.

## 3. The machine with the model

Copy the file for that machine to a folder of its own. Check that the model server answers:

```sh
curl -s http://127.0.0.1:<port>/v1/models
```

**Person:** run this in your own terminal, in that folder:

```sh
./nr share
```

Tell them what it asks, in this order:

1. **Relay code**: the one from step 2. `✓ the relay answers` means the port is open.
2. **Model server address**: such as `127.0.0.1:8080`. It finds Ollama, LM Studio and
   llama.cpp by itself.
3. **Name for the key**: such as `laptop`.
4. **A password**, twice. It locks the key, and nobody can recover it.
5. **Keep it running in the background?** Yes. Without it, the window has to stay open.
   Windows doesn't ask: have Task Scheduler start it. On a Mac, say no while trying a relay
   on your own network, as macOS can block that for background programs.

The key is now in `keys/laptop.key`, next to nr.

## 4. The flash drive

Put these in one new folder on the drive, and delete the key from the model machine:

```
nr/
  nr-darwin-arm64            the file for each system they use
  nr-linux-amd64
  laptop.key
```

**Person:** start nr from a terminal in that folder, type the password, pick a model, chat.
The same password locks the chats and settings nr saves there. It doesn't lock `work/`, where
projects go: tell them that.

One key works on one device at a time. For more: `./nr share key <name>`, which also asks for
a password, so the person runs it.

## 5. Check it

Once both run in the background, these print how things are and end:

```sh
./nr relay                   # on the VPS: "The model machine is connected."
./nr share                   # on the model machine: "relay: connected"
```

If nothing runs in the background, the same commands **start** it and don't return.

| Problem | Check |
|---|---|
| `no answer from the relay` | The provider's firewall first, UDP and not TCP. Then the server's own. Then that the relay runs and this is its newest code |
| Connected, but no models | Is the model server running? `./nr share model <address>` changes it; the keys stay valid |
| No handshake | Is `nr share` running, the machine awake, the key not removed? Some networks block UDP: try a phone's hotspot |
| It drops when a second device connects | Both use the same key |

More: [docs/share.md](docs/share.md), with Docker, [docs/drive.md](docs/drive.md),
[docs/guide.md](docs/guide.md). Every role explains itself: `nr -help`, `nr relay help`,
`nr share help`.

To undo it: `nr share uninstall`, `nr relay uninstall`, then delete the folders.

## Working on the code

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

`tools/e2e.sh` installs services, so run it only on a machine to throw away. Small size is a
goal: don't add a library without a good reason.
