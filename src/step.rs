use std::fmt::{self, Write};

use anyhow::{Context, bail};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::Value;

macro_rules! steps {
    ($(
        #[doc = $doc:literal]
        $variant:ident($(#[$meta:meta])* $ty:ty),
    )*) => {
        /// The doc comments are printed by `lact-ui-testing steps`.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum Step {
            $(
                #[doc = $doc]
                $variant($(#[$meta])* $ty),
            )*
        }

        pub fn help() -> String {
            let mut help = String::new();
            $(
                let name = stringify!($variant).to_lowercase();
                writeln!(help, "{name:<12}{}", $doc.trim()).expect("writing to a string cannot fail");
            )*
            help
        }
    };
}

steps! {
    /// Open a sidebar page: `page: Overclocking`
    Page(String),
    /// Open a place from `lact-ui-testing blocks`, starting with a fresh UI: `block: fan-curve`
    Block(String),
    /// Like `block`, but continue from what is open and keep unapplied changes: `enter: fan-curve`
    Enter(String),
    /// Click a widget or a point: `click: //Button[@name='Default']`, `click: [530, 217]`
    Click(Target),
    /// Right-click a widget or a point: `rclick: [530, 217]`
    Rclick(Target),
    /// Drag between two visible widgets or points: `drag: [[530, 217], [530, 300]]`
    Drag([Target; 2]),
    /// Move the pointer, e.g. to show a tooltip: `hover: //Label[@name='Throttling']`
    Hover(Target),
    /// Press a key or a chord: `key: Escape`, `key: Ctrl+comma`
    Key(#[serde(deserialize_with = "text")] String),
    /// Type into the focused widget: `type: Gaming`
    Type(#[serde(deserialize_with = "text")] String),
    /// Wait until exactly one matching widget is visible: `expect: //Label[@name='SOCCLK']`
    Expect(String),
    /// Wait until nothing matching is visible: `gone: //Dialog`
    Gone(String),
    /// Sleep for some milliseconds: `wait: 500`
    Wait(u64),
    /// Change the reported stats, `null` removes a value, not with `--live`: `stats: {busy_percent: 97}`
    Stats(Value),
    /// Save a PNG of the window: `screenshot: popover`
    Screenshot(String),
    /// Record a video until the end of the command: `record: popover`
    Record(String),
    /// Save the accessibility tree as XML, to find selectors: `tree: popover`
    Tree(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Target {
    Point([f64; 2]),
    XPath(String),
}

impl fmt::Display for Step {
    /// The same way as it is written, e.g. `page: Overclocking`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let step = serde_json::to_value(self).map_err(|_| fmt::Error)?;
        for (name, value) in step.as_object().into_iter().flatten() {
            match value {
                Value::String(text) => write!(f, "{name}: {text}")?,
                value => write!(f, "{name}: {value}")?,
            }
        }
        Ok(())
    }
}

/// YAML reads `type: 2400` as a number. Others than integers may not look the same afterwards.
fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::String(text) => Ok(text),
        Value::Number(number) if !number.is_f64() => Ok(number.to_string()),
        value => Err(D::Error::custom(format!("put quotes around {value}"))),
    }
}

/// Parses YAML documents that contain either one step or a list of them.
pub fn parse(sources: &[String]) -> anyhow::Result<Vec<Step>> {
    let mut steps = Vec::new();
    for source in sources {
        let value: Value = serde_norway::from_str(source)
            .with_context(|| format!("invalid YAML (quote values that contain `: `): {source}"))?;
        let values = match value {
            Value::Array(values) => values,
            value @ Value::Object(_) => vec![value],
            _ => bail!("expected a step like `page: Overclocking`, got: {source}"),
        };
        for value in values {
            let text = value.to_string();
            steps.push(
                serde_json::from_value(value).with_context(|| format!("invalid step {text}"))?,
            );
        }
    }
    Ok(steps)
}
