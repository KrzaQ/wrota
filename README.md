# wrota

`wr` shows the tmux sessions of your servers side by side. You pick one, and
`wr` attaches to it. The name is Polish for "gate".

```
wrota 0.1.0
┌ alpha ─────────────────────┐┌ beta ──────────────────────┐
│● website                 2m││● database                1h│
│  notes                   3h││  backup                  4d│
└────────────────────────────┘└────────────────────────────┘
```

Sessions that you attached to last come first. A green dot marks a session
that has a client. Each server answers on its own, so a slow or dead server
does not block the others.

## Install

You need Rust, `ssh` and, on each server, tmux. `wr` runs on Linux, WSL and
macOS.

```
make install
```

Copy `config.example.toml` to `~/.config/wrota/config.toml` and list your
servers there. The comments in that file explain every setting.

`wr` never asks for a password while it collects the sessions. Each server
must accept your ssh key without a prompt.

## Use

- `wr` opens the picker.
- `wr ls` prints all sessions as text. `*` marks a session that has a client.
- `wr SERVER SESSION` attaches at once.
- `wr SESSION` attaches if exactly one server has that session. Otherwise it
  opens the picker with that name as the filter.

`-d` detaches the other clients of the session. Without it, all clients share
the session.

Keys in the picker:

- arrows, `hjkl`, `Tab`: move
- `Enter`: attach
- `d`: attach and detach the other clients
- `/`: filter. An arrow key leaves the field and keeps the filter.
- `Esc`: clear the filter, or quit
- `r`: refresh
- `q`, `Ctrl+C`: quit

Inside tmux, `wr` shows the sessions but does not attach. This prevents tmux
inside tmux.
