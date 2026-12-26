# lact-ui-testing

Drives the [LACT](https://github.com/ilya-zlobintsev/LACT) GUI in a headless session that stays open between commands. It is made for coding agents, which can look at a screenshot before they decide on the next step.

```sh
cargo install --path .
ln -s "$PWD"/skills/* ~/.claude/skills/
```

[The skill](skills/lact-ui-testing/SKILL.md) explains how to use it.

[blocks.yaml](blocks.yaml) is a tree of the pages, dialogs, popovers and windows of LACT, so a session can open them by name, e.g. `block: fan-curve`. `lact-ui-testing check-blocks` finds the ones that no longer work, and [another skill](skills/update-lact-blocks/SKILL.md) updates them for the latest LACT master.

It needs `mutter`, `pipewire`, `wireplumber`, `dbus-run-session`, AT-SPI and GStreamer with its PipeWire plugin. Recording also needs `gst-launch-1.0`, the VP8 and WebM plugins of GStreamer, and `ffmpeg`.

## How it works

`start` leaves a process running that owns the compositor and LACT, and the other commands talk to it over a socket. Every session has its own D-Bus, runtime directory and LACT config. Its files are in `$XDG_RUNTIME_DIR/lact-ui-testing/<session>` until you log out.

With `--sysfs`, use a LACT version that starts the embedded daemon when `_LACT_DRM_SYSFS_PATH` is set. Older ones connect to the real daemon if it runs.

waydriver reads only the first levels of the accessibility tree, and LACT nests its widgets deeper. `src/tree.rs` reads the rest.
