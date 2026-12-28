//! Linux-only bundled SVGs for SF Symbol names used by panels that have no
//! entry in `icons.rs` (on macOS, AppKit supplies them via SF Symbols).
use crate::icons::Glyph;

fn g(svg: &'static str) -> Glyph {
    Glyph {
        svg,
        turns: 0,
        mirror: false,
        size: 1.,
        color: None,
        full_color: false,
    }
}

pub(crate) fn glyph(name: &str) -> Option<Glyph> {
    Some(match name {
        "chevron.up.chevron.down" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M4.5 6L8 2.5L11.5 6M4.5 10L8 13.5L11.5 10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "checkmark" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M3 8.5L6.5 12L13 4.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "checkmark.circle" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><circle cx="8" cy="8" r="5.75" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M5.5 8.25L7.25 10L10.75 6.25" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "checkmark.square.fill" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path fill-rule="evenodd" d="M4 2.25h8A1.75 1.75 0 0 1 13.75 4v8A1.75 1.75 0 0 1 12 13.75H4A1.75 1.75 0 0 1 2.25 12V4A1.75 1.75 0 0 1 4 2.25Zm7.28 4.03a.75.75 0 0 0-1.06-1.06L7 8.44 5.78 7.22a.75.75 0 0 0-1.06 1.06l1.75 1.75a.75.75 0 0 0 1.06 0l3.75-3.75Z" fill="currentColor"/></svg>"#,
        ),
        "text.alignleft" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M2.5 3.75h11M2.5 6.75h7.5M2.5 9.75h11M2.5 12.75h7.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        "text.aligncenter" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M2.5 3.75h11M4.25 6.75h7.5M2.5 9.75h11M4.25 12.75h7.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        "text.alignright" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M2.5 3.75h11M6 6.75h7.5M2.5 9.75h11M6 12.75h7.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        "square.on.square" | "doc.on.doc" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><rect x="5.5" y="5.5" width="7.75" height="7.75" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M10.5 5.5V4.25A1.5 1.5 0 0 0 9 2.75H4.25a1.5 1.5 0 0 0-1.5 1.5V9a1.5 1.5 0 0 0 1.5 1.5H5.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>"#,
        ),
        "doc.on.clipboard" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M6 3.25h4a.75.75 0 0 1 .75.75v.75h-5.5V4A.75.75 0 0 1 6 3.25Z" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M5.25 4H4.25A1.25 1.25 0 0 0 3 5.25v7.5A1.25 1.25 0 0 0 4.25 14h7.5A1.25 1.25 0 0 0 13 12.75v-7.5A1.25 1.25 0 0 0 11.75 4h-1" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>"#,
        ),
        "arrow.uturn.backward" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M5.5 3.5L2.75 6.25L5.5 9M3.25 6.25h6.25a3.5 3.5 0 1 1 0 7H6" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "arrow.uturn.forward" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M10.5 3.5L13.25 6.25L10.5 9M12.75 6.25H6.5a3.5 3.5 0 1 0 0 7H10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "bolt.fill" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M9.1 2L3.5 9h4.1l-.7 5L12.5 7H8.4l.7-5Z" fill="currentColor"/></svg>"#,
        ),
        "return" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M13 4v3.5a2 2 0 0 1-2 2H3.5M6.25 6.75L3.25 9.5l3 2.75" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "camera.filters" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><circle cx="8" cy="5.5" r="3" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="5.75" cy="9.75" r="3" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="10.25" cy="9.75" r="3" fill="none" stroke="currentColor" stroke-width="1.3"/></svg>"#,
        ),
        "sidebar.trailing" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><rect x="2.25" y="3" width="11.5" height="10" rx="1.75" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M10 3.25v9.5" fill="none" stroke="currentColor" stroke-width="1.4"/></svg>"#,
        ),
        "line.3.horizontal" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M3 4.5h10M3 8h10M3 11.5h10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        "list.bullet.indent" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M3 4.25h10M6 8h7M6 11.75h7" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><circle cx="3.5" cy="8" r="0.9" fill="currentColor"/><circle cx="3.5" cy="11.75" r="0.9" fill="currentColor"/></svg>"#,
        ),
        "cube" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M8 2.25L13 5.1v5.8L8 13.75L3 10.9V5.1L8 2.25ZM3.2 5.2L8 8l4.8-2.8M8 8v5.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>"#,
        ),
        "arrow.right" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M3 8h10M9.25 4.25L13 8l-3.75 3.75" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        "arrow.left.arrow.right" => g(
            r#"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M3 5.5h10M10.25 3L13 5.5L10.25 8M13 10.5H3M5.75 8L3 10.5L5.75 13" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        _ => return None,
    })
}
