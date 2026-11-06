//! `kit probe --ax`: the accessibility tree Chromium builds for the page, or for the first
//! element a selector matches, read over CDP.

use std::collections::{HashMap, HashSet};

use anyhow::anyhow;
use chromiumoxide::cdp::browser_protocol::accessibility::{
    AxNode, AxPropertyName, AxValue, GetFullAxTreeParams,
};
use chromiumoxide::cdp::browser_protocol::dom::{BackendNodeId, DescribeNodeParams};
use chromiumoxide::cdp::js_protocol::runtime::{EvaluateParams, RemoteObjectId};
use serde::Serialize;

use crate::output::{cut, usage};
use crate::page::{DEEP, Page, Stop};

/// The nodes a width prints; `--json` has all of them.
pub const SHOWN: usize = 200;

/// The characters of a name or a value a line shows, the `…` included.
const TEXT: usize = 80;

/// The levels of the tree kit follows below its root, so that a page nested without end
/// cannot exhaust the stack.
const LEVELS: usize = 256;

/// The DOM levels one `DOM.describeNode` reply holds. A level is up to four levels of JSON (a
/// node, its children, and a shadow root in its list), and chromiumoxide's serde_json reads
/// no more than 128.
const CHUNK: i64 = 20;

/// A node as printed: its depth in the printed tree, its states as the line shows them, such
/// as `disabled` or `level=2`, and its value, as a text field's.
#[derive(PartialEq, Serialize)]
pub struct Node {
    role: String,
    name: String,
    depth: usize,
    states: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

/// The nodes of a tree, and whether levels below `LEVELS` were left out.
#[derive(PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub cut: bool,
}

/// What `tree` finds: the tree, or for a selector that matches nothing the note of `deep()`
/// about a selector it could not search in shadow roots.
pub enum Found {
    Tree(Tree),
    Unmatched(Option<String>),
}

/// The tree of the page, or with a `selector` that of its first match, found as `--wait-for`
/// finds it: its descendant combinators cross open shadow roots.
pub async fn tree(page: &Page, selector: Option<&str>) -> Result<Found, Stop> {
    let cdp = page.cdp()?;
    let scope = match selector {
        None => None,
        Some(selector) => {
            let quoted = serde_json::json!(selector);
            let expression =
                format!("(() => {{\n{DEEP}\n  return deep({quoted})[0] ?? unsearched;\n}})()");
            let params =
                EvaluateParams::builder().expression(expression).build().map_err(failed)?;
            let reply = cdp.execute(params).await?.result;
            if let Some(exception) = reply.exception_details {
                let description = exception.exception.and_then(|exception| exception.description);
                let text = description.as_deref().and_then(|text| text.lines().next());
                let text = text.unwrap_or(&exception.text);
                if text.starts_with("SyntaxError") {
                    let invalid = format!("--ax-root {selector}: not a valid CSS selector");
                    return Err(Stop::Failed(usage(invalid)));
                }
                return Err(Stop::Failed(anyhow!("--ax-root {selector}: {text}")));
            }
            let Some(object) = reply.result.object_id else {
                let note = reply.result.value.and_then(|note| note.as_str().map(str::to_owned));
                return Ok(Found::Unmatched(note));
            };
            Some(subtree(cdp, object).await?)
        }
    };
    let mut nodes = cdp.execute(GetFullAxTreeParams::default()).await?.result.nodes;
    if let Some(scope) = &scope {
        nodes.retain(|node| node.backend_dom_node_id.is_some_and(|id| scope.contains(&id)));
    }
    let by_id: HashMap<&str, &AxNode> =
        nodes.iter().map(|node| (node.node_id.inner().as_str(), node)).collect();
    let mut tree = Tree { nodes: Vec::new(), cut: false };
    // The nodes whose parent is not among them, in the order Chromium lists them: the page's
    // root, or the tops of the element's part.
    let roots = nodes.iter().filter(|node| {
        !node.parent_id.as_ref().is_some_and(|parent| by_id.contains_key(parent.inner().as_str()))
    });
    for root in roots {
        walk(&by_id, root, 0, 0, &Default::default(), &mut tree);
    }
    Ok(Found::Tree(tree))
}

fn failed(error: String) -> Stop {
    Stop::Failed(anyhow!(error))
}

/// The DOM nodes of the element `object` and below it, open shadow roots and pseudo-elements
/// included. The element may have no node of its own in the accessibility tree, as a custom
/// element or a div does not, and `Accessibility.queryAXTree` then finds nothing, so the
/// element's part is the nodes of these DOM nodes. A node a reply leaves without its children
/// is described again.
async fn subtree(
    cdp: &crate::page::cdp::Tab,
    object: RemoteObjectId,
) -> Result<HashSet<BackendNodeId>, Stop> {
    let mut ids = HashSet::new();
    let mut pending = vec![DescribeNodeParams::builder().object_id(object)];
    while let Some(params) = pending.pop() {
        let params = params.depth(CHUNK).pierce(true).build();
        let top = cdp.execute(params).await?.result.node;
        let mut stack = vec![&top];
        while let Some(node) = stack.pop() {
            ids.insert(node.backend_node_id);
            if node.children.is_none() && node.child_node_count.unwrap_or(0) > 0 {
                pending.push(DescribeNodeParams::builder().backend_node_id(node.backend_node_id));
            }
            let below = [&node.children, &node.shadow_roots, &node.pseudo_elements];
            stack.extend(below.into_iter().flatten().flatten());
        }
    }
    Ok(ids)
}

