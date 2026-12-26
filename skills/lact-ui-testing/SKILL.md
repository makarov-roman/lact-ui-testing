---
name: lact-ui-testing
description: Drive the LACT GUI headlessly to check UI changes. Click through it, take screenshots, record videos, and replay GPUs that this machine doesn't have. Use after changing lact-gui, or when asked to look at, test, screenshot or record LACT.
---

`lact-ui-testing` keeps LACT open in a headless session. Run some steps, look at the result, then decide on the next ones.

```sh
cargo build -p lact
lact-ui-testing start --snapshot amd/rx7800xt 'page: Overclocking' 'screenshot: oc'
lact-ui-testing do <session> "click: //Label[@name='Extra Clocks']" 'screenshot: popover'
lact-ui-testing restart <session>   # after a rebuild; also resets stats, applied settings and profiles
lact-ui-testing stop <session>
```

Run it from the LACT checkout. `lact-ui-testing steps` lists all steps, `lact-ui-testing start --help` the options. A session closes after 10 minutes without a command, raise that with `--idle-minutes`. Each session is isolated, so run as many in parallel as you need.

## Blocks

Dialogs, popovers, windows and pages are blocks in a tree, e.g. `amd-overclocking` is below `preferences`. `lact-ui-testing blocks` prints it. Look there before you search for selectors.

```sh
lact-ui-testing start --snapshot amd/rx6900xt 'block: fan-curve' 'screenshot: curve'
```

- `block` works from any state. It relaunches LACT if anything was clicked before, and walks down from the main window. Changed `stats` are kept, but settings are not, and with `--daemon` that includes applied ones and profiles.
- `enter` continues from what is open and keeps everything. Use it to go one level deeper, or to test a dialog with settings you just changed.

If you add or move a part of the UI, describe it in your own file and pass it with `--blocks` at `start`. It is read again for every command, so you can edit it while the session is open. A block with an existing name replaces that one, and those below it keep working.

```yaml
blocks:
  - name: reset-config
    parent: preferences
    steps:
      - click: //ListItem[@name='Reset All Configuration']
    opens: //AlertDialog
```

`opens` has to be visible only while the block is open. `lact-ui-testing check-blocks --blocks my.yaml preferences` checks a block and everything below it. The built-in blocks are for LACT master, leave them alone.

## Recording

`record` films everything until the end of the command. Use it instead of several screenshots to check a sequence of steps, live values, or anything that flickers or jumps.

```sh
lact-ui-testing do <session> 'record: popover' "click: //Label[@name='Extra Clocks']" 'wait: 1000' 'key: Escape' 'wait: 500'
```

- `popover.overview-1.png` and so on show only the frames in which something changed, with the time and the step that was running. Look at these. Very faint changes, up to about 4 of 255 brightness levels, are left out.
- `popover.webm` is for the user, you can't watch it. To see one frame in full size, run `ffmpeg -y -ss <time> -i <video> -frames:v 1 <session dir>/frame.png`.
- Add a `wait` after the last step, otherwise the recording ends before the result is visible. Graphs change several times per second, so keep it short there.
- `block` has to come before `record`, `enter` works in both places.
- Animations are off unless you start with `--animations`.

## Data source

- `--snapshot` replays `lact-daemon/src/tests/snapshots`. Use it for most checks, it works with any build. It can't apply settings. `nvidia/rtx4080` has no NVML data and opens an error dialog.
- `--daemon` runs the real daemon on a copy of `tests/snapshots/<name>`. Use it to check Apply, profiles or changes in lact-daemon.
  - Snapshots with an `info.json` need `cargo build -p lact --features mock`. The others work with any build.
  - Applying settings opens a "Confirm Settings" dialog that reverts after 5 seconds unless confirmed: `click: //AlertDialog//Button[@name='Confirm']`, `gone: //AlertDialog`.
  - Compare `<session dir>/sysfs` with the snapshot to see what Apply wrote (creating a profile writes sysfs too). The written files are no longer valid sysfs, so clocks disappear from the UI afterwards.
  - NVIDIA snapshots need an `info.json`, always report the same stats, and can't apply settings.
  - A few values still come from this machine, e.g. the displays, processes and the kernel version.
- The `stats` step changes values while LACT runs, with both of them. Keys come from the `"stats"` section of the snapshot; `null` only removes optional fields.
- `--live` changes the real GPU. Only use it when the user asks for it.

## Selectors

- XPath over the accessibility tree. Save it with `tree` and grep for names instead of reading the whole file.
- A selector has to match exactly one widget. Names repeat (e.g. `Default` is a profile and a reset button); scope with `//Window[@name='...']` or a parent label like `//ListItem[.//Label[@name='Power Limit']]//SpinButton`.
- Dropdown items have unnamed `ListItem`s — match their label instead (e.g. `//Label[@name='Curve']`).
- `hover` needs a short `wait` (around `wait: 800`) before a tooltip appears in a screenshot.
- Click by XPath, not by the `bbox` from the tree. GTK leaves out the padding, so those positions are off. There is no `drag` step.
- Clicking and hovering scrolls to the widget first. Long lists only contain the visible rows, use their search box to reach the others.

A failed step saves `failure.png`, `failure.xml`, `lact.log` and, with `--daemon`, `daemon.log`, and the session stays open. If LACT crashed, the panic is in `lact.log`, and `restart` or `block` brings it back.
