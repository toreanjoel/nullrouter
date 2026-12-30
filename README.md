<p align="center">
  <img src="docs/images/banner.png" alt="NullRouter: your own AI, from any laptop. One small file on a flash drive.">
</p>

<h3 align="center">
  <a href="#get-started">Get started</a> &nbsp;·&nbsp;
  <a href="docs/share.md">From anywhere</a> &nbsp;·&nbsp;
  <a href="#set-up-with-your-agent">Set up with your agent</a> &nbsp;·&nbsp;
  <a href="docs/drive.md">Flash drive</a> &nbsp;·&nbsp;
  <a href="docs/guide.md">Guide</a>
</h3>

<p align="center">
  <img src="docs/images/demo.gif" width="820" alt="nr asks for the tunnel password, writes a file after a yes, runs it after another, and answers">
</p>

> **This branch is a test of NullRouter in Blood.** That code is in [blood/](blood/).
> Everything else here is the Rust version, the same as on `main`.

# How it works

<p align="center">
  <img src="docs/images/how.png" alt="A flash drive with nr in any laptop, an encrypted WireGuard tunnel, and your own machine with the GPU at the other end">
</p>

Plug in, start `nr`, type your password. You're using **your own model on your own
hardware**, from a laptop that has never seen either.

| | |
|---|---|
| **One file** | Settings, keys and chats sit next to it on the drive |
| **Its own tunnel** | WireGuard inside the program, for its traffic only |
| **Locked** | Chats, settings and keys are encrypted with your password |
| **Asks first** | You see every change and command before it happens |
| **Terminal or browser** | `/web` moves the same chat to a page |

# Get started

### 1. Build it

There are no ready-made downloads yet, so for now you build it from source. Releases are coming.

