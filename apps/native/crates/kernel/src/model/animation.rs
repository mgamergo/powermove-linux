//! Project-wide keyframe and expression searches. Unchanged layers share
//! their object allocation between a planning copy, a commit and the next
//! edit. Keep only weak identities and key fingerprints for the most recent
//! search on this thread. A hash hit is always checked against the real keys.
use pm_model::{Node, NodeKind, json::ObjectMap};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, Weak},
};

fn fingerprint(id: &str) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

#[derive(Default)]
struct Summary {
    owner: Weak<ObjectMap<Node>>,
    ids: Box<[u64]>,
    expression: bool,
}

impl Summary {
    fn read(node: &Node) -> Self {
        let mut ids = Vec::new();
        super::visit_keys(node, &mut |id| ids.push(fingerprint(id)));
        ids.sort_unstable();
        let owner = match node.kind() {
            NodeKind::Object(fields) => Arc::downgrade(fields),
            _ => Weak::new(),
        };
        Self {
            owner,
            ids: ids.into(),
            expression: super::holds_expression(node),
        }
    }
}

thread_local! {
    static LAST: RefCell<Vec<Summary>> = const { RefCell::new(Vec::new()) };
}

fn identity(layer: &Node) -> Option<*const ObjectMap<Node>> {
    match layer.kind() {
        NodeKind::Object(fields) => Some(Arc::as_ptr(fields)),
        _ => None,
    }
}

fn search<T>(layers: &[&Node], inspect: impl Fn(&Summary) -> T) -> Vec<T> {
    LAST.with_borrow_mut(|last| {
        // Most edits leave every other layer in place. Only displaced rows
        // need a lookup table, including rows moved across compositions.
        let mut moved = HashMap::new();
        let mut missing = Vec::new();
        for (i, old) in last.iter_mut().enumerate() {
            if let Some(layer) = layers.get(i) {
                if identity(layer) == Some(old.owner.as_ptr()) {
                    continue;
                }
                missing.push(i);
            }
            if old.owner.strong_count() != 0 {
                moved.insert(old.owner.as_ptr(), std::mem::take(old));
            }
        }
        missing.extend(last.len()..layers.len());
        last.resize_with(layers.len(), Summary::default);
        if last.capacity() > layers.len().saturating_mul(4) {
            last.shrink_to_fit();
        }
        if !moved.is_empty() {
            missing.retain(|&i| {
                if let Some(hit) = identity(layers[i]).and_then(|id| moved.remove(&id)) {
                    last[i] = hit;
                    return false;
                }
                true
            });
        }
        let fresh = pm_model::parallel::map(missing.len(), |i| Summary::read(layers[missing[i]]));
        for (i, summary) in missing.into_iter().zip(fresh) {
            last[i] = summary;
        }
        last.iter().map(inspect).collect()
    })
}

pub(crate) fn holding_keys(layers: &[&Node], ids: &HashSet<&str>) -> Vec<usize> {
    let mut wanted: Vec<_> = ids.iter().map(|id| fingerprint(id)).collect();
    wanted.sort_unstable();
    let hits = search(layers, |summary| {
        let (mut a, mut b) = (wanted.as_slice(), summary.ids.as_ref());
        if a.len() > b.len() {
            std::mem::swap(&mut a, &mut b);
        }
        a.iter().any(|id| b.binary_search(id).is_ok())
    });
    let candidates: Vec<_> = hits
        .iter()
        .enumerate()
        .filter_map(|(i, &hit)| hit.then_some(i))
        .collect();
    let exact = pm_model::parallel::map(candidates.len(), |i| {
        super::count_keys(layers[candidates[i]], &|id| ids.contains(id))
    });
    let mut counts = vec![0; layers.len()];
    for (index, count) in candidates.into_iter().zip(exact) {
        counts[index] = count;
    }
    counts
}

pub(crate) fn expressions(layers: &[&Node]) -> Vec<bool> {
    search(layers, |summary| summary.expression)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(json: &str) -> Node {
        Node::parse_bytes(json.as_bytes(), 1).unwrap()
    }

    #[test]
    fn cached_queries_handle_duplicates_reorders_and_independent_same_revision_edits() {
        let a = layer(r#"{"id":"a","p":{"kf":[{"i":"k","expr":true},{"i":"k"}]}}"#);
        let b = layer(r#"{"id":"b","fx":[{"p":{"kf":[{"i":"k"},{"i":"x"}],"expr":"value"}}]}"#);
        let replaced = layer(r#"{"id":"a","p":{"kf":[{"i":"next"}],"expr":true}}"#);
        let shared = a.clone();
        let wanted = HashSet::from(["k"]);
        assert_eq!(holding_keys(&[&a, &b], &wanted), [2, 1]);
        assert_eq!(expressions(&[&b, &shared]), [true, false]);
        assert_eq!(holding_keys(&[&b, &replaced], &wanted), [1, 0]);
        assert_eq!(expressions(&[&replaced]), [true]);
        assert_eq!(holding_keys(&[&a, &b], &HashSet::from(["k", "x"])), [2, 2]);
    }

    #[test]
    fn mutations_do_not_keep_the_old_allocation_or_reuse_its_keys() {
        let mut a = layer(r#"{"p":{"kf":[{"i":"old"}]}}"#);
        assert_eq!(holding_keys(&[&a], &HashSet::from(["old"])), [1]);
        let NodeKind::Object(fields) = a.kind() else {
            unreachable!()
        };
        let previous = Arc::downgrade(fields);
        let patch = pm_model::patch::Patch::set(
            vec!["p".into(), "kf".into(), 0.into(), "i".into()],
            pm_model::Value::from("new"),
        );
        a.apply_patches(&[patch], 2).unwrap();
        assert!(previous.upgrade().is_none());
        assert_eq!(holding_keys(&[&a], &HashSet::from(["new"])), [1]);
        assert_eq!(holding_keys(&[&a], &HashSet::from(["old"])), [0]);
    }
}
