# Using NullRouter

## Where it works

Started inside a project, nr works there. Started from its own folder, your home
folder or the top of a drive, it works in `work/` next to it. `-C <folder>` names
another, and `/folder` changes it while nr runs, which starts a new chat.

## What the model can do

It can read, list, search, write and edit files, and run commands. Setup checks
whether a model can call tools. One that can't still chats, and `/model` picks another.

Writes, edits and commands ask first: `y`, `n`, or `a` for everything until nr
stops. A command is stopped after five minutes. Long output is cut to its start and
end, with the whole of it saved under `out/` for the model to search.

It also has:

- **explore**: a read-only helper answers a question in a chat of its own, so
  reading many files doesn't fill yours.
- **consult**: asks your stronger model when stuck, at most twice a message.
- **tasks**: reads `.nr/tasks.md` in the project (`- [ ] like this`) and ticks off
  what is done.

## Long chats

Near 75% of the context window you gave at setup, nr summarises the chat and goes on
from the summary. Terse mode (`/terse`) keeps replies short to use less of it.

Chats are saved after every step. `/sessions` lists those of this folder, `/resume`
loads one.

## When the connection drops

A long run survives it. nr waits for the model server to be back and carries on by
itself, in the terminal, on the page and with `-plain`:

```
connection lost, waiting...
back, carrying on
```

- **Nothing runs twice.** The reply that was cut off is thrown away and asked for again.
  Commands and edits that are done stay done.
- **It gives up after ten minutes**, trying a little less often each time. What it read
  and did is saved: type `continue` to go on from there.
- **You can stop it** while it waits: Esc or Ctrl-C, or the page's stop button.

A network that just goes silent is noticed after about a minute and a half. If it is back
before that, the reply simply goes on.

nr doesn't wait when the server refuses a request, when you turned the tunnel off, or when
the server hasn't answered since nr started: then you see at once what is wrong.

## Images

For a model that can see. With llama.cpp, start it with its `--mmproj` file.

- In the terminal, put the path in the message or drop the file on the window:
  `what is wrong in ~/shot.png`
- In the browser, use the picture button, paste, or drop.

PNG, JPEG, GIF and WebP, up to 8 MB each and six a message.

## In the browser

`/web` moves the chat to a page, and `-web` starts there. nr serves the page itself,
on this device only, and it loads nothing from the internet. nr keeps running in the
terminal behind it: closing that ends both.

Whoever has the page can run commands through nr, so each link works once. The
terminal shows a new one for another browser.

## The files it keeps

All next to the binary, or in the folder named by `NR_HOME`:

| | |
|---|---|
| `nr.safe` | the key to the files below, sealed with your password. Without it they can't be read |
| `nr.json` | servers, models, the tunnel. Holds keys: don't share it |
| `wg.conf`, `wg-keys/` | tunnels, see [The tunnel](tunnel.md) |
| `sessions/` | chats and their images |
| `history` | messages you typed, for the arrow keys |
| `nr.usage.jsonl` | a line per model call, for `/usage` |
| `out/`, `work/` | long output, and your projects |

All but `work/` is locked once you set a password: see [If you lose it](drive.md#if-you-lose-it).

To remove nr, delete its folder.
