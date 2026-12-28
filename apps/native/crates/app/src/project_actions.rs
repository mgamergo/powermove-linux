//! Shared Project-panel actions whose presenters are platform-specific.

use crate::seams::alert::{Alert, Button};

/// Delete Media confirmation exactly as macOS asks it. Linux presents this
/// through `AlertHost`; macOS keeps its native presenter.
pub(crate) fn delete_media_alert(
    name: Option<&str>,
    count: usize,
    references: usize,
) -> Alert<bool> {
    let (title, detail, action) = if references == 0 {
        let items = if count == 1 { "item" } else { "items" };
        (
            format!("Remove {count} unused {items} from the project?"),
            "Files on disk aren't deleted.".into(),
            "Remove",
        )
    } else {
        let (title, detail) = delete_media_question(name, count, references);
        (title, detail, "Delete")
    };
    Alert::new(
        title,
        detail,
        vec![
            Button::new(action, true).default().destructive(),
            Button::new("Cancel", false).cancel(),
        ],
    )
}

/// v1's Delete Media question: one item by name, several by count, and how
/// many layers go with them.
pub(crate) fn delete_media_question(
    name: Option<&str>,
    count: usize,
    references: usize,
) -> (String, String) {
    match name {
        Some(name) => (
            format!("Delete “{name}”?"),
            format!(
                "This also removes {references} {} this media. You can undo this.",
                if references == 1 {
                    "layer that uses"
                } else {
                    "layers that use"
                }
            ),
        ),
        None => (
            format!("Delete {count} media files?"),
            "This also removes layers that use the selected media. You can undo this.".into(),
        ),
    }
}

/// The kernel request the Delete undo toast sends. The document/revision pair
/// is the reducer's truthfulness boundary: a stale undo does not rewrite the
/// project the person is looking at.
pub(crate) fn delete_undo_request(owner: &pm_panel_media::Stamp) -> pm_kernel::Request {
    pm_kernel::Request::new(pm_kernel::Caller::native(), pm_kernel::HistoryCall::Undo)
        .with_document(owner.document)
        .outside_revision(owner.revision)
}

/// The files a project-media preview shows for a pressed item: the whole
/// selection when it holds that item, else that item; each asset's original,
/// an image sequence as its first frame.
pub(crate) fn preview_files(
    selection: &[String],
    pressed: &str,
    originals: &std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Vec<(String, std::path::PathBuf)> {
    let ids: Vec<&str> = if selection.iter().any(|s| s == pressed) {
        selection.iter().map(String::as_str).collect()
    } else {
        vec![pressed]
    };
    ids.into_iter()
        .filter_map(|id| Some((id, originals.get(id)?)))
        .map(|(id, path)| {
            let file = match pm_media::image::sequence::Manifest::read(path) {
                Ok(Some(sequence)) => (sequence.first..=sequence.last)
                    .map(|n| sequence.file(n))
                    .find(|f| f.is_file())
                    .unwrap_or_else(|| path.clone()),
                _ => path.clone(),
            };
            (id.to_owned(), file)
        })
        .collect()
}

/// The open project's asset names, by id (what the Project shows).
pub(crate) fn asset_names(
    published: &pm_kernel::Published,
) -> std::collections::HashMap<String, String> {
    let Some(pm_model::doc::NodeKind::Object(assets)) = published
        .snapshot
        .root()
        .and_then(|root| root.get("assets"))
        .map(|assets| assets.kind())
    else {
        return Default::default();
    };
    assets
        .iter()
        .filter_map(|(id, record)| {
            let name = record.get("name")?.as_str()?.to_owned();
            Some((id.as_str()?.to_owned(), name))
        })
        .collect()
}

/// What a request can name in the project, by section: the open composition's
/// layers from the top, the compositions, then the media. A name shared
/// within a section is listed once.
pub(crate) fn project_names(
    published: &pm_kernel::Published,
    assets: &std::collections::HashMap<String, String>,
) -> Vec<(&'static str, String)> {
    let mut names: Vec<_> = published
        .snapshot
        .layers(None)
        .into_iter()
        .map(|layer| ("Layers", layer.name))
        .collect();
    if let Some(pm_model::doc::NodeKind::Object(comps)) =
        published.snapshot.root().and_then(|r| r.get("comps")).map(|c| c.kind())
    {
        names.extend(comps.iter().filter_map(|(_, comp)| {
            Some(("Compositions", comp.get("name")?.to_value().as_str()?.to_owned()))
        }));
    }
    let mut media: Vec<_> = assets.values().map(|name| ("Media", name.clone())).collect();
    media.sort_by_cached_key(|(_, name)| name.to_lowercase());
    names.extend(media);
    let mut listed = std::collections::HashSet::new();
    names.retain(|entry| !entry.1.trim().is_empty() && listed.insert(entry.clone()));
    names
}

/// Reveal is one PlatformIo operation so tests can substitute a fake backend
/// instead of reaching the desktop file manager.
pub(crate) fn reveal(io: &impl crate::platform::PlatformIo, path: &std::path::Path) {
    io.reveal(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_alert_matches_the_macos_question() {
        let unused = delete_media_alert(None, 2, 0);
        assert_eq!(unused.message, "Remove 2 unused items from the project?");
        assert_eq!(unused.informative, "Files on disk aren't deleted.");
        assert!(unused.buttons[0].destructive);
        assert_eq!(unused.buttons[1].key, crate::seams::alert::Key::Escape);
        assert_eq!(
            delete_media_question(Some("Sky.png"), 1, 3),
            (
                "Delete “Sky.png”?".into(),
                "This also removes 3 layers that use this media. You can undo this.".into()
            )
        );
    }

    #[test]
    fn delete_undo_request_is_scoped_to_the_delete_publication() {
        let owner = pm_panel_media::Stamp {
            project: "project".into(),
            document: 42,
            revision: 9,
        };
        let request = delete_undo_request(&owner);
        assert!(matches!(
            request.call,
            pm_kernel::Call::History(pm_kernel::HistoryCall::Undo)
        ));
        assert_eq!(request.expected_document, Some(42));
        assert_eq!(request.outside_revision, Some(9));
    }

    #[test]
    fn preview_shows_the_selections_originals() {
        let originals: std::collections::BTreeMap<String, std::path::PathBuf> = [
            ("a".to_owned(), "/m/a.mov".into()),
            ("b".to_owned(), "/m/b.png".into()),
        ]
        .into();
        let selection = ["b".to_owned(), "c".to_owned(), "a".to_owned()];
        assert_eq!(
            preview_files(&selection, "a", &originals),
            [
                ("b".to_owned(), std::path::PathBuf::from("/m/b.png")),
                ("a".to_owned(), "/m/a.mov".into())
            ]
        );
        assert_eq!(
            preview_files(&["b".into()], "a", &originals),
            [("a".to_owned(), std::path::PathBuf::from("/m/a.mov"))]
        );
    }
}
