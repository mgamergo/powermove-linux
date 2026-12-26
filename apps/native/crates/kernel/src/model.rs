//! Read-only helpers over the canonical project tree (`pm_model::Node`).
//!
//! Everything here addresses layers by **id**, never by index; an index is
//! resolved only at the moment a command builds its operations, inside the
//! transaction's scratch document (docs/gpui/engine-boundary.md, section 5.2:
//! "reorder invalidates indices").
//!
//! The canonical form (see `pm_model::canonical`) keeps the open composition
//! in `comps/<compId>`; a project with no `compId` keeps its layers at the
//! top level and is handled as a single anonymous composition.

pub(crate) mod animation;

use pm_model::json::write::{JsonTree, View};
use pm_model::{Document, JsString, Node, NodeKind, Patch, PathPart};
use std::sync::Arc;

/// Where a layer lives: which composition, and its index there *right now*.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerLoc {
    /// `None` when the layers are at the project root (no `compId`).
    pub comp_id: Option<String>,
    /// Index in the composition's `layers` array at the document revision the
    /// location was resolved against.
    pub index: usize,
}

impl LayerLoc {
    /// The patch path of the layer node.
    pub fn path(&self) -> Vec<PathPart> {
        let mut path = comp_path(self.comp_id.as_deref());
        path.push("layers".into());
        path.push(self.index.into());
        path
    }
}

/// Maps a public layer field name to its canonical document storage key.
pub fn layer_storage_key(field: &str) -> &str {
    match field {
        "duration" => "dur",
        "visible" => "on",
        "locked" => "lock",
        "motionBlur" => "mblur",
        other => other,
    }
}

pub(crate) fn string_of(node: &Node) -> Option<&JsString> {
    node.as_js_string()
}

pub(crate) fn str_of(node: &Node) -> Option<&str> {
    node.as_str()
}

pub(crate) fn bool_of(node: &Node) -> Option<bool> {
    node.as_bool()
}

pub(crate) fn number_of(node: &Node) -> Option<f64> {
    node.as_f64()
}

/// The patch path of a composition (`[]` for the anonymous root one).
pub fn comp_path(comp_id: Option<&str>) -> Vec<PathPart> {
    match comp_id {
        Some(id) => vec!["comps".into(), id.into()],
        None => Vec::new(),
    }
}

/// Keyframes (members of a `kf` array) under `node` whose id (`i`) is
/// `wanted`, read on the tree without converting it.
pub fn count_keys(node: &Node, wanted: &dyn Fn(&str) -> bool) -> usize {
    let mut count = 0;
    visit_keys(node, &mut |id| count += usize::from(wanted(id)));
    count
}

fn visit_keys(node: &Node, visit: &mut impl FnMut(&str)) {
    match node.kind() {
        NodeKind::Object(members) => {
            for (key, value) in members.iter() {
                if key.as_str() == Some("kf")
                    && let Some(keys) = value.as_array()
                {
                    for id in keys.iter().filter_map(|k| k.get("i")?.as_str()) {
                        visit(id);
                    }
                } else {
                    visit_keys(value, visit);
                }
            }
        }
        NodeKind::Array(items) => items.iter().for_each(|item| visit_keys(item, visit)),
        _ => {}
    }
}

/// JavaScript truthiness of a node (`Value::is_truthy`).
pub(crate) fn truthy(node: &Node) -> bool {
    match node.kind() {
        NodeKind::Null => false,
        NodeKind::Bool(b) => *b,
        NodeKind::Number(n) => *n != 0.0 && !n.is_nan(),
        NodeKind::String(s) => !s.as_bytes().is_empty(),
        NodeKind::Array(_) | NodeKind::Object(_) => true,
    }
}

/// Whether any `expr` member under `node` is truthy (keyframe lists are not
/// searched): a superset of the properties that carry an expression.
pub(crate) fn holds_expression(node: &Node) -> bool {
    match node.kind() {
        NodeKind::Object(members) => members.iter().any(|(key, value)| match key.as_str() {
            Some("expr") => truthy(value),
            Some("kf") => false,
            _ => holds_expression(value),
        }),
        NodeKind::Array(items) => items.iter().any(holds_expression),
        _ => false,
    }
}

/// [`count_keys`] over every composition's layers, the layers split across
/// the worker threads.
pub fn count_layer_keys(root: &Node, wanted: &(dyn Fn(&str) -> bool + Sync)) -> usize {
    let layers = project_layers(root);
    pm_model::parallel::map(layers.len(), |i| count_keys(layers[i], wanted))
        .into_iter()
        .sum()
}

/// As [`count_layer_keys`], accelerated for repeated lookups of specific ids.
pub fn count_selected_keys(root: &Node, ids: &std::collections::HashSet<&str>) -> usize {
    animation::holding_keys(&project_layers(root), ids)
        .into_iter()
        .sum()
}

/// How many wanted keys each of `layers` holds, in parallel.
pub(crate) fn holding_keys(layers: &[&Node], wanted: &(dyn Fn(&str) -> bool + Sync)) -> Vec<usize> {
    pm_model::parallel::map(layers.len(), |i| count_keys(layers[i], wanted))
}

fn project_layers(root: &Node) -> Vec<&Node> {
    match root.get("comps").map(Node::kind) {
        Some(NodeKind::Object(comps)) => {
            comps.iter().flat_map(|(_, comp)| layers_of(comp)).collect()
        }
        _ => Vec::new(),
    }
}

/// The open composition id of a canonical project (a non-empty string
/// `compId`), or `None` for a project whose layers are at the root.
pub fn open_comp_id(root: &Node) -> Option<String> {
    open_comp(root).map(str::to_owned)
}

fn open_comp(root: &Node) -> Option<&str> {
    root.get("compId")
        .and_then(Node::as_str)
        .filter(|s| !s.is_empty())
}

/// The id the engine addresses the open composition by: `compId`, or the
/// project `id` when the layers sit at the root.
pub fn render_comp_id(root: &Node) -> Option<String> {
    open_comp_id(root).or_else(|| {
        root.get("id")
            .and_then(Node::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

/// The project's Output (`color.mode` and `color.hdrTransfer`): SDR unless
/// the mode is `hdr`, then PQ unless the transfer is `hlg`. The engine reads
/// the same members (`pm_render::composite::project_color`).
pub fn project_output(root: &Node) -> pm_protocol::color::ProjectOutput {
    use pm_protocol::color::ProjectOutput;
    let text = |key: &str| {
        root.get("color")
            .and_then(|c| c.get(key))
            .and_then(|v| match v.kind() {
                NodeKind::String(s) => Some(s.to_string_lossy()),
                _ => None,
            })
    };
    match (text("mode").as_deref(), text("hdrTransfer").as_deref()) {
        (Some("hdr"), Some("hlg")) => ProjectOutput::Hlg,
        (Some("hdr"), _) => ProjectOutput::Pq,
        _ => ProjectOutput::Sdr,
    }
}

/// A new project's Output, written into its JSON as Settings › Project ›
/// Color › Output writes it (`set_composition`): HDR sets `color.mode`,
/// `color.hdrTransfer` and `color.masteringPeak` (400–10000 nits) and moves
/// the project to 32-bit float; SDR, the default, writes nothing.
pub fn set_new_project_output(
    project: &mut serde_json::Value,
    output: pm_protocol::color::ProjectOutput,
    mastering_peak: f64,
) -> Result<(), &'static str> {
    use pm_protocol::color::ProjectOutput;
    if !output.hdr() {
        return Ok(());
    }
    if !(400.0..=10000.0).contains(&mastering_peak) {
        return Err("Mastering peak must be 400 to 10000 nits");
    }
    let transfer = if output == ProjectOutput::Hlg {
        "hlg"
    } else {
        "pq"
    };
    project["color"] = serde_json::json!({
        "mode": "hdr", "hdrTransfer": transfer, "masteringPeak": mastering_peak,
    });
    project["colorDepth"] = serde_json::json!(32);
    Ok(())
}

/// The composition node: `comps/<id>`, or the root itself when `comp_id` is
/// `None`.
pub fn comp_node<'a>(root: &'a Node, comp_id: Option<&str>) -> Option<&'a Node> {
    match comp_id {
        Some(id) => root.get("comps")?.get(id),
        None => Some(root),
    }
}

/// The layer nodes of a composition, in stored (top-to-bottom) order.
pub fn layers_of<'a>(comp: &'a Node) -> impl Iterator<Item = &'a Node> + 'a {
    comp.get("layers")
        .and_then(Node::as_array)
        .unwrap_or_default()
        .iter()
}

