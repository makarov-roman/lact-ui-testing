//! The tree of places in LACT that can be opened by their name.

use std::{collections::HashMap, fmt::Write, path::Path};

use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::{Source, step::Step};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlocksFile {
    lact_commit: Option<String>,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub name: String,
    /// The block that has to be open before the steps can run, otherwise it is the main window
    parent: Option<String>,
    #[serde(default)]
    description: String,
    /// The GPU that the block is checked with, by default the one of the parent
    source: Option<Source>,
    pub steps: Vec<Step>,
    /// Visible exactly when the block is open
    pub opens: String,
}

pub struct Blocks {
    lact_commit: String,
    blocks: Vec<Block>,
}

impl Blocks {
    /// The blocks in `extra` are added to the built-in ones, or replace those with the same name.
    pub fn load(extra: Option<&Path>) -> anyhow::Result<Self> {
        let BlocksFile {
            lact_commit,
            mut blocks,
        } = parse(include_str!("../blocks.yaml")).context("invalid built-in blocks")?;
        if let Some(path) = extra {
            let contents = std::fs::read_to_string(path)
                .with_context(|| format!("could not read {}", path.display()))?;
            let extra = parse(&contents).with_context(|| format!("invalid {}", path.display()))?;
            for block in extra.blocks {
                match blocks.iter_mut().find(|other| other.name == block.name) {
                    Some(other) => {
                        *other = Block {
                            source: block.source.or(other.source.take()),
                            ..block
                        }
                    }
                    None => blocks.push(block),
                }
            }
        }

        let blocks = Self {
            lact_commit: lact_commit.context("the built-in blocks have no lact_commit")?,
            blocks,
        };
        for block in &blocks.blocks {
            blocks.source(&block.name)?;
            ensure!(
                !block
                    .steps
                    .iter()
                    .any(|step| matches!(step, Step::Block(_) | Step::Enter(_))),
                "the block {} opens another one, make that its `parent` instead",
                block.name
            );
        }
        Ok(blocks)
    }

    /// The blocks that lead from the main window to this one, which is the last.
    pub fn path(&self, name: &str) -> anyhow::Result<Vec<&Block>> {
        let mut path: Vec<&Block> = Vec::new();
        let mut next = Some(name);
        while let Some(name) = next {
            let block = self
                .blocks
                .iter()
                .find(|block| block.name == name)
                .with_context(|| format!("no block {name}, see `lact-ui-testing blocks`"))?;
            if path.iter().any(|child| child.name == name) {
                bail!("the block {name} is its own parent");
            }
            path.push(block);
            next = block.parent.as_deref();
        }
        path.reverse();
        Ok(path)
    }

    pub fn source(&self, name: &str) -> anyhow::Result<&Source> {
        self.path(name)?
            .iter()
            .rev()
            .find_map(|block| block.source.as_ref())
            .with_context(|| format!("the block {name} and its parents have no source"))
    }

    /// All names, or those of the given blocks and everything below them.
    pub fn names(&self, below: &[String]) -> anyhow::Result<Vec<&str>> {
        for name in below {
            self.path(name)?;
        }
        let mut names = Vec::new();
        for block in &self.blocks {
            let path = self.path(&block.name)?;
            if below.is_empty() || path.iter().any(|parent| below.contains(&parent.name)) {
                names.push(block.name.as_str());
            }
        }
        Ok(names)
    }

    pub fn help(&self) -> anyhow::Result<String> {
        let mut children: HashMap<Option<&str>, Vec<&Block>> = HashMap::new();
        for block in &self.blocks {
            children
                .entry(block.parent.as_deref())
                .or_default()
                .push(block);
        }
        let mut help = format!("Checked with LACT {}\n\n", self.lact_commit);
        self.write_children(&mut help, &children, None, 0)?;
        Ok(help)
    }

    fn write_children(
        &self,
        help: &mut String,
        children: &HashMap<Option<&str>, Vec<&Block>>,
        parent: Option<&str>,
        depth: usize,
    ) -> anyhow::Result<()> {
        for block in children.get(&parent).into_iter().flatten() {
            let source = match self.source(&block.name)? {
                Source::Snapshot(name) => format!("--snapshot {name}"),
                Source::Daemon(name) => format!("--daemon {name}"),
                Source::Live => "--live".to_owned(),
            };
            let name = format!("{:indent$}{}", "", block.name, indent = depth * 2);
            writeln!(help, "{name:<28}{} ({source})", block.description)?;
            self.write_children(help, children, Some(&block.name), depth + 1)?;
        }
        Ok(())
    }
}

fn parse(yaml: &str) -> anyhow::Result<BlocksFile> {
    // Going through JSON, because YAML enums would need tags like `!click`
    let value: Value = serde_norway::from_str(yaml)?;
    Ok(serde_json::from_value(value)?)
}
