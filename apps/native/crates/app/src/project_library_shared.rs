//! Portable Home/library presentation helpers shared by the macOS surface and
//! the Linux compile closure. The GPUI Home surface itself is not wired here.

#[cfg(target_os = "macos")]
use crate::library_surface::model::Row;
#[cfg(not(target_os = "macos"))]
use crate::surfaces::library::model::Row;
use crate::surfaces::new_project::Format;
use serde_json::{Value, json};

/// Poster frame rendering capability. The concrete renderer remains platform
/// owned; Linux truthfully reports that no renderer exists before its engine
/// runtime seam instead of pretending a poster can be drawn.
#[derive(Clone)]
pub enum PosterCapability {
    #[cfg(target_os = "macos")]
    Available {
        renderer: Option<pm_compat_runner::FrameRenderer>,
        factory: Option<std::rc::Rc<dyn Fn(&str) -> Option<pm_compat_runner::FrameRenderer>>>,
    },
    Unavailable(&'static str),
}

impl PosterCapability {
    #[cfg(target_os = "macos")]
    pub fn available(
        renderer: Option<pm_compat_runner::FrameRenderer>,
        factory: Option<std::rc::Rc<dyn Fn(&str) -> Option<pm_compat_runner::FrameRenderer>>>,
    ) -> Self {
        Self::Available { renderer, factory }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn platform() -> Self {
        Self::Unavailable("poster rendering needs the Linux engine runtime seam")
    }

    pub fn unavailable_reason(&self) -> Option<&'static str> {
        match self {
            Self::Unavailable(reason) => Some(reason),
            #[cfg(target_os = "macos")]
            Self::Available { .. } => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn renderer(&self) -> Option<pm_compat_runner::FrameRenderer> {
        match self {
            Self::Available { renderer, .. } => renderer.clone(),
            Self::Unavailable(_) => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn factory(
        &self,
    ) -> Option<std::rc::Rc<dyn Fn(&str) -> Option<pm_compat_runner::FrameRenderer>>> {
        match self {
            Self::Available { factory, .. } => factory.clone(),
            Self::Unavailable(_) => None,
        }
    }
}

/// Each project whose name another shares, numbered among them from 2 in the
/// order of their ids (which never change, so an edit renumbers nothing);
/// the first keeps its name as it is.
pub(crate) fn numbers(rows: &[Row]) -> std::collections::HashMap<String, usize> {
    let mut alike: std::collections::HashMap<String, Vec<&str>> = Default::default();
    for row in rows {
        alike.entry(row.title()).or_default().push(&row.id);
    }
    let mut numbers = std::collections::HashMap::new();
    for mut ids in alike.into_values().filter(|ids| ids.len() > 1) {
        ids.sort_unstable();
        for (n, id) in ids.into_iter().enumerate().skip(1) {
            numbers.insert(id.to_owned(), n + 1);
        }
    }
    numbers
}

/// A card's title, `fits` characters at most. Cut at its end it would read
/// like another title cut there, so it keeps its start and its end and drops
/// the middle, which the others share.
pub(crate) fn fit_title(title: &str, titles: &[String], fits: usize) -> String {
    let chars: Vec<char> = title.chars().collect();
    if chars.len() <= fits {
        return title.to_owned();
    }
    let head: String = chars[..fits - 1].iter().collect();
    let alike = titles
        .iter()
        .any(|other| other != title && other.starts_with(&head));
    if !alike {
        return title.to_owned();
    }
    let keep = fits - 1;
    let start = keep / 4;
    let end = keep - start;
    format!(
        "{}…{}",
        chars[..start].iter().collect::<String>(),
        chars[chars.len() - end..].iter().collect::<String>()
    )
}

/// A moment as the host writes a short day and time.
pub(crate) fn exact_time(at_ms: i64) -> String {
    crate::seams::datetime::exact_time(at_ms)
}

/// The grid/list switch's segments: a symbol each, the name as its tip.
pub(crate) fn view_options() -> Vec<Value> {
    vec![
        json!({"label": "Grid", "symbol": "square.grid.2x2"}),
        json!({"label": "List", "symbol": "list.bullet"}),
    ]
}

/// The defaults of `createNewProjectForm`, for a window with no project.
pub fn default_format() -> Format {
    Format {
        width: 1920,
        height: 1080,
        fps: 30.,
        duration: 10.,
        background: "#09090A".into(),
    }
}

/// S018's `Current` seed: the open composition's format. A key the composition
/// doesn't author comes from the project, and a missing background from the
/// shipped default.
pub fn current_format(published: Option<&pm_kernel::Published>) -> Option<Format> {
    let snapshot = &published?.snapshot;
    let root = snapshot.root()?;
    let open = snapshot.open_comp();
    let comp = pm_kernel::model::comp_node(root, open.as_deref()).unwrap_or(root);
    let get = |key: &str| comp.get(key).or_else(|| root.get(key));
    let number = |key: &str| get(key).and_then(crate::node_number);
    Some(Format {
        width: number("w")? as u32,
        height: number("h")? as u32,
        fps: number("fps")?,
        duration: number("dur")?,
        background: get("bg")
            .and_then(crate::node_string)
            .map_or_else(|| default_format().background, str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::{Row, fit_title, numbers};

    fn row(id: &str, name: &str) -> Row {
        Row {
            id: id.into(),
            name: name.into(),
            modified_ms: None,
            deleted_ms: None,
            trashed: false,
            summary: None,
            file: None,
            edited: false,
            open: false,
        }
    }

    #[test]
    fn alike_names_are_numbered_and_others_are_not() {
        let rows = [
            row("Pd", "Run6 — Native"),
            row("Pb", "Run6 — Native — Native"),
            row("Pa", "Paper"),
            row("Pc", "Run6 — Native"),
            row("Pe", "Run6 — Native"),
        ];
        let n = numbers(&rows);
        assert_eq!(n.get("Pb"), None, "the first by id keeps its name");
        assert_eq!(
            (n.get("Pc"), n.get("Pd"), n.get("Pe")),
            (Some(&2), Some(&3), Some(&4))
        );
        assert_eq!(n.get("Pa"), None);
        let mut edited = rows.clone();
        edited.reverse();
        assert_eq!(
            numbers(&edited),
            n,
            "the order cards stand in changes nothing"
        );
    }

    #[test]
    fn titles_a_cut_makes_alike_keep_their_ends() {
        let titles: Vec<String> = [
            "Accept — Recovered — Native",
            "Accept — Recovered — Native — Native 3",
            "Accept — Recovered — Native 2",
            "Paper",
        ]
        .map(String::from)
        .to_vec();
        let a = fit_title(&titles[1], &titles, 20);
        let b = fit_title(&titles[2], &titles, 20);
        assert_ne!(a, b);
        assert!(a.ends_with("Native 3") && a.contains('…'), "{a}");
        assert!(b.ends_with("Native 2"), "{b}");
        assert_eq!(fit_title("Paper", &titles, 20), "Paper");
        let alone = ["A long title nobody else shares at all".to_owned()];
        assert_eq!(fit_title(&alone[0], &alone, 20), alone[0]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_posters_are_truthfully_unavailable() {
        assert!(
            super::PosterCapability::platform()
                .unavailable_reason()
                .is_some()
        );
    }
}