/// A layer's current position. Only selected layers need an owned location.
#[derive(Clone, Copy)]
pub(crate) struct LayerSlot<'a> {
    pub comp_id: Option<&'a str>,
    index: usize,
}

impl LayerSlot<'_> {
    pub fn location(self) -> LayerLoc {
        LayerLoc {
            comp_id: self.comp_id.map(str::to_owned),
            index: self.index,
        }
    }
}

/// The open composition first, then precompositions in document order.
/// A project without a compId edits only its root layers.
fn comp_ids(root: &Node) -> impl Iterator<Item = Option<&str>> {
    let open = open_comp(root);
    let others = open
        .and_then(|_| root.get("comps")?.as_object())
        .into_iter()
        .flat_map(|comps| comps.keys())
        .filter_map(JsString::as_str)
        .filter(move |&id| Some(id) != open);
    std::iter::once(open).chain(others.map(Some))
}

pub(crate) fn layer_entries(root: &Node) -> impl Iterator<Item = (LayerSlot<'_>, &Node)> {
    comp_ids(root).flat_map(move |comp_id| {
        comp_node(root, comp_id)
            .into_iter()
            .flat_map(layers_of)
            .enumerate()
            .map(move |(index, node)| (LayerSlot { comp_id, index }, node))
    })
}

/// Read a run of records with a common shape. Column positions remain
/// valid only for the same key schema, so keep the source map borrowed.
pub fn columns<'a, const N: usize>(
    fields: [&'static str; N],
) -> impl FnMut(&'a Node) -> [Option<&'a Node>; N] {
    let mut schema: Option<&'a pm_model::json::ObjectMap<Node>> = None;
    let mut positions = [None; N];
    move |row| {
        let NodeKind::Object(map) = row.kind() else {
            return [None; N];
        };
        if schema.is_none_or(|old| old.schema_id() != map.schema_id()) {
            positions = fields.map(|field| map.position(field.as_bytes()));
            schema = Some(map);
        }
        positions.map(|pos| map.value_at(pos?))
    }
}

struct CompositionIndex {
    id: Option<String>,
    positions: std::sync::OnceLock<std::collections::HashMap<String, (usize, bool)>>,
}

impl CompositionIndex {
    fn get(&self, root: &Node, id: &str) -> Option<(usize, bool)> {
        let positions = self.positions.get_or_init(|| {
            let Some(comp) = comp_node(root, self.id.as_deref()) else {
                return Default::default();
            };
            let locks = GroupLocks::new(layers_of(comp));
            let mut positions =
                std::collections::HashMap::with_capacity(layers_of(comp).size_hint().0);
            let mut read = columns(["id", "lock", "group"]);
            for (index, layer) in layers_of(comp).enumerate() {
                let [id, lock, group] = read(layer);
                if let Some(id) = id.and_then(Node::as_str) {
                    positions.entry(id.to_owned()).or_insert_with(|| {
                        let locked = lock.and_then(Node::as_bool) == Some(true)
                            || locks.inherits_lock(layer, id, group.and_then(Node::as_str));
                        (index, locked)
                    });
                }
            }
            positions
        });
        positions.get(id).copied()
    }
}

/// A command in the open composition rarely needs the layers of every
/// nested composition. Index each one on demand, in lookup priority order.
pub(crate) struct LayerIndex(Vec<CompositionIndex>);

impl LayerIndex {
    pub(crate) fn new(root: Option<&Node>) -> Self {
        Self(
            root.into_iter()
                .flat_map(comp_ids)
                .map(|id| CompositionIndex {
                    id: id.map(str::to_owned),
                    positions: Default::default(),
                })
                .collect(),
        )
    }

    pub(crate) fn contains_open(&self, root: Option<&Node>, id: &str) -> bool {
        root.zip(self.0.first())
            .is_some_and(|(root, comp)| comp.get(root, id).is_some())
    }

    pub(crate) fn find(&self, root: &Node, id: &str) -> Option<(LayerLoc, bool)> {
        self.0.iter().find_map(|comp| {
            let (index, locked) = comp.get(root, id)?;
            Some((
                LayerLoc {
                    comp_id: comp.id.clone(),
                    index,
                },
                locked,
            ))
        })
    }
}

pub(crate) fn layer_positions(comp: &Node) -> std::collections::HashMap<String, usize> {
    let mut positions = std::collections::HashMap::new();
    for (index, layer) in layers_of(comp).enumerate() {
        if let Some(id) = layer.get("id").and_then(Node::as_str) {
            positions.entry(id.to_owned()).or_insert(index);
        }
    }
    positions
}

/// The composition-local tail of an operation's path.
pub(crate) fn comp_op_path(path: &[PathPart]) -> Option<(Option<&str>, &[PathPart])> {
    match path {
        [PathPart::Key(key), PathPart::Key(id), rest @ ..] if key.as_str() == Some("comps") => {
            Some((Some(id.as_str()?), rest))
        }
        [PathPart::Key(key), ..] if matches!(key.as_str(), Some("comps" | "compId")) => None,
        [] => None,
        _ => Some((None, path)),
    }
}

pub(crate) fn changes_layer_index(ops: &[pm_model::Op], include_locks: bool) -> bool {
    ops.iter().any(|op| {
        let Some((_, path)) = comp_op_path(op.path()) else {
            return true;
        };
        match path {
            [] => true,
            [PathPart::Key(key), rest @ ..] if key.as_str() == Some("layers") => match rest {
                [_, PathPart::Key(field), ..] => match field.as_str() {
                    Some("id") | None => true,
                    Some("lock" | "group" | "type") => include_locks,
                    _ => false,
                },
                _ => true,
            },
            _ => false,
        }
    })
}

/// Finds a layer by id: the open composition first, then the others (a
/// precomp's layers are edited without opening it).
pub fn find_layer(root: &Node, layer_id: &str) -> Option<LayerLoc> {
    let mut read = columns(["id"]);
    layer_entries(root)
        .find(|(_, layer)| read(layer)[0].and_then(Node::as_str) == Some(layer_id))
        .map(|(slot, _)| slot.location())
}

/// Resolve a batch in one pass, with the same open-composition priority as
/// `find_layer`. A group trim can target hundreds of layers at once.
pub(crate) fn find_layers<'a>(
    root: &Node,
    layer_ids: &'a [String],
) -> std::collections::HashMap<&'a str, LayerLoc> {
    let mut remaining: std::collections::HashSet<_> =
        layer_ids.iter().map(String::as_str).collect();
    let mut found = std::collections::HashMap::with_capacity(remaining.len());
    let mut read = columns(["id"]);
    for (slot, layer) in layer_entries(root) {
        if let Some(id) = read(layer)[0].and_then(Node::as_str)
            && let Some(id) = remaining.take(id)
        {
            found.insert(id, slot.location());
            if remaining.is_empty() {
                break;
            }
        }
    }
    found
}

/// The layer node at `loc`.
pub fn layer_at<'a>(root: &'a Node, loc: &LayerLoc) -> Option<&'a Node> {
    comp_node(root, loc.comp_id.as_deref())?
        .get("layers")?
        .at(loc.index)
}

/// Whether the layer, or a group above it, is locked (`layer.lock ||
/// groupAncestors(layer).some(g => g.lock)` in the old app). Group membership
/// is the layer's `group` field naming a layer of `type: "group"` in the same
/// composition; a cycle or a dangling id ends the walk, as in
/// `legacy/core/layer-groups.ts`.
pub fn is_locked(root: &Node, loc: &LayerLoc) -> bool {
    let Some(comp) = comp_node(root, loc.comp_id.as_deref()) else {
        return false;
    };
    let Some(layer) = layer_at(root, loc) else {
        return false;
    };
    if layer.get("lock").and_then(Node::as_bool) == Some(true) {
        return true;
    }
    group_ancestors(comp, layer)
        .iter()
        .any(|g| g.get("lock").and_then(Node::as_bool) == Some(true))
}

