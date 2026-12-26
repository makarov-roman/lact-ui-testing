# Waydriver LACT tools

This repository runs repeatable, Playwright-like UI scenarios against a chosen
[LACT](https://github.com/ilya-zlobintsev/LACT) checkout. Named scenarios use
Waydriver's typed Rust API and emit a compact JSON result plus screenshots and
accessibility trees. Waydriver MCP remains the better interface for an agent
that needs to explore a live session one action at a time.

## Safety

Fixture mode is the default. It sets `_LACT_DRM_SYSFS_PATH` to a read-only AMD
sysfs snapshot. LACT starts an embedded daemon when this variable is set,
bypassing the host daemon even when its socket exists. The host service and
socket can stay running.

This requires a LACT version that selects the embedded daemon when
`_LACT_DRM_SYSFS_PATH` is set. Older versions may connect to the host daemon;
stop its service and socket before testing those versions with fixtures.

Use `--allow-live-daemon` for hardware integration; that flag disables the
fixture and allows LACT to connect to the host daemon.

## Build

Waydriver needs Mutter, PipeWire, GStreamer, D-Bus, and AT-SPI runtime
dependencies. On the development machine used for this repository they are
installed system-wide:

```bash
cargo build
```

The CLI depends on the released Waydriver `0.3.10` crates, pinned in
`Cargo.toml` and `Cargo.lock`.

## Run

Pass the checkout explicitly. The binary defaults to
`<checkout>/target/debug/lact`.

```bash
cargo run -- run smoke \
  --lact-checkout /home/roman/RustroverProjects/LACT
```

The CLI writes only its result JSON to stdout, so an agent can filter it before
placing it in model context:

```bash
cargo run --quiet -- run smoke \
  --lact-checkout /home/roman/RustroverProjects/LACT \
  --compact |
  jq '{status, lact_revision, assertions, artifacts, error}'
```

Available scenarios:

- `smoke`: starts LACT, handles the optional version dialog, and captures the
  initial UI.
- `plot-colors`: selects Light, Dark, then Light through LACT Preferences and
  captures Historical Data each time.
- `power-page`: opens the experimental Power page through the real sidebar and
  captures it.
- `thermals-page`: opens Thermals and selects each fan control page (Curve,
  Static, Automatic) through the switcher, capturing each one. Pair it with a
  fixture that has a fan but no PMFW, such as `tests/snapshots/amd/rx580`, to
  cover the case where the automatic page has no settings to show.

Every scenario is one process and one Waydriver session. For ad-hoc, stateful
inspection use Waydriver MCP directly and prefer `query(xpath)` over returning
the entire accessibility tree.

## Targets and experiments

Target manifests describe what a checkout is expected to provide. They do not
contain machine-specific checkout paths.

```bash
cargo run -- list-targets
```

Stable targets live in `targets/`. Branch-only work lives in `experiments/` and
pins the exact LACT commit plus its upstream PR. For example:

```bash
cargo run -- run power-page \
  --target pr-1048-power-page \
  --lact-checkout /path/to/LACT-power-page-worktree
```

A scenario whose required capability is not declared by the selected target is
reported as `skipped`. If an experimental target declares a capability but the
running UI does not expose it, the scenario fails. This distinguishes “feature
not present on this target” from “wrong or stale binary was tested.”

When an experiment merges:

1. Move its scenario target from `experiments/` to `targets/`.
2. Change its status to `stable`.
3. Remove the PR-specific revision pin if the target should follow master.
4. Keep the scenario as regression coverage.

## Reports

Each launched run gets a unique directory under `/tmp/waydriver-lact` by
default. `summary.json` records:

- actual and expected LACT revisions;
- target capabilities and runtime page discovery;
- fixture or explicit live-daemon mode;
- assertions, errors, screenshots, and tree artifacts;
- the pinned Waydriver version.

Use `--report-dir` to choose another artifact root and `--record-video` to add a
WebM recording.
