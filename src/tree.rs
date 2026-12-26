//! Reads the accessibility tree of LACT as XML.

use std::pin::Pin;

use anyhow::Context;
use waydriver::{Session, atspi};
use zbus::{Connection, fdo::DBusProxy, names::BusName};

/// waydriver reads the children of the first 21 levels only, LACT nests its widgets deeper.
const INDENT_OF_LAST_LEVEL: &str = "\n                                          <";

pub fn connection(session: &Session) -> anyhow::Result<&Connection> {
    session
        .a11y_connection
        .as_ref()
        .context("the session has no accessibility connection")
}

/// Reading the tree of an application that has quit looks like an empty one.
pub async fn is_running(session: &Session) -> anyhow::Result<bool> {
    let name = BusName::try_from(session.app_bus_name.as_str())?;
    Ok(DBusProxy::new(connection(session)?)
        .await?
        .name_has_owner(name)
        .await?)
}

pub async fn read(session: &Session) -> anyhow::Result<String> {
    read_below(session, &session.app_bus_name, &session.app_path).await
}

fn read_below<'a>(
    session: &'a Session,
    bus: &'a str,
    path: &'a str,
) -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + 'a>> {
    Box::pin(async move {
        let tree = atspi::snapshot_tree(connection(session)?, bus, path).await?;

        let mut output = String::with_capacity(tree.len());
        let mut rest = tree.as_str();
        while let Some(start) = rest.find(INDENT_OF_LAST_LEVEL) {
            // Attributes have no unescaped angle brackets
            let (before, widget) = rest.split_at(start + INDENT_OF_LAST_LEVEL.len() - 1);
            let end = widget.find('>').context("unfinished tag")? + 1;
            output.push_str(before);
            let (tag, after) = widget.split_at(end);
            rest = after;

            let (bus, path) = tag
                .split_once("_ref=\"")
                .and_then(|(_, reference)| reference.split_once('"'))
                .and_then(|(reference, _)| reference.split_once('|'))
                .context("a widget has no reference")?;
            let subtree = read_below(session, bus, path).await?;
            let subtree = subtree
                .split_once("?>")
                .map_or(subtree.as_str(), |(_, tree)| tree)
                .trim();
            // It is empty if the widget is gone by now
            output.push_str(if subtree.is_empty() { tag } else { subtree });
        }
        output.push_str(rest);
        Ok(output)
    })
}