/// `groupAncestors(layer, layers)`: the chain of containing group layers.
pub fn group_ancestors<'a>(comp: &'a Node, layer: &'a Node) -> Vec<&'a Node> {
    group_chain(layer, |id| {
        layers_of(comp).find(|l| {
            l.get("id").and_then(Node::as_str) == Some(id)
                && l.get("type").and_then(Node::as_str) == Some("group")
        })
    })
}

fn group_chain<'a>(layer: &'a Node, find: impl Fn(&str) -> Option<&'a Node>) -> Vec<&'a Node> {
    let mut out = Vec::new();
    let mut seen: Vec<&str> = layer.get("id").and_then(Node::as_str).into_iter().collect();
    let mut next = layer
        .get("group")
        .and_then(Node::as_str)
        .filter(|s| !s.is_empty());
    while let Some(id) = next {
        if seen.contains(&id) {
            break;
        }
        seen.push(id);
        let Some(group) = find(id) else {
            break;
        };
        out.push(group);
        next = group
            .get("group")
            .and_then(Node::as_str)
            .filter(|s| !s.is_empty());
    }
    out
}

/// Every keyframe id (`i`) under the layers of a composition: any object
/// with a `kf` array counts as a channel (layer, effect, mask and transition
/// channels alike).
pub fn keyframe_ids(comp: &Node, out: &mut std::collections::HashSet<String>) {
    fn walk(node: &Node, out: &mut std::collections::HashSet<String>) {
        match node.kind() {
            NodeKind::Object(map) => {
                if let Some(NodeKind::Array(keys)) = map.get("kf".as_bytes()).map(Node::kind) {
                    for key in keys.iter() {
                        if let Some(id) = key.get("i").and_then(Node::as_str) {
                            out.insert(id.to_owned());
                        }
                    }
                }
                for (_, child) in map.iter() {
                    walk(child, out);
                }
            }
            NodeKind::Array(items) => items.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    for layer in layers_of(comp) {
        walk(layer, out);
    }
}

/// One row of the layers panel: what a list needs, nothing evaluated.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerInfo {
    pub id: String,
    pub name: String,
    /// The layer `type` (`solid`, `text`, `shape`, `image`, `video`, `audio`,
    /// `group`, `precomp`, ...). Unknown types pass through unchanged.
    pub kind: String,
    /// `parent` (transform parenting), by layer id.
    pub parent: Option<String>,
    /// `group` (containing group layer), by layer id.
    pub group: Option<String>,
    /// Start on the composition timeline, seconds (`from`).
    pub in_time: f64,
    /// End on the composition timeline, seconds (`from + dur`).
    pub out_time: f64,
    /// The layer's own `lock` flag.
    pub locked: bool,
    /// Locked, or inside a locked group (what edits are refused for).
    pub effectively_locked: bool,
    /// The `on` switch (its static value when it is animated).
    pub visible: bool,
    pub solo: bool,
    pub shy: bool,
    /// Index in the composition's `layers` array (0 is the top of the stack).
    pub index: usize,
}

thread_local! {
    static LAYER_WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// How many walks of a composition's layers ([`list_layers`],
/// [`layer_names`]) this thread has made: a hot path (a frame) can be shown
/// to make none.
pub fn layer_walks() -> u64 {
    LAYER_WALKS.with(std::cell::Cell::get)
}
fn walked() {
    LAYER_WALKS.with(|w| w.set(w.get() + 1));
}
/// Each layer's id and name in the composition `comp_id` (`None`: the open
/// one), top of the stack first, named as [`list_layers`] names them: what a
/// list of names needs (the command palette asks on every frame), nothing
/// else read.
pub fn layer_names(root: &Node, comp_id: Option<&str>) -> Vec<(String, String)> {
    walked();
    let open = open_comp_id(root);
    let Some(comp) = comp_node(root, comp_id.or(open.as_deref())) else {
        return Vec::new();
    };
    layers_of(comp)
        .filter_map(|layer| {
            let id = layer.get("id").and_then(Node::as_str)?.to_owned();
            let name = layer
                .get("name")
                .and_then(Node::as_js_string)
                .map(JsString::to_string_lossy)
                .unwrap_or_default();
            Some((id, name))
        })
        .collect()
}

/// Propagate locks once through the group graph, including cycles. Each
/// group has at most one parent, so the graph and the propagation are linear.
pub(crate) struct GroupLocks<'a> {
    groups: std::collections::HashMap<&'a str, &'a Node>,
    locked: std::collections::HashSet<&'a str>,
}

impl<'a> GroupLocks<'a> {
    pub(crate) fn new(layers: impl IntoIterator<Item = &'a Node>) -> Self {
        use std::collections::{HashMap, HashSet};
        let mut groups = HashMap::new();
        for layer in layers {
            if layer.get("type").and_then(Node::as_str) == Some("group")
                && let Some(id) = layer.get("id").and_then(Node::as_str)
            {
                groups.entry(id).or_insert(layer);
            }
        }
        let mut pending: Vec<_> = groups
            .iter()
            .filter_map(|(&id, group)| {
                (group.get("lock").and_then(Node::as_bool) == Some(true)).then_some(id)
            })
            .collect();
        if pending.is_empty() {
            return Self {
                groups,
                locked: HashSet::new(),
            };
        }
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (&id, &layer) in &groups {
            if let Some(parent) = layer
                .get("group")
                .and_then(Node::as_str)
                .filter(|s| !s.is_empty())
            {
                children.entry(parent).or_default().push(id);
            }
        }
        let mut locked = HashSet::new();
        while let Some(id) = pending.pop() {
            if locked.insert(id)
                && let Some(children) = children.remove(id)
            {
                pending.extend(children);
            }
        }
        Self { groups, locked }
    }

    pub(crate) fn locked(&self, layer: &Node, id: &str) -> bool {
        if layer.get("lock").and_then(Node::as_bool) == Some(true) {
            return true;
        }
        self.inherits_lock(layer, id, layer.get("group").and_then(Node::as_str))
    }

    fn inherits_lock(&self, layer: &Node, id: &str, parent: Option<&str>) -> bool {
        if self.locked.is_empty() {
            return false;
        }
        let Some(parent) = parent.filter(|s| !s.is_empty()) else {
            return false;
        };
        if !self.locked.contains(parent) {
            return false;
        }
        if self
            .groups
            .get(id)
            .is_none_or(|group| std::ptr::eq(*group, layer))
        {
            return true;
        }
        // With duplicate IDs, the legacy walk stops before visiting a
        // different group that shares this layer's id.
        let mut seen = std::collections::HashSet::from([id]);
        let mut next = Some(parent);
        while let Some(parent) = next {
            if !seen.insert(parent) {
                break;
            }
            let Some(group) = self.groups.get(parent) else {
                break;
            };
            if group.get("lock").and_then(Node::as_bool) == Some(true) {
                return true;
            }
            next = group
                .get("group")
                .and_then(Node::as_str)
                .filter(|s| !s.is_empty());
        }
        false
    }
}

/// A selected group is indivisible. Resolve each selection root against the
/// same stack, ignoring selected descendants even when their root is protected.
pub(crate) fn deletable_layers<'a>(
    comp: &'a Node,
    selected: &std::collections::HashSet<&str>,
) -> std::collections::HashSet<&'a str> {
    use std::collections::{HashMap, HashSet};
    let index = GroupLocks::new(layers_of(comp));
    let mut first = HashMap::new();
    let mut children: HashMap<&str, Vec<(&str, &Node)>> = HashMap::new();
    let mut roots = HashSet::new();
    for layer in layers_of(comp) {
        let Some(id) = layer.get("id").and_then(Node::as_str) else {
            continue;
        };
        first.entry(id).or_insert(layer);
        let parent = layer
            .get("group")
            .and_then(Node::as_str)
            .filter(|s| !s.is_empty());
        if let Some(parent) = parent {
            children.entry(parent).or_default().push((id, layer));
        }
        if !selected.contains(id) {
            continue;
        }
        let nested = parent.is_some()
            && group_chain(layer, |id| index.groups.get(id).copied())
                .iter()
                .filter_map(|g| g.get("id").and_then(Node::as_str))
                .any(|id| selected.contains(id));
        if !nested {
            roots.insert(id);
        }
    }

    let mut result = HashSet::new();
    let mut subtree = Vec::new();
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        subtree.clear();
        subtree.push(root);
        if index.groups.contains_key(root) {
            seen.clear();
            pending.push(root);
        }
        while let Some(group) = pending.pop() {
            if seen.insert(group)
                && let Some(members) = children.get(group)
            {
                for &(id, layer) in members {
                    subtree.push(id);
                    // Only the first group with this id propagates membership.
                    if index
                        .groups
                        .get(id)
                        .is_some_and(|g| std::ptr::eq(*g, layer))
                    {
                        pending.push(id);
                    }
                }
            }
        }
        if !subtree.iter().any(|id| index.locked(first[id], id)) {
            result.extend(subtree.iter().copied());
        }
    }
    result
}