/// Adds `node`, `level` levels below its root, and what is below it. Ignored nodes, nameless
/// `generic` and `none` nodes without a state, text boxes and a text that repeats the name or
/// value of the node it shows under are left out, and their children move up.
fn walk(
    by_id: &HashMap<&str, &AxNode>,
    node: &AxNode,
    level: usize,
    depth: usize,
    parent: &[String; 2],
    tree: &mut Tree,
) {
    if level >= LEVELS {
        tree.cut = true;
        return;
    }
    let fold = |value: Option<&AxValue>| {
        let text = value.map(text).unwrap_or_default();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let role = fold(node.role.as_ref());
    let name = fold(node.name.as_ref());
    let generic = name.is_empty() && matches!(role.as_str(), "generic" | "none");
    let states = states(node, generic);
    let left_out = node.ignored
        || role == "InlineTextBox"
        || (generic && states.is_empty())
        || (role == "StaticText" && parent.contains(&name));
    let own;
    let (depth, parent) = if left_out {
        (depth, parent)
    } else {
        // The value as the page has it, unless it is only whitespace.
        let value = node.value.as_ref().map(text).filter(|value| !value.trim().is_empty());
        own = [name.clone(), fold(node.value.as_ref())];
        tree.nodes.push(Node { role, name, depth, states, value });
        (depth + 1, &own)
    };
    for child in node.child_ids.iter().flatten() {
        if let Some(child) = by_id.get(child.inner().as_str()) {
            walk(by_id, child, level + 1, depth, parent, tree);
        }
    }
}

/// A value as text: a string as it is, a boolean or a number as JSON writes it.
fn text(value: &AxValue) -> String {
    match &value.value {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// The states the line shows, in a fixed order: a true one by its name, `expanded`, `checked`
/// and `pressed` also when false or mixed, `invalid` with its kind and `level` with its number.
/// A nameless `generic` node shows only the states that keep it in the tree, `focusable`
/// among them.
fn states(node: &AxNode, generic: bool) -> Vec<String> {
    let properties = node.properties.iter().flatten();
    let found: HashMap<&AxPropertyName, String> =
        properties.map(|property| (&property.name, text(&property.value))).collect();
    let mut states = Vec::new();
    for (property, label) in [
        (AxPropertyName::Focusable, "focusable"),
        (AxPropertyName::Focused, "focused"),
        (AxPropertyName::Disabled, "disabled"),
        (AxPropertyName::Expanded, "expanded"),
        (AxPropertyName::Checked, "checked"),
        (AxPropertyName::Selected, "selected"),
        (AxPropertyName::Pressed, "pressed"),
        (AxPropertyName::Required, "required"),
        (AxPropertyName::Invalid, "invalid"),
        (AxPropertyName::Level, "level"),
    ] {
        let kept = matches!(
            property,
            AxPropertyName::Focusable
                | AxPropertyName::Focused
                | AxPropertyName::Disabled
                | AxPropertyName::Expanded
                | AxPropertyName::Checked
                | AxPropertyName::Pressed
        );
        // Only a generic node says it is focusable: the roles that take focus say it already.
        if (property == AxPropertyName::Focusable && !generic) || (generic && !kept) {
            continue;
        }
        let Some(value) = found.get(&property) else { continue };
        let always = matches!(
            property,
            AxPropertyName::Expanded | AxPropertyName::Checked | AxPropertyName::Pressed
        );
        match value.as_str() {
            "" => {}
            "true" => states.push(label.to_owned()),
            "false" if !always => {}
            _ => states.push(format!("{label}={value}")),
        }
    }
    states
}

impl Node {
    /// The line after `ax: `, indented two spaces per level, with the name and the value on one
    /// line and cut to 80 characters.
    pub fn line(&self) -> String {
        let mut line = format!("{}{}", "  ".repeat(self.depth), self.role);
        if !self.name.is_empty() {
            line = format!("{line} {:?}", shorten(&self.name));
        }
        for state in &self.states {
            line = format!("{line} {state}");
        }
        if let Some(value) = &self.value {
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            line = format!("{line} value={:?}", shorten(&value));
        }
        line
    }
}

/// `text` cut to `TEXT` characters, the `…` included.
fn shorten(text: &str) -> String {
    if text.chars().count() > TEXT { cut(text, TEXT - 1) } else { text.to_owned() }
}
