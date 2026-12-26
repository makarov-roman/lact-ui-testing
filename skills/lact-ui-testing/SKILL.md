---
name: lact-ui-testing
description: Drive the LACT GUI headlessly to check UI changes. Click through it, take screenshots, and replay GPUs that this machine doesn't have. Use after changing lact-gui, or when asked to look at, test or screenshot LACT.
---

`lact-ui-testing` keeps LACT open in a headless session. Run some steps, look at the result, then decide on the next ones.

```sh
cargo build -p lact
lact-ui-testing start --snapshot amd/rx7800xt 'page: Overclocking' 'screenshot: oc'
lact-ui-testing do <session> "click: //Label[@name='Extra Clocks']" 'screenshot: popover'
lact-ui-testing restart <session>   # after a rebuild
lact-ui-testing stop <session>
```

Run it from the LACT checkout. `lact-ui-testing steps` lists all steps, `lact-ui-testing start --help` the options. A session closes after 10 minutes without a command, raise that with `--idle-minutes`. Each session is isolated, so run as many in parallel as you need.

## Data source

- `--snapshot` replays `lact-daemon/src/tests/snapshots`. It can change values while LACT runs with the `stats` step. It can't apply settings. `nvidia/rtx4080` has no NVML data and opens an error dialog.
- `--sysfs` runs the real daemon code on a copy of `tests/snapshots`, without NVIDIA. Compare `<session dir>/sysfs` with the fixture to see what Apply wrote. The written files are no longer valid sysfs, so clocks disappear from the UI afterwards.
- `--live` changes the real GPU. Only use it when the user asks for it.

## Selectors

- XPath over the accessibility tree. Save it with `tree` and grep for names instead of reading the whole file.
- A selector has to match exactly one widget. Names repeat, e.g. `Default` is a profile and a reset button.
- Click by XPath, not by the `bbox` from the tree. GTK leaves out the padding, so those positions are off.
- Widgets below the window edge can't be hovered, and only controls like buttons can be clicked there. Start with a larger `--size`.

A failed step saves `failure.png`, `failure.xml` and `lact.log`, and the session stays open. Animations are off, so don't judge those here.