You need [Rust](https://rustup.rs), the stable version.

```sh
git clone https://github.com/toreanjoel/nullrouter
cd nullrouter
cargo build --release
```

That makes one file for the machine you are on: `target/release/nr`, or `nr.exe` on
Windows. Copy it to your flash drive or a folder of its own, as its settings, keys and
chats go next to it:

```sh
mkdir -p ~/nr && cp target/release/nr ~/nr/ && cd ~/nr
```

<details>
<summary><b>For every system at once, and a third smaller</b></summary>
<br>

`build.sh` also builds Rust's own library, for size. On a Mac:

```sh
rustup toolchain install 1.85.1 --component rust-src
rustup target add --toolchain 1.85.1 aarch64-apple-darwin x86_64-apple-darwin \
  aarch64-unknown-linux-musl x86_64-unknown-linux-musl \
  aarch64-pc-windows-gnullvm x86_64-pc-windows-gnu
python3 -m venv target/zig && . target/zig/bin/activate
pip install ziglang cargo-zigbuild
./build.sh
```

You get six files in `dist/`. **Each fits on a floppy disk**:

| | Apple silicon / ARM | Intel / AMD |
|---|---|---|
| **macOS** | `nr-darwin-arm64` 0.92 MB | `nr-darwin-amd64` 1.11 MB |
| **Linux** | `nr-linux-arm64` 0.97 MB | `nr-linux-amd64` 1.18 MB |
| **Windows** | `nr-windows-arm64.exe` 1.01 MB | `nr-windows-amd64.exe` 1.27 MB |

Only one of them: `./build.sh dist darwin-arm64`. For a Mac file you don't need the
`python3` and `pip` lines.

</details>

### 2. Start it

```sh
./nr
```

It asks for a password to lock what it saves; **there is no way back in without it**. Then
it finds Ollama, LM Studio or llama.cpp on the same machine, or asks where your model is,
checks it, and remembers. Then try: `make hello.py and run it`

# Use it from anywhere

<p align="center">
  <img src="docs/images/share.png" alt="Any laptop with a flash drive connects to a small server, and so does your machine with the model. The server passes the encrypted traffic on and can't read it.">
</p>

| | Where | Run | What happens |
|---|---|---|---|
| **1** | A small server (VPS) | `./nr relay` | It names the one port to open and prints a code |
| **2** | The machine with the model | `./nr share` | Paste the code. It finds your model and makes a locked key |
| **3** | Your flash drive | `./nr` | With the key next to it: type the password and chat |

Nothing is opened on your router, and the server in the middle can't read a word.

### [Step by step, with pictures →](docs/share.md)

Have a WireGuard server already? [Use that instead](docs/tunnel.md).

# Set up with your agent

Paste this into Claude Code, Codex or any other coding agent:

```
Help me set up NullRouter: https://github.com/toreanjoel/nullrouter
Clone it, read AGENTS.md, and follow it step by step.
```

It builds nr, sets up the server and tells you which port to open. You type the password
yourself: the agent never needs it.

### [The steps your agent follows →](AGENTS.md)

# In the browser too

<p align="center">
  <img src="docs/images/page.png" width="820" alt="The same chat as a page in the browser">
</p>

Type `/web`. The page is served by nr itself, to this device only.

# More

<details>
<summary><b>All commands</b></summary>
<br>

| In the chat | |
|---|---|
| `/model [consult]` | switch the model, or the one it consults |
| `/consult <question>` | ask the stronger model, with this chat as context |
| `/folder [path]` | work in another folder; with no path, browse to one |
| `/tasks` | open tasks in `.nr/tasks.md` |
| `/terse` | short replies on or off |
| `/usage` | calls and tokens per model |
| `/sessions`, `/resume [id]` | saved chats of this folder, and loading one |
| `/wg [up\|down]` | tunnel status, connect, disconnect |
| `/wg use <file.conf>` | use this WireGuard config |
| `/lock` | set the password for chats, settings and keys, or change it |
| `/wg keys`, `/wg keys new <n>` | keys for several devices at once |
| `/web` | go on with this chat in the browser |
| `/clear`, `/quit`, `/help` | new chat, leave, this list |

| Starting nr | |
|---|---|
| `-C <folder>` | the folder the model works in |
| `-web`, `-port <n>` | start in the browser, on another port than 7117 |
| `-plain` | one line at a time, no full-screen interface |
| `-resume` | carry on the latest chat in this folder |
| `-chat` | chat only: no file or command tools |
| `-yes` | allow every change and command without asking |
| `-setup`, `-wireguard` | run setup again, or only the tunnel's part |

| On other machines | |
|---|---|
| `nr relay` | the way in, on a small server: `code`, `new-code`, `install`, `uninstall` |
| `nr share` | the machine with the model: `key <name>`, `keys`, `remove <name>`, `model`, `relay`, `install`, `uninstall` |

Enter sends, Alt+Enter adds a line, Esc or Ctrl-C stops a reply, and Ctrl-C at an
empty prompt leaves.

</details>

<details>
<summary><b>Is it safe?</b></summary>
<br>

- Changes and commands wait for your yes, unless you start with `-yes` or answer `a` (always).
- The file tools can't leave the folder nr works in. **Commands can**: an approved
  command runs as you, with everything you can reach. Read it before you say yes.
- A key from `nr share` is locked with your password, reaches your model server and
  nothing else, and stops working when you remove it.
- **If you lose the drive**, your chats, images, settings and keys on it are encrypted
  with your password. **The files in `work/` are not**: your projects have to stay
  readable for the commands that use them. [More](docs/drive.md#if-you-lose-it)
- nr has no HTTPS. It connects to private addresses and through its tunnel, which
  is encrypted, and refuses public addresses outside it.
- The browser page answers on this device only, and each link to it works once.
- The tunnel is [boringtun](https://github.com/cloudflare/boringtun), Cloudflare's
  WireGuard. nr itself has had no security audit.

</details>

<details>
<summary><b>Tests, and Android</b></summary>
<br>

`cargo test` runs the tests. They include a laptop, a relay and a model machine talking
to each other over a network that loses packets.

On Android, in [Termux](https://termux.dev), `pkg install rust` and
`cargo build --release`. I'm still experimenting with this one.

</details>

<details>
<summary><b>What it isn't</b></summary>
<br>

A replacement for the big coding agents. It has no repo map, language servers, MCP
or automatic commits. It is for small and middle-sized jobs with your own models,
from whatever machine is in front of you.

</details>

<br>

<p align="center">
  <a href="LICENSE">MIT license</a> &nbsp;·&nbsp; <a href="THIRD-PARTY-LICENSES.txt">Libraries inside</a>
</p>
