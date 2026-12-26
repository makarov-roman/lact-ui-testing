//! Reads the AT-SPI accessibility tree of LACT, evaluates `XPaths`, and triggers actions.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use sxd_document::parser;
use sxd_xpath::{Context as XPathContext, Factory, Value};
use tokio::{process::Child, task::JoinSet, time::sleep};
use zbus::{Address, Connection, OwnedObjectPath, OwnedVariant, connection::Builder};

const A11Y_TIMEOUT: Duration = Duration::from_secs(2);
const COORD_TYPE_WINDOW: u32 = 1;
const WALK_CONCURRENCY: usize = 8;
const MAX_DEPTH: usize = 64;

/// AT-SPI state bit indices (from at-spi2-core `AtspiStateType`) emitted as XML attributes.
const STATES: &[(u32, &str)] = &[
    (25, "showing"),
    (30, "visible"),
    (8, "enabled"),
    (24, "sensitive"),
    (12, "focused"),
    (11, "focusable"),
    (23, "selected"),
    (22, "selectable"),
    (4, "checked"),
    (41, "checkable"),
    (1, "active"),
    (7, "editable"),
    (9, "expandable"),
    (10, "expanded"),
    (5, "collapsed"),
    (20, "pressed"),
    (16, "modal"),
];

#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn center_x(self) -> i32 {
        self.x.saturating_add(self.width / 2)
    }

    pub fn center_y(self) -> i32 {
        self.y.saturating_add(self.height / 2)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(',');
        let rect = Self {
            x: parts.next()?.parse().ok()?,
            y: parts.next()?.parse().ok()?,
            width: parts.next()?.parse().ok()?,
            height: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(rect)
    }
}

pub struct Element {
    pub bus: String,
    pub path: String,
    pub role: String,
    pub name: Option<String>,
    pub showing: bool,
    pub sensitive: bool,
    pub bounds: Option<Rect>,
}

pub enum ActionOutcome {
    Performed,
    Refused,
    NotSupported,
}

pub struct Tree {
    conn: Connection,
    app_bus: String,
    app_path: String,
}

