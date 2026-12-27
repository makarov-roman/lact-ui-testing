---
name: update-lact-blocks
description: Bring the blocks of lact-ui-testing up to date with the latest LACT master. Use when asked to update or add blocks, or when a block fails on an unmodified LACT.
---

The blocks are in `blocks.yaml` of the lact-ui-testing repo. This skill is in the same repo, under `skills/`, possibly behind a symlink. Update them for LACT master only, never for the branch that happens to be checked out.

1. In a LACT checkout, fetch master of `ilya-zlobintsev/LACT` and check it out into a temporary directory with `git worktree add --detach`. Don't touch the existing checkouts. Run `cargo build -p lact` there.
2. In the lact-ui-testing repo, run `cargo run -- check-blocks --checkout <worktree>`. It runs every block in its own session and prints the screenshots of those that passed.
3. Repair the ones that failed. `block` in the output is where it went wrong, which can be a parent. The `failure.xml` of the session has the new names. If master no longer has that part of the UI, remove the block.
4. Look for new dialogs, windows and popovers in `git diff <lact_commit>..<master> -- lact-gui`, where `lact_commit` is from `blocks.yaml`. Add them below the block they open from.
5. Run the check again and look at the screenshots. A block can pass and still show the wrong thing.
6. Set `lact_commit` to the commit you checked, update the list of block names in the `lact-ui-testing` skill, remove the worktree, and report what changed. Commit when asked. `cargo install --path .` makes the new blocks available, because they are compiled in.

## Writing blocks

- The steps lead from the `parent` to the block, or from the main window if there is none. They don't repeat what the parent does.
- `opens` must only match while the block is open, also on a GPU with other values. Steps are skipped if it matches already. A failed `gone` step in the check means that it matches too much.
- Use names instead of positions or widget nesting where you can. Names of buttons change with their value, e.g. a drop-down is called `Automatic` or `Curve`, so go through the label next to it.
- The `source` comes from the parent. Set another one if that GPU lacks the feature. Things that need the daemon to store something only work with `daemon`.
- Say in the description if it only works on some GPUs.
- The NVIDIA voltage curve editor and clock domains have no block, because no snapshot has the data for them.
