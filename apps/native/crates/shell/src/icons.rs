//! Vendored glyphs (`icons/`, see its README): where one stands for an SF
//! Symbol of the same meaning, the app draws it instead, in the same place,
//! size and tint. Pierre's set (Apache-2.0) covers the general chrome, its
//! filled variant wherever it has one; glyphs it has no counterpart for are
//! drawn on the same grid in the same grammar (`icons/powermove`). SF Symbols
//! stay where AppKit itself draws the glyph inside a control (pop-up chevrons,
//! switches, menu marks, the window buttons) and for names not mapped here.
use resvg::{tiny_skia, usvg};
use std::{cell::RefCell, collections::HashMap};

/// A vendored glyph: its SVG (a 16 px grid; a wider one is fitted by its
/// longer side), how many quarter turns (clockwise) it is drawn at, whether
/// it is mirrored left to right first, and its size against the shared
/// `FILL` (1 for all but a glyph matched by eye to the SF Symbol it replaced),
/// and, for a product mark that keeps its own colour (0xRRGGBB), that colour
/// in place of the surface's tint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub svg: &'static str,
    pub turns: u8,
    pub mirror: bool,
    pub size: f32,
    pub color: Option<u32>,
    /// True when the SVG carries its own full-colour artwork (e.g. the
    /// Powermove app icon) rather than a single-ink template mask.
    pub full_color: bool,
}

macro_rules! pierre {
    ($name:literal) => {
        include_str!(concat!("../icons/pierre/Icon", $name, ".svg"))
    };
}
macro_rules! drawn {
    ($name:literal) => {
        include_str!(concat!("../icons/powermove/", $name, ".svg"))
    };
}