/// Walk editable layers in stack order, resolving group locks once. As in
/// `find_layer`, the first occurrence of a duplicated id determines its lock.
pub fn unlocked_layers(comp: &Node) -> impl Iterator<Item = &Node> {
    let groups = GroupLocks::new(layers_of(comp));
    let mut locks = std::collections::HashMap::new();
    layers_of(comp).filter(move |&layer| {
        let Some(id) = layer.get("id").and_then(Node::as_str) else {
            return false;
        };
        !*locks.entry(id).or_insert_with(|| groups.locked(layer, id))
    })
}

/// The layers of the composition `comp_id` (`None`: the open one).
pub fn list_layers(root: &Node, comp_id: Option<&str>) -> Vec<LayerInfo> {
    walked();
    let open = open_comp_id(root);
    let comp_id = comp_id.map(str::to_owned).or(open);
    let Some(comp) = comp_node(root, comp_id.as_deref()) else {
        return Vec::new();
    };
    let groups = GroupLocks::new(layers_of(comp));
    let mut read = columns([
        "id", "name", "type", "from", "dur", "on", "lock", "group", "solo", "shy", "parent",
    ]);
    layers_of(comp)
        .enumerate()
        .filter_map(|(index, layer)| {
            let [
                id,
                name,
                kind,
                from,
                dur,
                on,
                lock,
                group,
                solo,
                shy,
                parent,
            ] = read(layer);
            let id = id.and_then(Node::as_str)?;
            let from = from.and_then(Node::as_f64).unwrap_or(0.0);
            let dur = dur.and_then(Node::as_f64).unwrap_or(0.0);
            let visible = match on.map(Node::kind) {
                Some(NodeKind::Bool(b)) => *b,
                Some(NodeKind::Object(_)) => on
                    .and_then(|n| n.get("v"))
                    .and_then(Node::as_bool)
                    .unwrap_or(true),
                _ => true,
            };
            let locked = lock.and_then(Node::as_bool) == Some(true);
            let group = group.and_then(Node::as_str);
            Some(LayerInfo {
                name: name
                    .and_then(Node::as_js_string)
                    .map(JsString::to_string_lossy)
                    .unwrap_or_default(),
                kind: kind.and_then(Node::as_str).unwrap_or_default().to_owned(),
                parent: parent.and_then(Node::as_str).map(str::to_owned),
                group: group.map(str::to_owned),
                in_time: from,
                out_time: from + dur,
                locked,
                effectively_locked: locked || groups.inherits_lock(layer, id, group),
                visible,
                solo: solo.and_then(Node::as_bool) == Some(true),
                shy: shy.and_then(Node::as_bool) == Some(true),
                index,
                id: id.to_owned(),
            })
        })
        .collect()
}