impl Tree {
    pub async fn connect(process: &mut Child, startup_timeout: Duration) -> anyhow::Result<Self> {
        let session = Connection::session()
            .await
            .context("could not connect to session D-Bus")?;
        let a11y_addr: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await
            .context("could not get AT-SPI bus address")?
            .body()
            .deserialize()?;
        let conn = Builder::address(Address::try_from(a11y_addr.as_str())?)
            .method_timeout(A11Y_TIMEOUT)
            .build()
            .await
            .context("could not connect to AT-SPI bus")?;

        let deadline = Instant::now() + startup_timeout;
        loop {
            if let Some(status) = process.try_wait()? {
                bail!("LACT quit with {status} before opening");
            }
            if let Ok(children) = get_children(
                &conn,
                "org.a11y.atspi.Registry",
                "/org/a11y/atspi/accessible/root",
            )
            .await
                && let Some((bus, path)) = children.into_iter().next()
            {
                return Ok(Self {
                    conn,
                    app_bus: bus,
                    app_path: path,
                });
            }
            ensure!(Instant::now() < deadline, "LACT did not appear on AT-SPI");
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Reading the tree of an application that has quit or is dumping core can fail or look empty.
    pub async fn is_running(&self) -> anyhow::Result<bool> {
        Ok(self
            .conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(self.app_bus.as_str(),),
            )
            .await?
            .body()
            .deserialize()?)
    }

    pub async fn read(&self) -> anyhow::Result<String> {
        // Verify the root responds so a crashed or core-dumping app never reads as an empty tree
        self.conn
            .call_method(
                Some(self.app_bus.as_str()),
                self.app_path.as_str(),
                Some("org.a11y.atspi.Accessible"),
                "GetRoleName",
                &(),
            )
            .await
            .context("LACT is not responding on AT-SPI")?;
        let nodes = fetch_subtree(&self.conn, &self.app_bus, &self.app_path).await;
        let mut output = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let root = (self.app_bus.clone(), self.app_path.clone());
        serialize_node(&nodes, &root, 0, &mut output);
        Ok(output)
    }

    pub async fn do_action(&self, bus: &str, path: &str) -> anyhow::Result<ActionOutcome> {
        match self
            .conn
            .call_method(
                Some(bus),
                path,
                Some("org.a11y.atspi.Action"),
                "DoAction",
                &(0i32,),
            )
            .await
        {
            Ok(reply) => Ok(if reply.body().deserialize::<bool>()? {
                ActionOutcome::Performed
            } else {
                ActionOutcome::Refused
            }),
            Err(zbus::Error::MethodError(name, _, _)) if !is_stale_error(name.as_str()) => {
                Ok(ActionOutcome::NotSupported)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub async fn select_child(&self, bus: &str, path: &str, index: i32) -> anyhow::Result<()> {
        let ok: bool = self
            .conn
            .call_method(
                Some(bus),
                path,
                Some("org.a11y.atspi.Selection"),
                "SelectChild",
                &(index,),
            )
            .await?
            .body()
            .deserialize()?;
        ensure!(ok, "select_child({index}) returned false on {bus}{path}");
        Ok(())
    }
}

pub fn query(xml: &str, xpath: &str) -> anyhow::Result<Vec<Element>> {
    let package = parser::parse(xml).context("could not parse accessibility tree")?;
    let compiled = Factory::new()
        .build(xpath)
        .with_context(|| format!("invalid XPath {xpath}"))?
        .with_context(|| format!("empty XPath {xpath}"))?;
    let Value::Nodeset(nodes) = compiled
        .evaluate(&XPathContext::new(), package.as_document().root())
        .with_context(|| format!("could not evaluate XPath {xpath}"))?
    else {
        bail!("XPath did not return nodes: {xpath}");
    };

    let mut matches = Vec::new();
    for node in nodes.document_order() {
        let Some(elem) = node.element() else {
            continue;
        };
        let Some((bus, path)) = elem
            .attribute_value("_ref")
            .and_then(|reference| reference.split_once('|'))
        else {
            continue;
        };
        matches.push(Element {
            bus: bus.to_owned(),
            path: path.to_owned(),
            role: elem.name().local_part().to_owned(),
            name: elem.attribute_value("name").map(str::to_owned),
            showing: elem.attribute_value("showing") == Some("true"),
            sensitive: elem.attribute_value("sensitive") == Some("true"),
            bounds: elem.attribute_value("bbox").and_then(Rect::parse),
        });
    }
    Ok(matches)
}

struct Node {
    bus: String,
    path: String,
    depth: usize,
    role: String,
    name: String,
    description: String,
    states: u64,
    attrs: HashMap<String, String>,
    bounds: Option<Rect>,
    children: Vec<(String, String)>,
}

async fn fetch_subtree(
    conn: &Connection,
    root_bus: &str,
    root_path: &str,
) -> HashMap<(String, String), Node> {
    let mut nodes = HashMap::new();
    let mut seen = HashSet::from([(root_bus.to_owned(), root_path.to_owned())]);
    let mut queue = VecDeque::from([(root_bus.to_owned(), root_path.to_owned(), 0usize)]);
    let mut workers = JoinSet::new();

    loop {
        while workers.len() < WALK_CONCURRENCY {
            let Some((bus, path, depth)) = queue.pop_front() else {
                break;
            };
            workers.spawn(fetch_node(conn.clone(), bus, path, depth));
        }
        let Some(result) = workers.join_next().await else {
            break;
        };
        let Ok(node) = result else {
            continue;
        };
        for child in &node.children {
            if seen.insert(child.clone()) {
                queue.push_back((child.0.clone(), child.1.clone(), node.depth + 1));
            }
        }
        nodes.insert((node.bus.clone(), node.path.clone()), node);
    }
    nodes
}

async fn fetch_node(conn: Connection, bus: String, path: String, depth: usize) -> Node {
    let role = async {
        conn.call_method(
            Some(bus.as_str()),
            path.as_str(),
            Some("org.a11y.atspi.Accessible"),
            "GetRoleName",
            &(),
        )
        .await
        .ok()
        .and_then(|reply| reply.body().deserialize::<String>().ok())
        .unwrap_or_else(|| "unknown".to_owned())
    };
    let name = async {
        get_string_prop(&conn, &bus, &path, "Name")
            .await
            .unwrap_or_default()
    };
    let description = async {
        get_string_prop(&conn, &bus, &path, "Description")
            .await
            .unwrap_or_default()
    };
    let states = async {
        conn.call_method(
            Some(bus.as_str()),
            path.as_str(),
            Some("org.a11y.atspi.Accessible"),
            "GetState",
            &(),
        )
        .await
        .ok()
        .and_then(|reply| reply.body().deserialize::<Vec<u32>>().ok())
        .map_or(0, |words| {
            u64::from(words.first().copied().unwrap_or(0))
                | (u64::from(words.get(1).copied().unwrap_or(0)) << 32)
        })
    };
    let attrs = async {
        conn.call_method(
            Some(bus.as_str()),
            path.as_str(),
            Some("org.a11y.atspi.Accessible"),
            "GetAttributes",
            &(),
        )
        .await
        .ok()
        .and_then(|reply| reply.body().deserialize::<HashMap<String, String>>().ok())
        .unwrap_or_default()
    };
    let bounds = async {
        conn.call_method(
            Some(bus.as_str()),
            path.as_str(),
            Some("org.a11y.atspi.Component"),
            "GetExtents",
            &(COORD_TYPE_WINDOW,),
        )
        .await
        .ok()
        .and_then(|reply| reply.body().deserialize::<(i32, i32, i32, i32)>().ok())
        .filter(|&(_, _, width, height)| width > 0 || height > 0)
        .map(|(x, y, width, height)| Rect {
            x,
            y,
            width,
            height,
        })
    };
    let children = async {
        if depth >= MAX_DEPTH {
            return Vec::new();
        }
        get_children(&conn, &bus, &path).await.unwrap_or_default()
    };

    let (role, name, description, states, attrs, bounds, children) =
        tokio::join!(role, name, description, states, attrs, bounds, children);
    Node {
        bus,
        path,
        depth,
        role,
        name,
        description,
        states,
        attrs,
        bounds,
        children,
    }
}

async fn get_string_prop(
    conn: &Connection,
    bus: &str,
    path: &str,
    prop: &str,
) -> zbus::Result<String> {
    let value: OwnedVariant = conn
        .call_method(
            Some(bus),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.atspi.Accessible", prop),
        )
        .await?
        .body()
        .deserialize()?;
    String::try_from(value)
}

async fn get_children(
    conn: &Connection,
    bus: &str,
    path: &str,
) -> zbus::Result<Vec<(String, String)>> {
    let raw: Vec<(String, OwnedObjectPath)> = conn
        .call_method(
            Some(bus),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetChildren",
            &(),
        )
        .await?
        .body()
        .deserialize()?;
    Ok(raw
        .into_iter()
        .filter(|(child_bus, _)| !child_bus.is_empty())
        .map(|(child_bus, child_path)| (child_bus, child_path.to_string()))
        .collect())
}

fn serialize_node(
    nodes: &HashMap<(String, String), Node>,
    key: &(String, String),
    depth: usize,
    output: &mut String,
) {
    let Some(node) = nodes.get(key) else {
        return;
    };
    let tag = role_to_tag(&node.role).unwrap_or_else(|| "Node".to_owned());
    let indent = "  ".repeat(depth);
    let _ = write!(output, "{indent}<{tag} role=\"{}\"", xml_escape(&node.role));
    if !node.name.is_empty() {
        let _ = write!(output, " name=\"{}\"", xml_escape(&node.name));
    }
    if !node.description.is_empty() {
        let _ = write!(output, " description=\"{}\"", xml_escape(&node.description));
    }
    for &(bit, attr) in STATES {
        if node.states & (1u64 << bit) != 0 {
            let _ = write!(output, " {attr}=\"true\"");
        }
    }
    if let Some(rect) = node.bounds {
        let _ = write!(
            output,
            " bbox=\"{},{},{},{}\"",
            rect.x, rect.y, rect.width, rect.height
        );
    }
    for (attr, value) in &node.attrs {
        if let Some(safe) = sanitize_attr(attr) {
            let _ = write!(output, " {safe}=\"{}\"", xml_escape(value));
        }
    }
    let _ = write!(
        output,
        " _ref=\"{}|{}\"",
        xml_escape(&node.bus),
        xml_escape(&node.path)
    );

    if depth >= MAX_DEPTH || node.children.is_empty() {
        output.push_str("/>\n");
        return;
    }
    output.push_str(">\n");
    for child in &node.children {
        serialize_node(nodes, child, depth + 1, output);
    }
    let _ = writeln!(output, "{indent}</{tag}>");
}

fn role_to_tag(role: &str) -> Option<String> {
    let mut out = String::with_capacity(role.len());
    for word in role.split_whitespace() {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            for ch in chars {
                out.extend(ch.to_lowercase());
            }
        }
    }
    let first = out.chars().next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && out
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    valid.then_some(out)
}

fn sanitize_attr(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut out: String = key
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if !out
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        || matches!(out.as_str(), "name" | "role" | "_ref")
    {
        out.insert(0, '_');
    }
    Some(out)
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            ch if (ch as u32) < 0x20 => {}
            ch => out.push(ch),
        }
    }
    out
}

fn is_stale_error(name: &str) -> bool {
    name.contains("UnknownObject")
        || name.contains("ServiceUnknown")
        || name.contains("NoReply")
        || name.contains("Disconnected")
}
