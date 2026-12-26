# lact-ui-testing

Drives the [LACT](https://github.com/ilya-zlobintsev/LACT) GUI in a headless session that stays open between commands. It is made for coding agents, which can look at a screenshot before they decide on the next step.

```sh
cargo install --path .
ln -s "$PWD/skills/lact-ui-testing" ~/.claude/skills/
```

[The skill](skills/lact-ui-testing/SKILL.md) explains how to use it.

It needs `mutter`, `pipewire`, `wireplumber`, `dbus-run-session`, AT-SPI and GStreamer with its PipeWire plugin.

## How it works

`start` leaves a process running that owns the compositor and LACT, and the other commands talk to it over a socket. Every session has its own D-Bus, runtime directory and LACT config. Its files are in `$XDG_RUNTIME_DIR/lact-ui-testing/<session>` until you log out.

With `--sysfs`, use a LACT version that starts the embedded daemon when `_LACT_DRM_SYSFS_PATH` is set. Older ones connect to the real daemon if it runs.

`vendor/waydriver` is waydriver 0.3.10 with `MAX_DEPTH` raised from 20 to 64 in `src/atspi.rs`. LACT nests its widgets deeper than 20 levels. Remove it once a release has a higher limit.
