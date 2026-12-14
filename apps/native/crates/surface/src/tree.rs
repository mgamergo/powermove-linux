use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub type Id = u64;
pub type Props = Map<String, Value>;
pub const PRIMITIVES: &[&str] = &[
    "div",
    "text",
    "img",
    "input",
    "textarea",
    "button",
    "scroll",
    "virtual-list",
    "anchored",
    "path",
    "canvas",
    "frame",
    "markdown",
    "code",
    "Glass",
    "material",
    "webview",
];
const MAX_ID: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listener {
    #[serde(default)]
    pub capture: bool,
    #[serde(default)]
    pub bubble: bool,
    #[serde(default)]
    pub prevent_default: bool,
    /// Empty means all keys/events; otherwise cancel only these exact key names.
    #[serde(default)]
    pub keys: Vec<String>,
}
pub type Listeners = BTreeMap<String, Listener>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Op {
    Create {
        id: Id,
        r#type: String,
    },
    InsertBefore {
        parent: Id,
        id: Id,
        before: Option<Id>,
    },
    Remove {
        id: Id,
    },
    SetProps {
        id: Id,
        patch: Props,
    },
    SetText {
        id: Id,
        text: String,
    },
    SetListeners {
        id: Id,
        flags: Listeners,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Commit {
    pub base_revision: u64,
    pub ops: Vec<Op>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InputState {
    pub observed: String,
    pub displayed: String,
    pub selection: (usize, usize),
    pub composing: bool,
    #[serde(default)]
    pub composition: Option<(usize, usize)>,
    pub writes: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: Id,
    pub r#type: String,
    pub parent: Option<Id>,
    pub children: Vec<Id>,
    pub props: Props,
    pub text: String,
    pub listeners: Listeners,
    pub input: Option<InputState>,
}
impl Node {
    fn new(id: Id, kind: String) -> Self {
        let input = matches!(kind.as_str(), "input" | "textarea").then(InputState::default);
        Self {
            id,
            r#type: kind,
            parent: None,
            children: vec![],
            props: Props::new(),
            text: String::new(),
            listeners: Listeners::new(),
            input,
        }
    }
    fn check_range(&self) -> Result<(), &'static str> {
        if self.r#type == "virtual-list"
            && let Some((_, end)) = self.props.get("range").and_then(crate::schema::range)
            && let Some(count) = self.props.get("count").and_then(Value::as_u64)
            && end > count
        {
            return Err("virtual range exceeds count");
        }
        Ok(())
    }
}

#[derive(Default)]
struct Edits {
    touched: BTreeSet<Id>,
    moved: BTreeSet<Id>,
    structure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub id: Id,
    pub prop: String,
    pub code: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub op: Option<usize>,
    pub reason: String,
}
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.op, self.reason)
    }
}
impl std::error::Error for Rejected {}
#[derive(Clone, Debug)]
pub struct Limits {
    pub nodes: usize,
    pub ops: usize,
    pub depth: usize,
    pub bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            nodes: 100_001,
            ops: 600_000,
            depth: 256,
            bytes: 16 * 1024 * 1024,
        }
    }
}
#[derive(Clone, Debug)]
pub struct Surface {
    revision: u64,
    // A publication shares the two indexes. A staged edit copies the indexes
    // on first write, and only detaches the nodes it actually mutates.
    nodes: Arc<BTreeMap<Id, Arc<Node>>>,
    depth: usize,
    // Acknowledged IDs are never recycled: queued events cannot alias a new element (N7).
    high_id: Id,
    /// The revision that last changed each node's props, text, listeners,
    /// children or place. An event planned earlier may still land on an
    /// element whose subtree has not changed since.
    changed: Arc<BTreeMap<Id, u64>>,
    /// Whether the last commit changed any node: a commit can set what is
    /// already there (a re-render that came out the same).
    last_changed: bool,
    pub limits: Limits,
    pub allow_webview: bool,
    styles: Arc<crate::style::StyleSheet>,
}
impl Default for Surface {
    fn default() -> Self {
        Self {
            revision: 0,
            nodes: Arc::new(BTreeMap::from([(0, Arc::new(Node::new(0, "root".into())))])),
            depth: 0,
            high_id: 0,
            changed: Arc::default(),
            last_changed: false,
            limits: Limits::default(),
            allow_webview: false,
            styles: Arc::default(),
        }
    }
}
impl Surface {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Whether the last commit applied changed any node.
    pub fn last_commit_changed(&self) -> bool {
        self.last_changed
    }
    pub fn nodes(&self) -> &BTreeMap<Id, Arc<Node>> {
        &self.nodes
    }
    pub fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.get(&id).map(Arc::as_ref)
    }
    pub fn apply_json(&mut self, wire: &str) -> Result<Vec<Diagnostic>, Rejected> {
        if wire.len() > self.limits.bytes {
            return Err(reject(None, "commit byte limit"));
        }
        let commit = serde_json::from_str(wire)
            .map_err(|e| reject(None, &format!("invalid commit: {e}")))?;
        self.apply(commit)
    }
    /// Worker-side validation. Publish only the accepted immutable tree to the UI thread.
    pub fn apply(&mut self, commit: Commit) -> Result<Vec<Diagnostic>, Rejected> {
        if commit.base_revision != self.revision {
            return Err(reject(None, "stale revision"));
        }
        if commit.ops.len() > self.limits.ops {
            return Err(reject(None, "commit operation limit"));
        }
        if !commit_fits_bytes(&commit, self.limits.bytes) {
            return Err(reject(None, "commit byte limit"));
        }
        let mut next = self.clone();
        let mut diagnostics = vec![];
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| reject(None, "revision exhausted"))?;
        let mut edits = Edits::default();
        for (index, op) in commit.ops.into_iter().enumerate() {
            next.apply_op(op, &mut diagnostics, &mut edits)
                .map_err(|reason| reject(Some(index), &reason))?;
        }
        if edits.structure {
            next.depth = next.validate().map_err(|reason| reject(None, &reason))?;
        } else if next.depth > next.limits.depth {
            // A host may tighten its limit between commits.
            return Err(reject(None, "depth limit"));
        }

        // Compare each touched node once, after the entire transaction. A
        // round trip to the old value must not invalidate an in-flight event.
        let mut changed = false;
        for id in edits.touched {
            let old = self.node(id);
            let new = next.nodes.get(&id).map(Arc::as_ref);
            if !edits.structure
                && let Some(node) = new
            {
                node.check_range().map_err(|reason| reject(None, reason))?;
            }
            if old == new {
                continue;
            }
            changed = true;
            let Some(node) = new else { continue };
            let revisions = Arc::make_mut(&mut next.changed);
            revisions.insert(id, revision);
            // An explicit move within a parent can change the target's place
            // without changing its own fields. Compare sibling lists once per
            // parent rather than finding every moved ID in both lists.
            if !edits.moved.is_empty()
                && let Some(old) = old
            {
                for (index, child) in node.children.iter().enumerate() {
                    if old.children.get(index) != Some(child) && edits.moved.contains(child) {
                        revisions.insert(*child, revision);
                    }
                }
            }
        }
        // An empty first commit replaces whatever an earlier realm displayed.
        next.last_changed = changed || self.revision == 0;
        next.revision = revision;
        *self = next;
        Ok(diagnostics)
    }
    /// True when `id` exists and nothing in its subtree changed after `revision`.
    pub fn unchanged_since(&self, id: Id, revision: u64) -> bool {
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let Some(node) = self.nodes.get(&id) else {
                return false;
            };
            if self.changed.get(&id).is_some_and(|at| *at > revision) {
                return false;
            }
            pending.extend(&node.children);
        }
        true
    }
    fn apply_op(
        &mut self,
        op: Op,
        diagnostics: &mut Vec<Diagnostic>,
        edits: &mut Edits,
    ) -> Result<(), String> {
        match op {
            Op::Create { id, r#type } => {
                if id <= self.high_id || id > MAX_ID {
                    return Err("id must be a fresh increasing safe integer".into());
                }
                if !PRIMITIVES.contains(&r#type.as_str()) {
                    return Err("unknown primitive".into());
                }
                if r#type == "webview" && !self.allow_webview {
                    return Err("webview requires host opt-in".into());
                }
                if self.nodes.len() >= self.limits.nodes {
                    return Err("node limit".into());
                }
                edits.structure = true;
                edits.touched.insert(id);
                self.high_id = id;
                Arc::make_mut(&mut self.nodes).insert(id, Arc::new(Node::new(id, r#type)));
            }
            Op::InsertBefore { parent, id, before } => {
                if id == 0 || id == parent {
                    return Err("invalid root/self insertion".into());
                }
                // Even a self-anchor can finish at a new index if a later
                // operation in this commit moves a sibling across it.
                let previous = self.require(id)?.parent;
                if previous.is_some() {
                    edits.moved.insert(id);
                }
                if matches!(
                    self.require(parent)?.r#type.as_str(),
                    "input" | "textarea" | "img" | "path" | "canvas" | "frame" | "webview"
                ) {
                    return Err("leaf cannot contain children".into());
                }
                if before == Some(id) && previous == Some(parent) {
                    return Ok(());
                }
                if let Some(before) = before
                    && self.require(before)?.parent != Some(parent)
                {
                    return Err("before is not a child of parent".into());
                }
                let mut ancestor = Some(parent);
                while let Some(a) = ancestor {
                    if a == id {
                        return Err("cycle".into());
                    }
                    ancestor = self.nodes[&a].parent;
                }
                self.detach(id, edits)?;
                edits.touched.insert(parent);
                let children = &mut self.node_mut(parent)?.children;
                let at = before.map_or(children.len(), |b| {
                    children.iter().position(|c| *c == b).unwrap()
                });
                children.insert(at, id);
                self.node_mut(id)?.parent = Some(parent);
            }
            Op::Remove { id } => {
                if id == 0 {
                    return Err("cannot remove root".into());
                }
                self.detach(id, edits)?;
                let mut pending = vec![id];
                let nodes = Arc::make_mut(&mut self.nodes);
                let changed = Arc::make_mut(&mut self.changed);
                while let Some(id) = pending.pop() {
                    let removed = nodes.remove(&id).unwrap();
                    changed.remove(&id);
                    pending.extend(&removed.children);
                }
            }
            Op::SetText { id, text } => {
                let node = self.require(id)?;
                if !node.children.is_empty() {
                    return Err("setText cannot erase children; remove explicitly".into());
                }
                if node.text != text {
                    edits.touched.insert(id);
                    self.node_mut(id)?.text = text;
                }
            }
            Op::SetListeners { id, flags } => {
                if flags.keys().any(|k| k.is_empty() || k.len() > 64) {
                    return Err("invalid event name".into());
                }
                if self.require(id)?.listeners != flags {
                    edits.touched.insert(id);
                    self.node_mut(id)?.listeners = flags;
                }
            }
            Op::SetProps { id, patch } => {
                if let Some(rules) = patch.get("styleRules") {
                    if id != 0 {
                        return Err("styleRules must be installed on root".into());
                    }
                    let rules = if rules.is_null() {
                        vec![]
                    } else {
                        serde_json::from_value(rules.clone())
                            .map_err(|e| format!("invalid styleRules: {e}"))?
                    };
                    let mut sheet = crate::style::StyleSheet::default();
                    sheet.replace(rules)?;
                    self.styles = Arc::new(sheet);
                }
                // Only a value write can reset native input state. Unknown
                // props must still report diagnostics even if repeated.
                let old = self.require(id)?;
                if patch.iter().all(|(key, value)| {
                    key != "value" && old.props.get(key) == Some(value) && known_prop(key)
                }) {
                    return Ok(());
                }
                edits.touched.insert(id);
                let node = self.node_mut(id)?;
                for (key, value) in patch {
                    if !known_prop(&key) {
                        diagnostics.push(Diagnostic {
                            id,
                            prop: key.clone(),
                            code: "unknownProp".into(),
                        });
                    }
                    crate::schema::validate(&node.r#type, &key, &value)?;
                    validate_prop(&key, &value)?;
                    if key == "value"
                        && !value.is_null()
                        && let Some(input) = &mut node.input
                    {
                        let desired = match &value {
                            Value::String(text) => text.clone(),
                            Value::Number(number)
                                if matches!(
                                    node.props.get("control").and_then(Value::as_str),
                                    Some("number" | "slider" | "angle")
                                ) =>
                            {
                                number.to_string()
                            }
                            _ => {
                                return Err(
                                    "input value must be string (or numeric control number)".into(),
                                );
                            }
                        };
                        if desired != input.observed {
                            input.displayed = desired.clone();
                            input.observed = desired.clone();
                            // Native selection uses UTF-16 offsets, like Cocoa/JS strings.
                            let len = desired.encode_utf16().count();
                            input.selection =
                                (input.selection.0.min(len), input.selection.1.min(len));
                            input.composing = false;
                            input.composition = None;
                            input.writes += 1;
                        }
                    }
                    if value.is_null() {
                        node.props.remove(&key);
                    } else {
                        node.props.insert(key, value);
                    }
                }
            }
        }
        Ok(())
    }
    fn require(&self, id: Id) -> Result<&Node, String> {
        self.node(id).ok_or_else(|| format!("missing element {id}"))
    }
    fn node_mut(&mut self, id: Id) -> Result<&mut Node, String> {
        Arc::make_mut(&mut self.nodes)
            .get_mut(&id)
            .map(Arc::make_mut)
            .ok_or_else(|| format!("missing element {id}"))
    }
    fn detach(&mut self, id: Id, edits: &mut Edits) -> Result<(), String> {
        edits.structure = true;
        edits.touched.insert(id);
        if let Some(parent) = self.require(id)?.parent {
            edits.touched.insert(parent);
            let children = &mut self.node_mut(parent)?.children;
            let index = children.iter().position(|&child| child == id).unwrap();
            children.remove(index);
            self.node_mut(id)?.parent = None;
        }
        Ok(())
    }
    fn validate(&self) -> Result<usize, String> {
        let mut max_depth = 0;
        let mut seen = BTreeSet::new();
        let mut stack = vec![(0, 0)];
        while let Some((id, depth)) = stack.pop() {
            max_depth = max_depth.max(depth);
            if depth > self.limits.depth {
                return Err("depth limit".into());
            }
            if !seen.insert(id) {
                return Err("cycle/duplicate child".into());
            }
            for child in &self.nodes[&id].children {
                if self.nodes[child].parent != Some(id) {
                    return Err("inconsistent parent".into());
                }
                stack.push((*child, depth + 1));
            }
        }
        for node in self.nodes.values() {
            node.check_range()?;
        }
        if seen.len() != self.nodes.len() {
            return Err("unattached element".into());
        }
        Ok(max_depth)
    }
    pub fn computed_style(&self, id: Id) -> Option<Props> {
        self.node(id).map(|node| self.styles.resolve(node))
    }
    pub fn observe_input(
        &mut self,
        id: Id,
        value: String,
        selection: (usize, usize),
        composing: bool,
    ) -> Result<(), String> {
        self.observe_input_composition(id, value, selection, composing, None)
    }
    pub fn observe_input_composition(
        &mut self,
        id: Id,
        value: String,
        selection: (usize, usize),
        composing: bool,
        composition: Option<(usize, usize)>,
    ) -> Result<(), String> {
        let input = self.node_mut(id)?.input.as_mut().ok_or("not an input")?;
        let len = value.encode_utf16().count();
        if selection.0 > selection.1 || selection.1 > len {
            return Err("invalid UTF-16 selection".into());
        }
        if composition.is_some_and(|(a, b)| !composing || a > b || b > len) {
            return Err("invalid UTF-16 composition".into());
        }
        input.composition = composition;
        input.observed = value.clone();
        input.displayed = value;
        input.selection = selection;
        input.composing = composing;
        Ok(())
    }
}
fn reject(op: Option<usize>, reason: &str) -> Rejected {
    Rejected {
        op,
        reason: reason.into(),
    }
}
fn known_prop(key: &str) -> bool {
    matches!(
        key,
        "id" | "class"
            | "role"
            | "attr"
            | "state"
            | "style"
            | "value"
            | "checked"
            | "disabled"
            | "label"
            | "labelledBy"
            | "tabIndex"
            | "focusScope"
            | "binding"
            | "src"
            | "alt"
            | "title"
            | "min"
            | "max"
            | "step"
            | "precision"
            | "unit"
            | "mixed"
            | "control"
            | "options"
            | "selected"
            | "open"
            | "anchor"
            | "placement"
            | "count"
            | "range"
            | "itemSize"
            | "d"
            | "surface"
            | "language"
            | "material"
            | "preventDefault"
            | "focusRequest"
            | "styleRules"
            | "speed"
            | "metadata"
            | "resource"
            | "time"
            | "source"
            | "points"
    ) || key.starts_with("aria-")
        || key.starts_with("data-")
}
fn validate_prop(key: &str, value: &Value) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    let valid = match key {
        "id" | "class" | "role" | "label" | "labelledBy" | "src" | "alt" | "title" | "control"
        | "unit" | "language" | "material" | "d" | "focusRequest" => value.is_string(),
        "checked" | "disabled" | "mixed" | "open" | "focusScope" => value.is_boolean(),
        "attr" | "state" | "style" | "preventDefault" => value.is_object(),
        "tabIndex" | "min" | "max" | "step" | "precision" | "count" | "itemSize" => {
            value.is_number()
        }
        "binding" => value.is_string(),
        _ => true,
    };
    if !valid {
        return Err(format!("invalid {key}"));
    }
    if key == "style" {
        crate::style::validate_style(value.as_object().unwrap())?;
    }
    Ok(())
}

/// Checks `commit`'s serialized JSON byte length against `limit` without
/// allocating a temporary byte buffer.
fn commit_fits_bytes(commit: &Commit, limit: usize) -> bool {
    struct Counter {
        written: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written = self.written.saturating_add(buf.len());
            if self.written > self.limit {
                return Err(std::io::Error::other("limit"));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { written: 0, limit };
    serde_json::to_writer(&mut counter, commit).is_ok()
}