/// The vendored glyph that stands for SF Symbol `name`, if one does.
pub fn glyph(name: &str) -> Option<Glyph> {
    let g = |svg| Glyph {
        svg,
        turns: 0,
        mirror: false,
        size: 1.,
        color: None,
        full_color: false,
    };
    let turned = |svg, turns| Glyph { turns, ..g(svg) };
    Some(match name {
        // Home stands among SF Symbols in the toolbar: the filled house at
        // the optical size of the SF `house` it replaced (14 pt ink in a
        // 14 pt square, where the shared fill would make it 12.25 pt).
        "house" => Glyph {
            size: 16. / 14.,
            ..g(pierre!("HomeFill"))
        },
        "align.horizontal.left" => g(pierre!("AlignLeft")),
        "align.horizontal.center" => g(pierre!("AlignCenter")),
        "align.horizontal.right" => g(pierre!("AlignRight")),
        // The same three drawings turned a quarter: one family.
        "align.vertical.top" => turned(pierre!("AlignLeft"), 1),
        "align.vertical.center" => turned(pierre!("AlignCenter"), 1),
        "align.vertical.bottom" => turned(pierre!("AlignRight"), 1),
        "distribute.horizontal.center" => g(drawn!("distribute-horizontal")),
        "distribute.vertical.center" => turned(drawn!("distribute-horizontal"), 1),
        // Chrome.
        // Pierre's plus spans 10 of 16 px in a 1.5 px line: beside the
        // search glass it reads small and thin, so it is drawn full size.
        "plus" => g(drawn!("plus")),
        // The Agent composer's "+": the same plus in Pierre's 1.5 px line,
        // drawn large and light beside the draft.
        "composer.add" => g(drawn!("plus-thin")),
        // The composer's Comment: a comment pin's own shape, in the same
        // line as its "+".
        "composer.comment" => g(drawn!("comment")),
        // The composer's Send and Stop, inside their circle.
        "composer.send" => turned(pierre!("Arrow"), 1),
        "composer.stop" => g(drawn!("stop")),
        // The model chooser's one small chevron.
        "composer.chevron" => g(pierre!("ChevronSm")),
        // Provider marks beside the model's name. OpenAI's blossom
        // identifies ChatGPT and OpenAI, monochrome (as in Settings, see its
        // ATTRIBUTION); the Claude logo identifies Claude, Claude Code and
        // Anthropic keys, in its own colour (SVGL's file, unchanged, same
        // ATTRIBUTION); custom endpoints show Pierre's neutral sparkle.
        "provider.chatgpt" => Glyph {
            // The official file keeps clear space round the mark (about half
            // its square): drawn at the sparkle's size.
            size: 2.,
            ..g(include_str!(
                "../../app/assets/settings-agent-icons/openai-blossom.svg"
            ))
        },
        "provider.claude" | "provider.anthropic" => Glyph {
            color: Some(0xD97757),
            ..g(include_str!(
                "../../app/assets/settings-agent-icons/claude-ai-icon.svg"
            ))
        },
        "provider.compatible" => g(pierre!("Sparkle")),
        // Powermove Aerolite: the app's own icon, drawn in full colour.
        "provider.powermove" => Glyph {
            full_color: true,
            ..g(drawn!("powermove"))
        },
        "minus" => g(pierre!("Minus")),
        "xmark" => g(pierre!("X")),
        "ellipsis" => g(pierre!("Ellipsis")),
        "eyedropper" => g(drawn!("eyedropper")),
        // A value's own Copy, beside other glyphs of this set.
        // It alone fills its whole grid: drawn as large as they read.
        "value.copy" => Glyph {
            svg: pierre!("Copy"),
            turns: 0,
            mirror: false,
            size: 0.8,
            color: None,
            full_color: false,
        },
        "magnifyingglass" => g(pierre!("Search")),
        "gearshape" => g(pierre!("GearFill")),
        "sparkles" => g(pierre!("Sparkles")),
        "square.grid.2x2" => g(drawn!("grid")),
        "trash" => g(drawn!("trash")),
        "clock.fill" => g(drawn!("recents")),
        "basket.fill" => g(drawn!("store")),
        "person.crop.circle.fill" => g(drawn!("account")),
        "folder" | "folder.fill" | "finder" => g(pierre!("Folder")),
        "list.bullet" => g(pierre!("ListUnordered")),
        "link" => g(pierre!("Link")),
        "icloud.and.arrow.down" => g(pierre!("Download")),
        "exclamationmark.triangle.fill" => g(pierre!("CiWarningFill")),
        "arrow.clockwise" => g(pierre!("Reload")),
        "arrow.counterclockwise" => Glyph {
            mirror: true,
            ..g(pierre!("Reload"))
        },
        // Pierre's chevron points down; the others are it turned.
        "chevron.down" => g(pierre!("Chevron")),
        "chevron.left" => turned(pierre!("Chevron"), 1),
        "chevron.up" => turned(pierre!("Chevron"), 2),
        "chevron.right" => turned(pierre!("Chevron"), 3),
        // Tools (the toolbar's segments and the Shape tool's kinds).
        "cursorarrow" => g(pierre!("Cursor")),
        "crop.rotate" => g(pierre!("Reload")),
        "scope" => g(drawn!("anchor")),
        "square.on.circle" => g(drawn!("shape")),
        // The Pen tool draws paths: a nib, not Pierre's pencil (rename).
        "pencil.tip" => g(drawn!("pen")),
        "vector.bend" => g(drawn!("bend")),
        "scissors" => g(drawn!("cut")),
        "textformat" => g(pierre!("Type")),
        // The timeline's edit tools (the toolbar's Select segment): Selection is the
        // toolbar's arrow; Split is a razor blade; the trim tools (Roll,
        // Ripple, Slip, Slide) share an edit line with a handle each side.
        "timeline.blade" => g(drawn!("blade")),
        "timeline.trim" => g(drawn!("trim")),
        "square" | "square.fill" => g(drawn!("rectangle")),
        "app" => g(pierre!("Squircle")),
        "circle" => g(pierre!("CircleFill")),
        "hexagon" => g(drawn!("hexagon")),
        "star" => g(pierre!("StarFill")),
        // Timeline rows: switches and transport.
        "eye" => g(pierre!("Eye")),
        "eye.slash" => g(pierre!("EyeSlash")),
        "lock" => g(pierre!("Lock")),
        "lock.open" => g(pierre!("LockOpen")),
        "shield.fill" => g(pierre!("ShieldFill")),
        "speaker.wave.2" => g(drawn!("speaker")),
        "speaker.slash" => g(drawn!("speaker-off")),
        // Solo, as After Effects shows it: a dot, small while off (the
        // timeline dims it), larger in the accent while on.
        "s.circle.fill" => g(drawn!("solo")),
        "s.circle" => g(drawn!("solo-off")),
        // Shy: the filled face in both states (its dashed twin reads as a
        // sun at 1x); the timeline dims it while off.
        "face.dashed" | "face.dashed.fill" => g(pierre!("EmojiSmileFill")),
        "play.fill" => g(drawn!("play")),
        "pause.fill" => g(drawn!("pause")),
        "backward.end.fill" => g(drawn!("backward-end")),
        "backward.frame.fill" => g(drawn!("backward-frame")),
        "forward.frame.fill" => g(drawn!("forward-frame")),
        "forward.end.fill" => g(drawn!("forward-end")),
        "repeat" => g(drawn!("repeat")),
        "viewfinder" => g(drawn!("viewfinder")),
        // What a value is, inside its well (Properties).
        "angle" => g(drawn!("angle")),
        "skew" => g(drawn!("skew")),
        "scale.horizontal" => g(drawn!("scale-across")),
        "scale.vertical" => turned(drawn!("scale-across"), 1),
        "scale.depth" => g(drawn!("scale-deep")),
        "circle.lefthalf.filled" => g(drawn!("opacity")),
        "text.leading" => g(drawn!("leading")),
        "text.tracking" => g(drawn!("tracking")),
        "textformat.size" => g(drawn!("text-size")),
        "stroke.width" => g(drawn!("stroke-width")),
        "speed" => g(drawn!("speed")),
        "feather" => g(drawn!("feather")),
        "fade.in" => g(drawn!("fade")),
        "fade.out" => Glyph {
            svg: drawn!("fade"),
            turns: 0,
            mirror: true,
            size: 1.,
            color: None,
            full_color: false,
        },
        "flip.horizontal" => g(drawn!("flip")),
        "flip.vertical" => turned(drawn!("flip"), 1),
        "corners.all" => g(drawn!("corners-all")),
        "corners.each" => g(drawn!("corners-each")),
        "corner.top.left" => g(drawn!("corner")),
        "corner.top.right" => turned(drawn!("corner"), 1),
        "corner.bottom.right" => turned(drawn!("corner"), 2),
        "corner.bottom.left" => turned(drawn!("corner"), 3),
        "diamond" => g(drawn!("diamond-outline")),
        "diamond.fill" => g(drawn!("diamond")),
        "diamond.lefthalf.filled" => g(drawn!("diamond-half")),
        "wand.and.rays" | "wand.and.stars" => g(drawn!("wand")),
        "point.topleft.down.to.point.bottomright.curvepath" => g(drawn!("path")),
        "arrow.right.and.line.vertical.and.arrow.left" => g(drawn!("squeeze")),
        // The timeline's snapping switch: Pierre has no magnet.
        "magnet" => g(drawn!("magnet")),
        "captions.bubble" => g(pierre!("CommentFill")),
        // Layer kinds (rows, the Project panel).
        "film" => g(drawn!("film")),
        "film.stack" => g(drawn!("film-stack")),
        "photo" | "photo.on.rectangle" | "photo.on.rectangle.angled.fill" => g(pierre!("Image")),
        "photo.stack" => g(drawn!("photo-stack")),
        "waveform" => g(drawn!("waveform")),
        "music.note" => g(drawn!("note")),
        "slider.horizontal.3" => g(drawn!("sliders")),
        "circle.dashed" => g(drawn!("null")),
        "camera" => g(drawn!("camera")),
        "square.stack" => g(drawn!("stack")),
        "rectangle.stack" => g(drawn!("rect-stack")),
        "square.dashed" => g(drawn!("dashed")),
        "lightbulb" => g(pierre!("BulbFill")),
        "square.stack.3d.up" | "square.stack.3d.down.right" => g(pierre!("Layers")),
        // The Store: a listing's facts, its files, and its lists' controls.
        "tag" => g(pierre!("TagFill")),
        "arrow.down.circle" => g(pierre!("Download")),
        "arrow.triangle.branch" => g(pierre!("Branch")),
        "checkmark.shield" | "exclamationmark.shield" => g(pierre!("ShieldFill")),
        "laptopcomputer" => g(pierre!("Laptop")),
        "doc.text" => g(pierre!("FileText")),
        "book" => g(pierre!("Book")),
        "chevron.left.forwardslash.chevron.right" => g(pierre!("Code")),
        "file" => g(pierre!("File")),
        "file.code" => g(pierre!("FileCode")),
        "file.data" => g(pierre!("Braces")),
        "folder.open" => g(pierre!("FolderOpen")),
        "sparkle" => g(pierre!("Sparkle")),
        "pencil" => g(pierre!("Pencil")),
        "line.3.horizontal.decrease" => g(pierre!("Filter")),
        "arrow.up.arrow.down" => g(pierre!("ArrowsUpDown")),
        // Agent provider marks in the composer model picker.
        "provider.openai" => g(drawn!("provider-openai")),
        // Onboarding's community links, monochrome.
        "brand.discord" => g(pierre!("BrandDiscord")),
        "brand.github" => g(pierre!("BrandGithub")),
        // Linux fallbacks for SF Symbols used across the Agent panel and Export windows.
        #[cfg(target_os = "linux")]
        "checkmark" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><path d="M3 8.5L6.5 12L13 4.5" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "chevron.up.chevron.down" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><path d="M4.5 6L8 2.5L11.5 6M4.5 10L8 13.5L11.5 10" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "checkmark.square.fill" => g(r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><path fill-rule="evenodd" clip-rule="evenodd" d="M5 2h6a3 3 0 0 1 3 3v6a3 3 0 0 1-3 3H5a3 3 0 0 1-3-3V5a3 3 0 0 1 3-3Zm6.8 4.4a.8.8 0 0 0-1.15-1.1L7.1 9.05 5.45 7.4a.8.8 0 0 0-1.13 1.13l2.25 2.25a.8.8 0 0 0 1.15-.02l4.08-4.36Z" fill="currentColor"/></svg>"##),
        #[cfg(target_os = "linux")]
        "largecircle.fill.circle" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.5"/><circle cx="8" cy="8" r="2.75" fill="currentColor"/></svg>"#),
        #[cfg(target_os = "linux")]
        "wrench.and.screwdriver" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><path d="M10.5 3.5a3 3 0 0 0-3.7 3.7L3.2 10.8a1.2 1.2 0 1 0 1.7 1.7l3.6-3.6a3 3 0 0 0 3.7-3.7l-1.5 1.5-1.7-1.7 1.5-1.5Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "terminal" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><rect x="2" y="3" width="12" height="10" rx="2" stroke="currentColor" stroke-width="1.4"/><path d="M5 6.5L7 8L5 9.5M8.5 9.5H11" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "clock" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="5.75" stroke="currentColor" stroke-width="1.4"/><path d="M8 4.8V8L10.4 9.6" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "circle.dotted" => g(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.5" stroke-dasharray="2 2.4" stroke-linecap="round"/></svg>"#),
        #[cfg(target_os = "linux")]
        "exclamationmark.triangle" => g(pierre!("CiWarningFill")),
        #[cfg(target_os = "linux")]
        "exclamationmark.circle" => g(pierre!("InfoFill")),
        #[cfg(target_os = "linux")]
        "doc.on.doc" => g(pierre!("Copy")),
        #[cfg(target_os = "linux")]
        "doc.richtext" => g(pierre!("FileText")),
        #[cfg(target_os = "linux")]
        "stop.fill" => g(drawn!("stop")),
        #[cfg(target_os = "linux")]
        "arrow.clockwise.circle" => g(pierre!("Reload")),
        #[cfg(target_os = "linux")]
        "arrow.turn.down.right" => g(pierre!("Arrow")),
        #[cfg(target_os = "linux")]
        "text.append" => g(pierre!("ListUnordered")),
        #[cfg(target_os = "linux")]
        "quote.opening" => g(pierre!("CommentFill")),
        #[cfg(target_os = "linux")]
        "bubble.left.and.bubble.right" => g(pierre!("CommentFill")),
        #[cfg(target_os = "linux")]
        "sidebar.left" => g(pierre!("Layers")),
        #[cfg(target_os = "linux")]
        "rectangle.dashed" => g(drawn!("dashed")),
        #[cfg(target_os = "linux")]
        "chart.bar.doc.horizontal" => g(pierre!("FileText")),
        #[cfg(target_os = "linux")]
        "tablecells" => g(drawn!("grid")),
        #[cfg(target_os = "linux")]
        "display" => g(pierre!("Laptop")),
        #[cfg(target_os = "linux")]
        "pin" => g(pierre!("TagFill")),
        #[cfg(target_os = "linux")]
        "checkmark.circle" => g(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="6.25" stroke="black" stroke-width="1.5"/><path d="M5.25 8.15L7.1 10L10.75 6" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
        ),
        #[cfg(target_os = "linux")]
        "checkmark.circle.fill" => g(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="black" fill-rule="evenodd" d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1Zm3.28 5.22a.75.75 0 0 0-1.06-1.06L7.1 8.28 5.78 6.96a.75.75 0 0 0-1.06 1.06l1.85 1.85a.75.75 0 0 0 1.06 0l3.65-3.65Z"/></svg>"#,
        ),
        #[cfg(target_os = "linux")]
        "pause.circle" => g(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="6.25" stroke="black" stroke-width="1.5"/><path d="M6.4 5.5V10.5M9.6 5.5V10.5" stroke="black" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        #[cfg(target_os = "linux")]
        "xmark.circle" => g(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="6.25" stroke="black" stroke-width="1.5"/><path d="M5.75 5.75L10.25 10.25M10.25 5.75L5.75 10.25" stroke="black" stroke-width="1.5" stroke-linecap="round"/></svg>"#,
        ),
        #[cfg(target_os = "linux")]
        "camera.filters" => g(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="5.5" r="3.4" stroke="black" stroke-width="1.35"/><circle cx="5.75" cy="9.75" r="3.4" stroke="black" stroke-width="1.35"/><circle cx="10.25" cy="9.75" r="3.4" stroke="black" stroke-width="1.35"/></svg>"#,
        ),
        #[cfg(target_os = "linux")]
        other => return crate::icons_linux::glyph(other),
        #[cfg(not(target_os = "linux"))]
        _ => return None,
    })
}

/// How much of a symbol's square a vendored glyph fills: the 16 px grid
/// drawn edge to edge reads larger than an SF Symbol of the same point size,
/// so it stands a little inside (matched by eye against SF neighbours).
pub const FILL: f32 = 14. / 16.;

/// `glyph`'s coverage (0–255 per pixel) on a `side` × `side` canvas, centred,
/// its longer side filling `FILL` × `glyph.size` of it.
pub fn coverage(glyph: Glyph, side: u32) -> Option<Vec<u8>> {
    Some(
        rgba(glyph, side, 0.)?
            .chunks_exact(4)
            .map(|p| p[3])
            .collect(),
    )
}

/// `glyph` rasterised on a `side` × `side` canvas, centred, turned `degrees`
/// clockwise, as premultiplied RGBA (`tiny_skia` pixel layout).
pub fn rgba(glyph: Glyph, side: u32, degrees: f32) -> Option<Vec<u8>> {
    // The SVGs are static. A rotation or scale change only needs a new transform.
    thread_local! {
        static TREES: RefCell<HashMap<&'static str, Option<usvg::Tree>>> = RefCell::default();
    }
    TREES.with_borrow_mut(|trees| {
        let tree = trees
            .entry(glyph.svg)
            .or_insert_with(|| usvg::Tree::from_str(glyph.svg, &usvg::Options::default()).ok())
            .as_ref()?;
        let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
        let (w, h) = (tree.size().width(), tree.size().height());
        let scale = side as f32 * FILL * glyph.size / w.max(h);
        let (cx, cy) = (w / 2., h / 2.);
        let half = side as f32 / 2.;
        let mut transform = tiny_skia::Transform::from_translate(half, half)
            .pre_rotate(degrees)
            .pre_scale(scale, scale)
            .pre_rotate(90. * glyph.turns as f32);
        if glyph.mirror {
            transform = transform.pre_scale(-1., 1.);
        }
        let transform = transform.pre_translate(-cx, -cy);
        resvg::render(tree, transform, &mut pixmap.as_mut());
        Some(pixmap.take())
    })
}

/// `glyph` tinted `color` (0xRRGGBB), or in its own colour, turned
/// `degrees` clockwise, as straight BGRA, GPUI's sprite format.
pub fn tinted_bgra(glyph: Glyph, side: u32, color: u32, degrees: f32) -> Option<Vec<u8>> {
    let mut pixels = rgba(glyph, side, degrees)?;
    if glyph.full_color {
        straight_bgra(&mut pixels);
    } else {
        let [b, g, r, _] = glyph.color.unwrap_or(color).to_le_bytes();
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[..3].copy_from_slice(&[b, g, r]);
        }
    }
    Some(pixels)
}

/// Convert premultiplied RGBA in place for GPUI's straight BGRA sprites.
pub(crate) fn straight_bgra(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let a = u16::from(pixel[3]);
        if a > 0 && a < 255 {
            for c in &mut pixel[..3] {
                *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
        pixel.swap(0, 2);
    }
}

/// The cursor's nib uses the same pen silhouette as the toolbar. Each
/// variant pairs it with a small mark in the supplied design accent.
pub fn pen_cursor_png(mark: u8, accent: u32) -> Option<Vec<u8>> {
    let modifier = match mark {
        1 => r#"<circle cx="18" cy="15" r="2.4"/>"#,
        2 => r#"<path d="M15.5 15h5m-2.5-2.5v5"/>"#,
        3 => r#"<path d="m16 17.5 4-5"/>"#,
        _ => "",
    };
    let artwork = format!(
        r##"<svg width="23" height="23" viewBox="0 0 23 23" xmlns="http://www.w3.org/2000/svg">
        <g transform="translate(8.8 3.3) rotate(42)">
        <path d="M1 0h6v2.8H1zM0 4h8v1.5C8 8 6.4 11 4 14 1.6 11 0 8 0 5.5z" fill="white" stroke="black" stroke-width="1.2" stroke-linejoin="round"/>
        <path d="M4 8.1v4.4" stroke="black" stroke-width="1.2"/>
        <circle cx="4" cy="7.65" r="1.25" fill="black"/>
        </g>
        <g fill="none" stroke="#{accent:06x}" stroke-width="1.6" stroke-linecap="round">{modifier}</g>
        </svg>"##,
        accent = accent & 0xff_ffff,
    );
    let tree = usvg::Tree::from_str(&artwork, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(69, 69)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(3., 3.),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

/// The viewer's turn cursor (24 pt at 3×): a quarter arc with an arrow at
/// each end, black on a white outline like AppKit's own cursors. Its arc
/// wraps a box corner that points `degrees` on screen (x right, y down);
/// the hot spot is the arc's middle, at the centre.
pub fn rotate_cursor_png(degrees: f32) -> Option<Vec<u8>> {
    // Drawn for the top-right corner (−45°): the arc's centre sits inside
    // the box, below-left of the hot spot.
    let turn = degrees + 45.;
    let shape = r#"<path d="M6.2 9.5A8.5 8.5 0 0 1 14.5 17.8" fill="none"/>
        <path d="M3.4 9.5 6.4 6.9v5.2zM14.5 20.6l2.6-3h-5.2z"/>"#;
    let artwork = format!(
        r##"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
        <g transform="rotate({turn} 12 12) translate(0.3 -0.3)" stroke-linejoin="round" stroke-linecap="round">
        <g fill="white" stroke="white" stroke-width="3.2">{shape}</g>
        <g fill="black" stroke="black" stroke-width="1.3">{shape}</g>
        </g>
        </svg>"##,
    );
    let tree = usvg::Tree::from_str(&artwork, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(72, 72)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(3., 3.),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_turn_cursor_follows_its_corner() {
        let corner = rotate_cursor_png(-45.).expect("turn cursor artwork");
        assert_ne!(
            Some(&corner),
            rotate_cursor_png(45.).as_ref(),
            "another corner, another arc"
        );
    }

    #[test]
    fn vector_pen_cursors_have_distinct_accent_marks() {
        let mut pngs = std::collections::HashSet::new();
        for mark in 0..4 {
            let png = pen_cursor_png(mark, 0x0066cc).expect("Pen cursor artwork");
            assert!(pngs.insert(png), "cursor marker {mark} has its own artwork");
        }
        assert_ne!(pen_cursor_png(1, 0x0022cc), pen_cursor_png(1, 0x22cc00));
    }

    /// Every mapped symbol the main surfaces draw.
    const MAPPED: &[&str] = &[
        "house",
        "align.horizontal.left",
        "align.horizontal.center",
        "align.horizontal.right",
        "align.vertical.top",
        "align.vertical.center",
        "align.vertical.bottom",
        "distribute.horizontal.center",
        "distribute.vertical.center",
        "plus",
        "composer.add",
        "composer.comment",
        "composer.send",
        "composer.stop",
        "composer.chevron",
        "provider.chatgpt",
        "provider.claude",
        "provider.anthropic",
        "provider.compatible",
        "provider.powermove",
        "minus",
        "xmark",
        "ellipsis",
        "scale.horizontal",
        "scale.vertical",
        "scale.depth",
        "eyedropper",
        "value.copy",
        "magnifyingglass",
        "gearshape",
        "sparkles",
        "square.grid.2x2",
        "trash",
        "folder",
        "list.bullet",
        "link",
        "icloud.and.arrow.down",
        "exclamationmark.triangle.fill",
        "arrow.clockwise",
        "arrow.counterclockwise",
        "chevron.down",
        "chevron.left",
        "chevron.up",
        "chevron.right",
        "cursorarrow",
        "crop.rotate",
        "scope",
        "square.on.circle",
        "pencil.tip",
        "vector.bend",
        "scissors",
        "textformat",
        "square",
        "square.fill",
        "app",
        "circle",
        "hexagon",
        "star",
        "eye",
        "eye.slash",
        "lock",
        "lock.open",
        "shield.fill",
        "speaker.wave.2",
        "speaker.slash",
        "s.circle.fill",
        "s.circle",
        "face.dashed",
        "face.dashed.fill",
        "play.fill",
        "pause.fill",
        "backward.end.fill",
        "backward.frame.fill",
        "forward.frame.fill",
        "forward.end.fill",
        "repeat",
        "viewfinder",
        "angle",
        "skew",
        "circle.lefthalf.filled",
        "text.leading",
        "text.tracking",
        "textformat.size",
        "corner.top.left",
        "corner.top.right",
        "corner.bottom.right",
        "corner.bottom.left",
        "diamond",
        "diamond.fill",
        "diamond.lefthalf.filled",
        "wand.and.rays",
        "wand.and.stars",
        "point.topleft.down.to.point.bottomright.curvepath",
        "arrow.right.and.line.vertical.and.arrow.left",
        "magnet",
        "captions.bubble",
        "film",
        "film.stack",
        "photo",
        "photo.on.rectangle",
        "photo.on.rectangle.angled.fill",
        "photo.stack",
        "waveform",
        "music.note",
        "slider.horizontal.3",
        "circle.dashed",
        "camera",
        "square.stack",
        "rectangle.stack",
        "square.dashed",
        "lightbulb",
        "square.stack.3d.up",
        "square.stack.3d.down.right",
        "provider.openai",
        "provider.claude",
        "brand.discord",
        "brand.github",
    ];

    /// Every mapped glyph parses, draws inside its square (nothing clipped
    /// at the canvas edge) and covers a fair part of it.
    #[test]
    fn every_glyph_draws_inside_its_square() {
        let side = 64usize;
        for name in MAPPED {
            let c = coverage(
                glyph(name).unwrap_or_else(|| panic!("{name} unmapped")),
                side as u32,
            )
            .unwrap();
            let inked = c.iter().filter(|a| **a > 128).count();
            assert!(inked > side * side / 40, "{name} draws too little: {inked}");
            let edge =
                (0..side).flat_map(|i| [i, (side - 1) * side + i, i * side, i * side + side - 1]);
            // Home alone fills its square (matched to the SF house's size).
            if *name != "house" {
                assert!(
                    edge.map(|i| c[i]).all(|a| a < 128),
                    "{name} touches its square's edge"
                );
            }
        }
    }

    /// A quarter turn moves an align-left glyph's edge line to the top; a
    /// mirror moves Reload's arrowhead to the other side; a 16 × 18 grid is
    /// fitted by its longer side.
    #[test]
    fn turns_mirrors_and_wide_grids() {
        let side = 32usize;
        let at = |c: &[u8], x: usize, y: usize| c[y * side + x];
        let left = coverage(glyph("align.horizontal.left").unwrap(), 32).unwrap();
        let top = coverage(glyph("align.vertical.top").unwrap(), 32).unwrap();
        let edge = (32. - 32. * FILL) as usize / 2 + 1;
        assert!(at(&left, edge, 16) > 200 && at(&left, 16, edge) < 50);
        assert!(at(&top, 16, edge) > 200 && at(&top, edge, 16) < 50);
        let cw = coverage(glyph("arrow.clockwise").unwrap(), 32).unwrap();
        let ccw = coverage(glyph("arrow.counterclockwise").unwrap(), 32).unwrap();
        // The ink of each half moves to the other one.
        let half = |c: &[u8], left: bool| -> u32 {
            (0..side)
                .flat_map(|y| (0..side / 2).map(move |x| (x, y)))
                .map(|(x, y)| at(c, if left { x } else { side - 1 - x }, y) as u32)
                .sum()
        };
        let (l, r) = (half(&cw, true), half(&ccw, false));
        assert!(l.abs_diff(r) * 50 < l, "{l} vs {r}");
        assert!(
            half(&cw, true).abs_diff(half(&cw, false)) * 10 > half(&cw, true),
            "Reload is not symmetric"
        );
        let folder = coverage(glyph("folder").unwrap(), 32).unwrap();
        let columns = (0..side)
            .filter(|x| (0..side).any(|y| at(&folder, *x, y) > 128))
            .count();
        assert!(columns as f32 <= 32. * FILL + 1., "{columns} columns");
    }

    /// Home stands at the optical size of the SF `house` it replaced.
    #[test]
    fn home_is_drawn_at_the_sf_house_size() {
        let c = coverage(glyph("house").unwrap(), 140).unwrap();
        let rows = (0..140)
            .filter(|y| (0..140).any(|x| c[y * 140 + x] > 128))
            .count();
        assert!((138..=140).contains(&rows), "{rows} of 140 rows");
    }
}
