# On a flash drive

Put the files for every system you use in one folder. They share the same
settings, keys and chats.

```
STICK/
  nr/
    nr-darwin-arm64        the files you need
    nr-linux-amd64
    nr-windows-amd64.exe
    nr.json  nr.safe       settings, and the lock on all of this
    wg-keys/  sessions/    keys and chats
    work/                  your projects; the model works here
```

Start the one for the machine you are on, from a terminal:

```sh
/Volumes/STICK/nr/nr-darwin-arm64          # Mac
/media/$USER/STICK/nr/nr-linux-amd64       # Linux
E:\nr\nr-windows-amd64.exe                 # Windows
```

To work on a project that is on the computer instead: `-C ~/project`.

## Good to know

- **Leave nr before you pull the drive out.** If you forget, it stops itself within a
  few seconds. Saved chats are kept; a reply in progress is lost.
- **`Permission denied` on Linux**: the drive was mounted without the right to run
  programs. `sudo mount -o remount,exec /media/$USER/STICK`
- **FAT and exFAT have no symlinks**, so `npm install` and Python virtual
  environments can fail in `work/`. Keep those projects on the computer.
- **A drive shared on the network** can be used by several devices at once. Give each
  its own key: `nr share key one two three`, or
  [with your own WireGuard server](tunnel.md#several-devices-at-once).

## If you lose it

nr asks for one password at each start. Without it, whoever finds the drive can't read:

| Locked | |
|---|---|
| `sessions/` | chats and their images |
| `history`, `out/` | what you typed, and long command output |
| `nr.json`, `nr.usage.jsonl` | servers, API keys, tunnel, usage |
| `wg-keys/` | the keys into your network |

**Not locked:** `work/`, where your projects are. Commands and other programs need to read
those files. Keep private projects somewhere else, or encrypt the whole drive with your
system's own tool.

File names and dates can be seen too: when a chat was started, but not what it was about. If
the drive is pulled out while nr runs, `wg-keys/` still has the name of that computer.

- **`/lock`** sets the password, or changes it. The tunnel gets the same one.
- **A drive you used without a password:** `/lock` locks the files that are there, but
  recovery tools can still find deleted copies of old chats. Start with a new drive, or erase
  this one fully: a quick format doesn't remove them.
- **Lost the drive?** Run `nr share remove <name>` on the machine with the model too.
- **Lost the password?** It can't be recovered, and the chats are gone with it.

A random key encrypts the files with XChaCha20-Poly1305. `nr.safe` holds that key, sealed
with your password through Argon2id. Pick a long one: someone who has the drive can try as
many as they like.
