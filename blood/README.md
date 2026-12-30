# nr-blood

[NullRouter](../README.md), written in
[Blood](https://github.com/anomalyco/blood): chat with your own model from a
terminal or the browser, and let it work in a folder. One file of about 1 MB,
nothing to install where you use it.

**This is a test, on its own branch.** Expect changes.

The Rust NullRouter is the main one. This is the same idea in a new language,
with less in it:

| | here | Rust |
|---|---|---|
| Terminal and browser, sharing one chat | yes | yes |
| Reads and edits files, runs commands, asks first | yes | yes |
| What it saves is locked with a password | yes | yes |
| Waits for a lost connection and carries on | yes | yes |
| Its own WireGuard tunnel, relay and share | no | yes |
| Images | no | yes |

So the model has to be on this device, on your network, or behind a VPN that
is already on. nr-blood refuses addresses on the internet, as it speaks plain
HTTP.

## Use

    nr-blood          in this terminal
    nr-blood -web     and in the browser
    nr-blood -setup   set the model server again

The first start asks for a password and for your model server: llama.cpp,
Ollama, or another one with an OpenAI-style address, such as
`http://192.168.1.20:8080/v1`. `/help` lists the commands.

Settings and chats are saved next to the program, locked. The `work` folder,
where the model works, is not. `NR_HOME` puts all of it elsewhere.

## Build

There are no ready-made files. You need Blood 0.0.28.

- **Mac:** `./build.sh`
- **Windows (x64):** `powershell -ExecutionPolicy Bypass -File build.ps1`. The
  top of that file lists what to install first.
- **Linux:** `./build.sh`. It needs `git`, Clang 16 or newer and `lld`. For one
  file that runs on any Linux, install `musl-dev` too and use
  `./build.sh --target x86_64-unknown-linux-musl` (or `aarch64-unknown-linux-musl`).

`blood test` runs the tests. After changing `page/`, run `python3 pack.py`.

| | size |
|---|---|
| Mac, Apple silicon | 1.00 MB |
| Mac, Intel | 1.15 MB |
| Linux, x64, any distribution | 1.18 MB |
| Linux, arm64, any distribution | 1.09 MB |

## What has been tried

- **Mac, Apple silicon:** the terminal, the browser page, and real work with a
  model (Qwen3 4B on llama.cpp). The Intel file builds but hasn't been run.
- **Linux, x64 and arm64:** the terminal. The browser page hasn't been tried.
- **Windows:** nothing yet. `build.ps1` is there, but no program has come out
  of it.
- **Through `nr relay`, with the WireGuard app on:** not yet. It should work
  with a key from `nr share key laptop -conf`, which the Rust one makes.

## Know this first

Blood is pre-alpha and changes often. Its encryption has not been audited, and
its own documentation says not to use it in production. The lock keeps a lost
drive from being read by whoever finds it; don't trust it with more than that.
