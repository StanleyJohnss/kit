//! `kit probe --ax`: the accessibility tree Chromium builds for the page, or for the first
//! element a selector matches, read over CDP.

use std::collections::{HashMap, HashSet};

use anyhow::anyhow;
use chromiumoxide::cdp::browser_protocol::accessibility::{
    AxNode, AxPropertyName, AxValue, GetFullAxTreeParams,
};
use chromiumoxide::cdp::browser_protocol::dom::{BackendNodeId, DescribeNodeParams};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use serde::Serialize;

use crate::page::{Page, Stop};

/// The nodes a width prints; `--json` has all of them.
pub const SHOWN: usize = 200;

/// The characters of a name a line shows.
const NAME: usize = 80;

/// A node as printed: its depth in the printed tree, and its states as the line shows
/// them, such as `disabled` or `level=2`.
#[derive(PartialEq, Serialize)]
pub struct Node {
    role: String,
    name: String,
    depth: usize,
    states: Vec<String>,
}

/// The tree of the page, or with a `selector` that of its first match; None when nothing
/// matches. probe.js has checked that the selector parses.
pub async fn tree(page: &Page, selector: &str) -> Result<Option<Vec<Node>>, Stop> {
    let cdp = page.cdp()?;
    // The element and its DOM below it, open shadow roots and pseudo-elements included: the
    // element may have no node of its own in the tree, as a custom element or a div does not.
    let mut scope = None;
    if !selector.is_empty() {
        let expression = format!("document.querySelector({})", serde_json::json!(selector));
        let params = EvaluateParams::builder().expression(expression).build().map_err(failed)?;
        let Some(object) = cdp.execute(params).await?.result.result.object_id else {
            return Ok(None);
        };
        let params = DescribeNodeParams::builder().object_id(object).depth(-1).pierce(true);
        let element = cdp.execute(params.build()).await?.result.node;
        let mut ids = HashSet::new();
        let mut stack = vec![&element];
        while let Some(node) = stack.pop() {
            ids.insert(node.backend_node_id);
            let below = [&node.children, &node.shadow_roots, &node.pseudo_elements];
            stack.extend(below.into_iter().flatten().flatten());
        }
        scope = Some(ids);
    }
    let nodes = cdp.execute(GetFullAxTreeParams::default()).await?.result.nodes;
    let by_id: HashMap<&str, &AxNode> =
        nodes.iter().map(|node| (node.node_id.inner().as_str(), node)).collect();
    let mut tree = Vec::new();
    if let Some(root) = nodes.iter().find(|node| node.parent_id.is_none()) {
        let walk = Walk { by_id: &by_id, scope: scope.as_ref() };
        walk.node(root, 0, &Default::default(), &mut tree);
    }
    Ok(Some(tree))
}

fn failed(error: String) -> Stop {
    Stop::Failed(anyhow!(error))
}

/// The nodes by their id, and the DOM nodes whose tree prints, all of them when None.
struct Walk<'a> {
    by_id: &'a HashMap<&'a str, &'a AxNode>,
    scope: Option<&'a HashSet<BackendNodeId>>,
}

impl Walk<'_> {
    /// Adds `node` and what is below it. Nodes outside the scope, ignored nodes, nameless
    /// `generic` and `none` nodes, text boxes and a text that repeats the name or value of the
    /// node it shows under are left out, and their children move up.
    fn node(&self, node: &AxNode, depth: usize, parent: &[String; 2], tree: &mut Vec<Node>) {
        let line = |value: Option<&AxValue>| {
            let text = value.map(text).unwrap_or_default();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let role = line(node.role.as_ref());
        let name = line(node.name.as_ref());
        let outside = self
            .scope
            .is_some_and(|scope| !node.backend_dom_node_id.is_some_and(|id| scope.contains(&id)));
        let left_out = outside
            || node.ignored
            || role == "InlineTextBox"
            || (name.is_empty() && matches!(role.as_str(), "generic" | "none"))
            || (role == "StaticText" && parent.contains(&name));
        let own;
        let (depth, parent) = if left_out {
            (depth, parent)
        } else {
            own = [name.clone(), line(node.value.as_ref())];
            tree.push(Node { states: states(node), role, name, depth });
            (depth + 1, &own)
        };
        for child in node.child_ids.iter().flatten() {
            if let Some(child) = self.by_id.get(child.inner().as_str()) {
                self.node(child, depth, parent, tree);
            }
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
/// and `pressed` also when false or mixed, `invalid` with its kind, `level` and `value` with
/// theirs.
fn states(node: &AxNode) -> Vec<String> {
    let properties = node.properties.iter().flatten();
    let found: HashMap<&AxPropertyName, String> =
        properties.map(|property| (&property.name, text(&property.value))).collect();
    let mut states = Vec::new();
    for (property, label) in [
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
    let value = node.value.as_ref().map(text).unwrap_or_default();
    if !value.is_empty() {
        states.push(format!("value={value:?}"));
    }
    states
}

impl Node {
    /// The line after `ax: `, indented two spaces per level, with the name cut to 80
    /// characters.
    pub fn line(&self) -> String {
        let mut line = format!("{}{}", "  ".repeat(self.depth), self.role);
        if !self.name.is_empty() {
            let mut name: String = self.name.chars().take(NAME).collect();
            if name.len() < self.name.len() {
                name.pop();
                name.push('…');
            }
            line = format!("{line} {name:?}");
        }
        for state in &self.states {
            line = format!("{line} {state}");
        }
        line
    }
}