/// The layer ids of one composition (`None`: the open one).
pub fn layer_ids(root: &Node, comp_id: Option<&str>) -> std::collections::HashSet<String> {
    let open = open_comp_id(root);
    let comp_id = comp_id.map(str::to_owned).or(open);
    comp_node(root, comp_id.as_deref())
        .map(|comp| {
            layers_of(comp)
                .filter_map(|l| l.get("id").and_then(Node::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The canonical form of a project given in either form. A stored project
/// (the open composition's `layers` at the top level) is canonicalized; a
/// value that is already canonical is returned unchanged
/// (`canonical_project` is not idempotent: it would replace the open
/// composition with an empty one).
pub fn to_canonical(project: pm_model::Value) -> pm_model::Value {
    let mut project = to_canonical_without_key_ids(project);
    name_keys_without_ids(&mut project);
    project
}

/// Canonicalizes composition structure without yet naming keyless keyframes
/// (used when vector migration runs immediately afterward, avoiding two full
/// tree walks).
pub(crate) fn to_canonical_without_key_ids(mut project: pm_model::Value) -> pm_model::Value {
    use pm_model::Value;
    // The stored active composition lives in the top-level fields. A legacy
    // null or invalid alternate-composition map must not strand those rows.
    if let Value::Object(map) = &mut project
        && map
            .get("layers")
            .is_some_and(|layers| layers.as_array().is_some())
        && map
            .get("comps")
            .is_some_and(|comps| comps.as_object().is_none())
    {
        eprintln!("Recovered the active composition from the stored project fields");
        map.insert("comps", Value::Object(pm_model::Map::new()));
    }
    let already = match &project {
        Value::Object(map) => {
            let open = map
                .get("compId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let comp = open.and_then(|id| map.get("comps")?.as_object()?.get(id)?.as_object());
            !map.contains_key("layers") && comp.is_some()
        }
        _ => false,
    };
    if already {
        project
    } else {
        pm_model::canonical::canonical_project(project)
    }
}

// ── keys stored without ids ────────────────────────────────────────────────
//
// v1.2.0 stores a shape path's vertex keys without the `i` every other key
// has. When a project is read, such a key is given an id derived from its
// composition, layer, property path and place in its track, so the same key
// has the same id on every open of the same file. It lives on the key for
// the session (a moved key keeps it) and is taken off whenever the project
// is written ([`strip_derived_key_ids`], [`without_derived_key_ids`]): the
// file keeps v1's form. The timeline, selection, every keyframe command and
// undo use it as any id.

/// The id a key stored without one is given (see above).
pub fn derived_key_id(comp: &str, layer: &str, path: &str, index: usize) -> String {
    format!("~{comp}~{layer}~{path}~{index}")
}

/// The [`derived_key_id`] for place `index` of a track of `len` keys, or
/// the first one after it (`index + len`, `index + 2 len`, ...) no key of
/// the track (`taken`) has; taken from then on.
fn free_key_id(
    taken: &mut std::collections::HashSet<String>,
    comp: &str,
    layer: &str,
    path: &str,
    index: usize,
    len: usize,
) -> String {
    let mut n = index;
    loop {
        let id = derived_key_id(comp, layer, path, n);
        if taken.insert(id.clone()) {
            return id;
        }
        n += len.max(1);
    }
}

fn push_key_field(path: &mut String, name: &JsString) {
    if !path.is_empty() {
        path.push('.');
    }
    match name.as_str() {
        Some(text) => path.push_str(text),
        None => path.push_str(&name.to_string_lossy()),
    }
}

// Path components follow a record's id even if its siblings move.
fn push_key_record(path: &mut String, index: usize, id: Option<&str>) {
    use std::fmt::Write;
    if !path.is_empty() {
        path.push('.');
    }
    match id {
        Some(id) => path.push_str(id),
        None => write!(path, "{index}").expect("writing to a String"),
    }
}

/// Operations naming the keys an Undo or Redo (`ops`) left without an id,
/// or with a derived id another key of their track already has (history
/// written before a save names them by older places): each gets a free
/// [`derived_key_id`]. Only the layers `ops` reach are walked.
pub(crate) fn naming_ops(root: &Node, ops: Option<&[pm_model::Op]>) -> Vec<pm_model::Op> {
    use pm_model::Value;
    // The layers the operations reach: (composition or "" for project-level
    // layers, layer index); every layer for a whole layer list or more, or
    // without operations.
    let mut every = ops.is_none();
    let ops = ops.unwrap_or_default();
    let mut touched: std::collections::HashMap<String, std::collections::BTreeSet<usize>> =
        Default::default();
    let key_of = |p: &PathPart| p.property_key().to_string_lossy();
    for op in ops {
        let path = op.path();
        let (comp, rest) = match path.first().map(key_of).as_deref() {
            Some("comps") if path.len() >= 3 && key_of(&path[2]) == "layers" => {
                (key_of(&path[1]), &path[3..])
            }
            Some("layers") => (String::new(), &path[1..]),
            Some("comps") if path.len() < 3 => {
                every = true;
                break;
            }
            _ => continue,
        };
        match rest.first() {
            Some(PathPart::Index(i)) => {
                touched.entry(comp).or_default().insert(*i as usize);
            }
            _ => {
                every = true;
                break;
            }
        }
    }
    if !every && touched.is_empty() {
        return Vec::new();
    }
    fn walk(
        node: &Node,
        at: &mut Vec<PathPart>,
        name: &mut String,
        comp: &str,
        layer: &str,
        out: &mut Vec<pm_model::Op>,
    ) {
        match node.kind() {
            NodeKind::Object(map) => {
                if let Some(NodeKind::Array(keys)) = map.get("kf".as_bytes()).map(Node::kind) {
                    let mut taken = std::collections::HashSet::new();
                    // Only derived names can collide with a generated id.
                    // Keep the first occurrence in track order.
                    for (index, key) in keys.iter().enumerate() {
                        if !matches!(key.kind(), NodeKind::Object(_)) {
                            continue;
                        }
                        if let Some(id) = key.get("i").and_then(Node::as_str)
                            && (!is_derived_key_id(id) || taken.insert(id.to_owned()))
                        {
                            continue;
                        }
                        let fresh = free_key_id(&mut taken, comp, layer, name, index, keys.len());
                        let mut path = at.clone();
                        path.extend([
                            PathPart::Key(JsString::from("kf")),
                            PathPart::Index(index as f64),
                            PathPart::Key(JsString::from("i")),
                        ]);
                        out.push(pm_model::Op::Leaf(pm_model::patch::Patch::set(
                            path,
                            Value::from(fresh.as_str()),
                        )));
                    }
                }
                for (k, child) in map.iter() {
                    if k.as_bytes() == b"kf"
                        || !matches!(child.kind(), NodeKind::Object(_) | NodeKind::Array(_))
                    {
                        continue;
                    }
                    let len = name.len();
                    push_key_field(name, k);
                    at.push(PathPart::Key(k.clone()));
                    walk(child, at, name, comp, layer, out);
                    at.pop();
                    name.truncate(len);
                }
            }
            NodeKind::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    if !matches!(child.kind(), NodeKind::Object(_) | NodeKind::Array(_)) {
                        continue;
                    }
                    let len = name.len();
                    push_key_record(name, i, child.get("id").and_then(Node::as_str));
                    at.push(PathPart::Index(i as f64));
                    walk(child, at, name, comp, layer, out);
                    at.pop();
                    name.truncate(len);
                }
            }
            _ => {}
        }
    }
    let mut lists: Vec<(String, Vec<PathPart>, &Node)> = Vec::new();
    if let Some(layers) = root.get("layers") {
        lists.push((
            String::new(),
            vec![PathPart::Key(JsString::from("layers"))],
            layers,
        ));
    }
    if let Some(NodeKind::Object(comps)) = root.get("comps").map(Node::kind) {
        for (cid, comp) in comps.iter() {
            if let Some(layers) = comp.get("layers") {
                let at = vec![
                    PathPart::Key(JsString::from("comps")),
                    PathPart::Key(cid.clone()),
                    PathPart::Key(JsString::from("layers")),
                ];
                lists.push((cid.to_string_lossy(), at, layers));
            }
        }
    }
    let mut layers = Vec::new();
    for (comp, at, list) in &lists {
        let Some(items) = list.as_array() else {
            continue;
        };
        if every {
            layers.extend(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, layer)| (comp, at, i, layer)),
            );
        } else if let Some(indices) = touched.get(comp) {
            layers.extend(
                indices
                    .iter()
                    .filter_map(|&i| Some((comp, at, i, items.get(i)?))),
            );
        }
    }
    // Each track owns its set of names. Keep the original composition and
    // layer order when merging independent ranges of the stack.
    let scan = |range: std::ops::Range<usize>| {
        let mut out = Vec::new();
        let mut name = String::new();
        let mut path = Vec::new();
        for &(comp, at, i, layer) in &layers[range] {
            let id = layer.get("id").and_then(Node::as_str).unwrap_or_default();
            path.clone_from(at);
            path.push(i.into());
            walk(layer, &mut path, &mut name, comp, id, &mut out);
        }
        out
    };
    const BLOCK: usize = 32;
    if layers.len() < 4 * BLOCK {
        return scan(0..layers.len());
    }
    pm_model::parallel::map(layers.len().div_ceil(BLOCK), |i| {
        scan(i * BLOCK..((i + 1) * BLOCK).min(layers.len()))
    })
    .into_iter()
    .flatten()
    .collect()
}

/// The canonical hash of the document a reopen of `document` as written
/// would read (its derived ids taken off, then given again by place), or
/// `None` when it has no key stored without an id (its own hash is that).
/// A recovery journal's base is that document: a session whose keys moved
/// since they were named differs from it.
pub(crate) fn hash_reopened_stripped(stripped: &pm_model::Document) -> Option<String> {
    let root_stripped = stripped.root()?;
    let naming = naming_ops(root_stripped, None);
    if naming.is_empty() {
        // Nothing stored without an id: the document is what a reopen reads.
        return None;
    }
    let revision = stripped.revision();
    let mut named = pm_model::Document::from_root(Some(root_stripped.clone()), revision);
    named.apply_ops_at(&naming, revision + 1).ok()?;
    named.canonical_hash()
}

/// Whether `id` is a [`derived_key_id`] (never stored).
pub fn is_derived_key_id(id: &str) -> bool {
    id.strip_prefix('~')
        .and_then(|rest| rest.rsplit_once('~'))
        .is_some_and(|(head, index)| {
            index.parse::<usize>().is_ok() && head.matches('~').count() >= 2
        })
}

/// Gives every key stored without an id in a canonical project its
/// [`derived_key_id`]. Keys with ids are left alone, so naming twice is
/// naming once.
pub fn name_keys_without_ids(project: &mut pm_model::Value) {
    use pm_model::Value;
    fn walk(v: &mut Value, comp: &str, layer: &str, path: &mut String) {
        match v {
            Value::Object(m) => {
                if let Some(Value::Array(keys)) = m.get_mut("kf")
                    && keys
                        .iter()
                        .any(|key| matches!(key, Value::Object(k) if !k.contains_key("i")))
                {
                    let mut taken = keys
                        .iter()
                        .filter_map(|key| key.get("i").and_then(Value::as_str))
                        .filter(|id| is_derived_key_id(id))
                        .map(str::to_owned)
                        .collect();
                    let len = keys.len();
                    for (index, key) in keys.iter_mut().enumerate() {
                        if let Value::Object(k) = key
                            && k.get("i").is_none()
                        {
                            let id = free_key_id(&mut taken, comp, layer, path, index, len);
                            k.insert("i", Value::from(id.as_str()));
                        }
                    }
                }
                for (name, child) in m.iter_mut() {
                    if name.as_bytes() == b"kf"
                        || !matches!(child, Value::Object(_) | Value::Array(_))
                    {
                        continue;
                    }
                    let len = path.len();
                    push_key_field(path, name);
                    walk(child, comp, layer, path);
                    path.truncate(len);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter_mut().enumerate() {
                    if !matches!(child, Value::Object(_) | Value::Array(_)) {
                        continue;
                    }
                    let len = path.len();
                    push_key_record(path, i, child.get("id").and_then(Value::as_str));
                    walk(child, comp, layer, path);
                    path.truncate(len);
                }
            }
            _ => {}
        }
    }
    fn layers(list: Option<&mut Value>, comp: &str) {
        let mut path = String::new();
        for layer in list.and_then(Value::as_array_mut).into_iter().flatten() {
            let id = layer
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            walk(layer, comp, &id, &mut path);
        }
    }
    let Some(root) = project.as_object_mut() else {
        return;
    };
    layers(root.get_mut("layers"), "");
    if let Some(comps) = root.get_mut("comps").and_then(Value::as_object_mut) {
        for (id, comp) in comps.iter_mut() {
            let id = id.to_string_lossy();
            layers(comp.as_object_mut().and_then(|c| c.get_mut("layers")), &id);
        }
    }
}

/// Takes every [`derived_key_id`] off a project value (stored or
/// canonical) about to be written.
pub fn strip_derived_key_ids(project: &mut pm_model::Value) {
    use pm_model::Value;
    match project {
        Value::Object(m) => {
            if let Some(Value::Array(keys)) = m.get_mut("kf") {
                for key in keys.iter_mut() {
                    if let Value::Object(k) = key
                        && k.get("i")
                            .and_then(Value::as_str)
                            .is_some_and(is_derived_key_id)
                    {
                        k.remove("i");
                    }
                }
            }
            for (_, child) in m.iter_mut() {
                strip_derived_key_ids(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_derived_key_ids),
        _ => {}
    }
}

// ── legacy vertex channels ─────────────────────────────────────────────────
//
// A shape path stores its geometry in `vertices`; the open-time upgrade
// (`pm_eval::vector::migrate_project`) gives each one a `p.path` channel that
// snapshots the evaluated geometry, marked `legacyVertices`, so the timeline,
// inspector and evaluator address the path as a channel while the vertices
// stay the playback source. The same upgrade turns a non-default trim or
// repeater into a `d.shapeAnimators` record marked `legacyNative`. The
// shipped app writes neither, so both live for the session and are taken off
// whenever the project is written ([`without_legacy_vertex_channels`]): the
// file keeps main's form. A path an edit materialises loses its marker
// (`commands::channels::materialize`, `commands::vector::edit_path`), so its
// channel is real data and stays; so is an authored animator record.

/// A marker means the same thing on the parsed value and the revisioned tree.
fn legacy_marker(value: &impl JsonTree) -> bool {
    match value.view() {
        View::Bool(marked) => marked,
        View::Number(n) => n != 0.0 && !n.is_nan(),
        View::String(s) => !s.as_bytes().is_empty(),
        _ => false,
    }
}

fn is_legacy_vertex_channel(value: &impl JsonTree) -> bool {
    matches!(value.view(), View::Object(map)
        if map.get(b"legacyVertices".as_slice()).is_some_and(legacy_marker))
}

fn is_legacy_native_animator(value: &impl JsonTree) -> bool {
    matches!(value.view(), View::Object(map)
        if map.get(b"legacyNative".as_slice()).is_some_and(legacy_marker))
}

/// Takes every member the legacy-vertex upgrade wrote off a project value
/// (stored or canonical) about to be written.
pub fn strip_legacy_vertex_channels(project: &mut pm_model::Value) {
    use pm_model::Value;
    match project {
        Value::Object(m) => {
            if m.get("path").is_some_and(is_legacy_vertex_channel) {
                m.remove("path");
            }
            let edited = m.contains_key("shapeStackEdited");
            if let Some(Value::Array(records)) = m.get_mut("shapeAnimators") {
                // An untouched stack is all the open's: the member goes and the
                // next open derives the records again from the path's legacy
                // trim and repeater fields. Once a person edits the stack every
                // record is theirs — the open derives records only when the
                // member is absent, so they stay and lose the marker only.
                let untouched = !edited && records.iter().all(is_legacy_native_animator);
                if untouched {
                    m.remove("shapeAnimators");
                } else {
                    for record in records.iter_mut() {
                        if let Value::Object(record) = record {
                            record.remove("legacyNative");
                        }
                    }
                }
            }
            for (_, child) in m.iter_mut() {
                strip_legacy_vertex_channels(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_legacy_vertex_channels),
        _ => {}
    }
}

/// Takes the open's markers off a value, leaving whatever they are on. A
/// history entry records a channel or a stack whole, and marks a step whose
/// value is the state at capture time; the file keeps main's form, so the
/// saved copy keeps no marker. The value stays: an undo restores the state it
/// recorded, and a marker only means "recompute from the legacy source".
pub fn strip_derived_markers(value: &mut pm_model::Value) {
    use pm_model::Value;
    match value {
        Value::Object(map) => {
            map.remove("legacyVertices");
            map.remove("legacyNative");
            for (_, child) in map.iter_mut() {
                strip_derived_markers(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_derived_markers),
        _ => {}
    }
}

/// Saving needs both the journal base (legacy channels removed) and
/// the on-disk form (derived key ids removed too). Collect the two sets
/// of leaf deletes together. A discarded channel needs no further edits.
#[derive(Default)]
struct FileEdits {
    legacy: Vec<Patch>,
    ids: Vec<Patch>,
}

#[derive(Clone, Copy, PartialEq)]
enum Remove {
    Legacy,
    KeyIds,
    Both,
}

impl FileEdits {
    fn collect(document: &Document, remove: Remove) -> Self {
        let mut edits = Self::default();
        if let Some(root) = document.root() {
            edits.visit(root, &mut Vec::new(), remove);
        }
        edits
    }

    fn visit(&mut self, node: &Node, path: &mut Vec<PathPart>, remove: Remove) {
        match node.kind() {
            NodeKind::Object(map) => {
                for (name, child) in map.iter() {
                    if !matches!(child.kind(), NodeKind::Object(_) | NodeKind::Array(_)) {
                        continue;
                    }
                    path.push(name.clone().into());
                    let discard = match (name.as_bytes(), child.kind()) {
                        (b"path", _) if remove != Remove::KeyIds => is_legacy_vertex_channel(child),
                        (b"shapeAnimators", NodeKind::Array(records))
                            if remove != Remove::KeyIds =>
                        {
                            // Only an untouched stack can be re-derived on open.
                            // An edited or mixed stack keeps all cards and loses
                            // just their derived markers.
                            let untouched = !map.contains_key(b"shapeStackEdited".as_slice())
                                && records.iter().all(is_legacy_native_animator);
                            if !untouched {
                                for (i, _) in records
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, r)| is_legacy_native_animator(*r))
                                {
                                    self.legacy.push(delete_field(path, i, "legacyNative"));
                                }
                            }
                            untouched
                        }
                        (b"kf", NodeKind::Array(keys)) if remove != Remove::Legacy => {
                            for (i, key) in keys.iter().enumerate() {
                                if key
                                    .get("i")
                                    .and_then(Node::as_str)
                                    .is_some_and(is_derived_key_id)
                                {
                                    self.ids.push(delete_field(path, i, "i"));
                                }
                            }
                            false
                        }
                        _ => false,
                    };
                    if discard {
                        self.legacy.push(Patch::delete(path.clone()));
                    } else {
                        self.visit(child, path, remove);
                    }
                    path.pop();
                }
            }
            NodeKind::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    if matches!(child.kind(), NodeKind::Object(_) | NodeKind::Array(_)) {
                        path.push(i.into());
                        self.visit(child, path, remove);
                        path.pop();
                    }
                }
            }
            _ => {}
        }
    }
}

fn delete_field(path: &[PathPart], index: usize, field: &str) -> Patch {
    let mut at = Vec::with_capacity(path.len() + 2);
    at.extend_from_slice(path);
    at.extend([index.into(), field.into()]);
    Patch::delete(at)
}

/// Return no replacement when the original (including its digest) can be shared.
fn stripped(
    document: &Document,
    patches: &[Patch],
    fallback: fn(&mut pm_model::Value),
) -> Option<Document> {
    if patches.is_empty() {
        return None;
    }
    let root = document.root()?;
    let mut copy = Document::from_root(Some(root.clone()), document.revision());
    if copy.apply(patches).is_err() {
        let mut value = root.to_value();
        fallback(&mut value);
        copy = Document::new(Some(value), document.revision());
    }
    Some(copy)
}

fn legacy_stripped(document: &Document) -> Option<Document> {
    let edits = FileEdits::collect(document, Remove::Legacy);
    stripped(document, &edits.legacy, strip_legacy_vertex_channels)
}

/// Leave authored channels and animator records intact.
pub fn without_legacy_vertex_channels(document: &Arc<Document>) -> Arc<Document> {
    legacy_stripped(document).map_or_else(|| document.clone(), Arc::new)
}

/// [`without_legacy_vertex_channels`] for a document the caller borrows.
pub fn legacy_vertex_channels_stripped(document: &Document) -> Document {
    legacy_stripped(document).unwrap_or_else(|| document.clone())
}

/// The document without its [`derived_key_id`]s, for a save.
pub fn without_derived_key_ids(document: &Arc<Document>) -> Arc<Document> {
    let edits = FileEdits::collect(document, Remove::KeyIds);
    stripped(document, &edits.ids, strip_derived_key_ids).map_or_else(|| document.clone(), Arc::new)
}

/// The journal base and the form saved on disk, from a single walk.
fn save_forms(document: &Arc<Document>) -> (Arc<Document>, Arc<Document>) {
    let edits = FileEdits::collect(document, Remove::Both);
    let base = stripped(document, &edits.legacy, strip_legacy_vertex_channels)
        .map_or_else(|| document.clone(), Arc::new);
    let written =
        stripped(&base, &edits.ids, strip_derived_key_ids).map_or_else(|| base.clone(), Arc::new);
    (base, written)
}

/// The document as a save writes it, without derived channels or key ids.
pub fn written_form(document: &Arc<Document>) -> Arc<Document> {
    save_forms(document).1
}

/// The saved document and the two identities checked for recovery. The
/// reopened hash differs when a derived key has moved since it was named.
pub(crate) fn save_identity(document: &Arc<Document>) -> (Arc<Document>, Option<String>, String) {
    let (base, written) = save_forms(document);
    let reopened = hash_reopened_stripped(&written);
    let actual = base.canonical_hash().unwrap_or_default();
    (written, reopened, actual)
}

pub(crate) fn identity(document: &Arc<Document>) -> (Option<String>, String) {
    let (_, reopened, actual) = save_identity(document);
    (reopened, actual)
}

/// Journal bases exclude channels reconstructed from legacy vertices.
pub fn file_hash(document: &Document) -> String {
    legacy_stripped(document)
        .as_ref()
        .unwrap_or(document)
        .canonical_hash()
        .unwrap_or_default()
}

#[test]
fn naming_a_full_stack_matches_per_layer_repairs_in_order() {
    use pm_model::{Op, Value};
    let rows = |count: usize| {
        Value::Array(
            (0..count)
                .map(|i| {
                    pm_model::json!({"id": (format!("L{i}")), "effects": [
                        {"id": "fx", "x":{"kf":[{"i":"~C~L~path~1"},{"i":"~C~L~path~1"},{}]}}
                    ]})
                })
                .collect(),
        )
    };
    let root = Node::from_value(
        pm_model::json!({"layers": (rows(129)),"comps":{"C":{"layers": (rows(41))}}}),
        1,
    );
    let mut expected = Vec::new();
    for (base, count) in [
        (vec!["layers".into()], 129),
        (vec!["comps".into(), "C".into(), "layers".into()], 41),
    ] {
        for index in 0..count {
            let mut path = base.clone();
            path.push(PathPart::Index(index as f64));
            expected.extend(naming_ops(&root, Some(&[Op::Leaf(Patch::delete(path))])));
        }
    }
    assert_eq!(expected.len(), 340);
    assert_eq!(naming_ops(&root, None), expected);
}

#[test]
fn batch_lock_filter_matches_individual_lookups_with_cycles_and_repeated_ids() {
    let root = Node::from_value(
        pm_model::json::parse(
            r#"{"layers":[
        {"id":"child","group":"a"},
        {"id":"a","type":"group","group":"b"},
        {"id":"b","type":"group","group":"a","lock":true},
        {"id":"free","group":"missing"},
        {"id":"free","lock":true},
        {"id":"child"}
    ]}"#,
        )
        .unwrap(),
        0,
    );
    let id = |layer: &Node| layer.get("id").unwrap().as_str().unwrap().to_owned();
    let expected: Vec<_> = layers_of(&root)
        .filter(|l| !is_locked(&root, &find_layer(&root, &id(l)).unwrap()))
        .map(id)
        .collect();
    assert_eq!(expected, ["free", "free"]);
    assert_eq!(unlocked_layers(&root).map(id).collect::<Vec<_>>(), expected);
}

#[cfg(test)]
mod legacy_channel_tests {
    use super::*;
    use pm_model::json::parse;

    fn layer(project: &pm_model::Value) -> Option<&pm_model::Value> {
        project
            .get("layers")
            .and_then(|l| l.as_array())
            .and_then(|l| l.first())
    }

    fn records(project: &pm_model::Value) -> Option<Vec<pm_model::Value>> {
        layer(project)
            .and_then(|l| l.get("d"))
            .and_then(|d| d.get("shapeAnimators"))
            .and_then(|a| a.as_array())
            .cloned()
    }

    /// A save leaves the file as main wrote it: what the open-time upgrade
    /// added goes, an edit's own channel and the shape conversion's stay.
    #[test]
    fn what_the_legacy_vertex_upgrade_added_is_not_written() {
        let mut project = parse(
            r##"{"id":"P","compId":"C","w":10,"h":10,"fps":30,"dur":4,"assets":{},
            "layers":[{"id":"L","d":{"paths":[{"id":"legacy","vertices":[{"id":"v0","p":{"x":{"v":1,"kf":[],"expr":null}}}],"p":{"path":{"v":{"contours":[]},
            "kf":[],"expr":null,"legacyVertices":true}}},
            {"id":"edited","p":{"path":{"v":{"contours":[]},"kf":[],"expr":null}}},
            {"id":"converted","p":{"path":{"v":{"contours":[]},
            "kf":[],"expr":null,"legacyShape":true}}}]},
            "masks":[{"id":"m","path":{"p":{"path":{"v":{"contours":[]},
            "kf":[],"expr":null,"legacyVertices":true}}}}]}]}"##,
        )
        .unwrap();
        let channel = |project: &pm_model::Value, i: usize| {
            layer(project)
                .and_then(|l| l.get("d"))
                .and_then(|d| d.get("paths"))
                .and_then(|p| p.as_array())
                .and_then(|p| p.get(i))
                .and_then(|p| p.get("p"))
                .and_then(|p| p.get("path"))
                .cloned()
        };
        strip_legacy_vertex_channels(&mut project);
        assert!(
            channel(&project, 0).is_none(),
            "the upgrade's channel is not written"
        );
        assert!(
            channel(&project, 1).is_some(),
            "an edit's channel is written"
        );
        assert!(
            channel(&project, 2).is_some(),
            "the shape conversion's channel is written"
        );
        let mask = layer(&project)
            .and_then(|l| l.get("masks"))
            .and_then(|m| m.as_array())
            .and_then(|m| m.first())
            .and_then(|m| m.get("path"))
            .and_then(|p| p.get("p"));
        assert!(
            mask.is_some_and(|p| p.get("path").is_none()),
            "a mask's upgraded channel goes and its path record stays"
        );
        let vertices = layer(&project)
            .and_then(|l| l.get("d"))
            .and_then(|d| d.get("paths"))
            .and_then(|p| p.as_array())
            .and_then(|p| p.first())
            .and_then(|p| p.get("vertices"));
        assert!(vertices.is_some(), "the vertices the upgrade reads stay");
    }

    /// The stack: an untouched one is the open's and the member goes; a stack
    /// a person edited keeps every card, marked ones losing only the marker,
    /// because the open derives records only when the member is absent.
    #[test]
    fn a_stack_keeps_the_cards_a_person_kept() {
        let untouched = r##"{"layers":[{"id":"L","d":{"shapeAnimators":[
            {"id":"legacy-g.trim","legacyNative":true},
            {"id":"legacy-g.repeater","legacyNative":true}]}}]}"##;
        let mut project = parse(untouched).unwrap();
        strip_legacy_vertex_channels(&mut project);
        assert!(
            records(&project).is_none(),
            "an untouched stack is not written"
        );

        let mut edited = parse(untouched).unwrap();
        let pm_model::Value::Object(root) = &mut edited else {
            unreachable!("an object")
        };
        let Some(pm_model::Value::Array(layers)) = root.get_mut("layers") else {
            unreachable!("layers")
        };
        let pm_model::Value::Object(layer) = &mut layers[0] else {
            unreachable!("a layer")
        };
        let Some(pm_model::Value::Object(d)) = layer.get_mut("d") else {
            unreachable!("d")
        };
        d.insert("shapeStackEdited", pm_model::Value::Bool(true));
        strip_legacy_vertex_channels(&mut edited);
        let kept = records(&edited).expect("an edited stack keeps its cards");
        assert_eq!(kept.len(), 2, "both cards stay");
        assert!(
            kept.iter().all(|r| r.get("legacyNative").is_none()),
            "the kept cards are the person's"
        );

        let empty_edited =
            parse(r##"{"layers":[{"id":"L","d":{"shapeStackEdited":true,"shapeAnimators":[]}}]}"##)
                .unwrap();
        let mut empty_edited = empty_edited;
        strip_legacy_vertex_channels(&mut empty_edited);
        assert_eq!(
            records(&empty_edited).map(|r| r.len()),
            Some(0),
            "an edited stack keeps its empty list"
        );
    }
}

