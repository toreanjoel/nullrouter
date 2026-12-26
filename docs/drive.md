# On a flash drive

Put the files for every system you use in one folder. They share the same
settings, keys and chats.

```
STICK/
  nr/
    nr-darwin-arm64        the files you need
    nr-linux-amd64
    nr-windows-amd64.exe
    nr.json                settings, made by the first run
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

- **Lock the tunnel** with `/wg lock` before you carry the drive around. Flash
  drives usually have no file permissions, so anyone holding it can read what isn't locked.
- **Leave nr before you pull the drive out.** If you forget, it stops itself within a
  few seconds. Saved chats are kept; a reply in progress is lost.
- **`Permission denied` on Linux**: the drive was mounted without the right to run
  programs. `sudo mount -o remount,exec /media/$USER/STICK`
- **FAT and exFAT have no symlinks**, so `npm install` and Python virtual
  environments can fail in `work/`. Keep those projects on the computer.
- **A drive shared on the network** can be used by several devices at once. Give each
  its own key: `nr share key one two three`, or
  [with your own WireGuard server](tunnel.md#several-devices-at-once).