#[cfg(test)]
mod written_form_tests {
    use super::*;
    use pm_model::json::parse;

    #[test]
    fn unmodified_file_forms_share_the_document_and_its_cached_digest() {
        let doc = Arc::new(Document::new(
            Some(parse(r#"{"p":{"kf":[{"i":"authored"}]}}"#).unwrap()),
            1,
        ));
        let (written, reopened, hash) = save_identity(&doc);
        assert!(Arc::ptr_eq(&doc, &written));
        assert_eq!(reopened, None);
        assert_eq!(doc.canonical_hash().as_deref(), Some(hash.as_str()));
    }

    fn written(project: &pm_model::Value) -> pm_model::Value {
        let document = Document::new(Some(project.clone()), 1);
        without_legacy_vertex_channels(&Arc::new(document))
            .to_value()
            .unwrap_or(pm_model::Value::Null)
    }

    fn files(project: &pm_model::Value) -> Option<pm_model::Value> {
        project
            .get("layers")
            .and_then(|l| l.as_array())
            .and_then(|l| l.first())
            .and_then(|l| l.get("d"))
            .and_then(|d| d.get("shapeAnimators"))
            .and_then(|a| a.as_array())
            .cloned()
            .map(pm_model::Value::Array)
    }

    /// The save's own walk over a project carrying both the open's members
    /// and a person's: the channel and stack the open derived go, the ones an
    /// edit made stay.
    #[test]
    fn a_written_form_keeps_what_a_person_made() {
        let project = parse(
            r##"{"id":"P","compId":"C","assets":{},"layers":[{"id":"L","d":{
                "paths":[{"id":"g","vertices":[{"id":"v0","p":{"x":{"v":0,"kf":[],"expr":null}}}],
                          "p":{"path":{"v":{"contours":[]},"kf":[],"expr":null,"legacyVertices":true}}}],
                "shapeAnimators":[{"id":"legacy-g.trim","kind":"trim","pathId":"g","legacyNative":true},
                                  {"id":"authored","kind":"trim","pathId":"g"}]}}]}"##,
        )
        .unwrap();
        let out = written(&project);
        let path = out
            .get("layers")
            .and_then(|l| l.as_array())
            .and_then(|l| l.first())
            .and_then(|l| l.get("d"))
            .and_then(|d| d.get("paths"))
            .and_then(|p| p.as_array())
            .and_then(|p| p.first())
            .and_then(|p| p.get("p"))
            .and_then(|p| p.get("path"));
        assert!(path.is_none(), "the derived channel goes");
        let kept = files(&out).expect("a mixed stack is written");
        let ids: Vec<&str> = kept
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get("id").and_then(pm_model::Value::as_str))
            .collect();
        assert_eq!(
            ids,
            ["legacy-g.trim", "authored"],
            "both cards stay: the open does not re-derive a card it kept one of"
        );
        assert!(
            kept.as_array().unwrap()[0].get("legacyNative").is_none(),
            "the kept derived card is the person's"
        );
    }

    /// Removing the last card marks the stack edited, and the empty list is
    /// written: the open must not re-derive the card.
    #[test]
    fn an_edited_stack_keeps_its_empty_list() {
        let removed = parse(
            r##"{"layers":[{"id":"L","d":{"shapeStackEdited":true,"shapeAnimators":[],
                "paths":[{"id":"g","p":{"closed":{"v":true,"kf":[],"expr":null}}}],
                "trimStart":{"v":10,"kf":[],"expr":null}}}]}"##,
        )
        .unwrap();
        let out = written(&removed);
        assert!(
            files(&out).is_some_and(|a| a.as_array().is_some_and(Vec::is_empty)),
            "an edited stack keeps its empty list"
        );
    }
}

#[cfg(test)]
mod derived_key_tests {
    use super::*;
    use pm_model::json::parse;

    /// A recovery base names keys as a reopen does: the hash of a session
    /// whose keys stayed put equals a reopen's; once a key moved it differs.
    #[test]
    fn a_reopened_hash_matches_a_reopen() {
        let stored = parse(
            r##"{"id":"P","compId":"C","w":10,"h":10,"fps":30,"dur":4,"assets":{},"comps":{"D":{"id":"D","layers":[{"id":"M","p":{"x":{"v":0,"kf":[{"t":0,"v":1},{"t":1,"v":2,"i":"k"}]}}}]}},
            "layers":[{"id":"L","d":{"paths":[{"id":"o","vertices":[{"id":"v0","p":{"x":{"v":0,"kf":[{"t":0,"v":0},{"t":1,"v":1},{"t":2,"v":2}]}}},{"p":{"y":{"v":0,"kf":[{"t":0,"v":0,"i":"~C~L~d.paths.o.vertices.1.p.y~0"},{"t":1,"v":1}]}}}]}]}}]}"##,
        )
        .unwrap();
        let reopen =
            |v: &pm_model::Value| Arc::new(Document::new(Some(to_canonical(v.clone())), 1));
        let session = reopen(&stored);
        assert_eq!(
            identity(&session).0,
            session.canonical_hash(),
            "nothing moved: the session is what a reopen reads"
        );
        // Move the first vertex key to the end, as an edit would.
        let mut moved = session.root().unwrap().to_value();
        fn at<'a>(v: &'a mut pm_model::Value, path: &[&str]) -> &'a mut pm_model::Value {
            path.iter().fold(v, |v, step| match step.parse::<usize>() {
                Ok(i) => &mut v.as_array_mut().unwrap()[i],
                Err(_) => v.as_object_mut().unwrap().get_mut(step).unwrap(),
            })
        }
        let kf = at(
            &mut moved,
            &[
                "comps", "C", "layers", "0", "d", "paths", "0", "vertices", "0", "p", "x", "kf",
            ],
        )
        .as_array_mut()
        .unwrap();
        let first = kf.remove(0);
        kf.push(first);
        let moved = Arc::new(Document::new(Some(moved), 2));
        let written = without_derived_key_ids(&moved);
        let read_back = reopen(&written.root().unwrap().to_value());
        assert_eq!(identity(&moved).0, read_back.canonical_hash());
        assert_ne!(identity(&moved).0, moved.canonical_hash());
    }
}

#[cfg(test)]
mod new_project_output_tests {
    use super::*;
    use pm_protocol::color::ProjectOutput;

    /// A project created with each Output reads back as that Output, as
    /// Settings › Project › Color › Output would have set it.
    #[test]
    fn each_output_writes_the_fields_settings_reads() {
        for output in ProjectOutput::ALL {
            let mut value = serde_json::json!({"id":"P","w":16,"h":16,"fps":30,"dur":1});
            set_new_project_output(&mut value, output, 2000.).unwrap();
            let root = pm_model::json::parse(&value.to_string()).unwrap();
            let node = Document::new(Some(to_canonical(root)), 1);
            assert_eq!(project_output(node.root().unwrap()), output);
            if output.hdr() {
                assert_eq!(value["color"]["masteringPeak"], 2000.);
                assert_eq!(value["colorDepth"], 32);
            } else {
                assert!(value.get("color").is_none() && value.get("colorDepth").is_none());
            }
        }
        let mut value = serde_json::json!({});
        assert!(set_new_project_output(&mut value, ProjectOutput::Pq, 100.).is_err());
        assert!(set_new_project_output(&mut value, ProjectOutput::Sdr, 100.).is_ok());
    }
}
