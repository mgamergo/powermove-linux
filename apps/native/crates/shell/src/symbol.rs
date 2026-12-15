//! Rasterized GPUI symbols. Both hosts use the bundled artwork first.
//! AppKit also supplies system symbols for names without a bundled glyph.
use gpui::{prelude::*, *};
#[cfg(target_os = "macos")]
use objc2::AnyThread;
#[cfg(target_os = "macos")]
use objc2_app_kit::*;
#[cfg(target_os = "macos")]
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

/// Symbol weight, matched to the adjacent text (language §8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
}

type Images<K> = HashMap<K, Option<Arc<RenderImage>>>;
type IconCache<K> = RefCell<HashMap<Box<str>, Images<K>>>;

fn cached<K: std::hash::Hash + Eq>(
    cache: &IconCache<K>,
    name: &str,
    style: K,
    render: impl FnOnce() -> Option<Arc<RenderImage>>,
) -> Option<Arc<RenderImage>> {
    if let Some(image) = cache.borrow().get(name).and_then(|icons| icons.get(&style)) {
        return image.clone();
    }
    let image = render();
    cache
        .borrow_mut()
        .entry(name.into())
        .or_default()
        .insert(style, image.clone());
    image
}

/// SF Symbol for a layer kind (language §8: kind badges use symbols, not letters).
pub fn kind_symbol(kind: &str) -> &'static str {
    match kind {
        "text" => "textformat",
        "shape" => "square.on.circle",
        "video" | "precompVideo" => "film",
        "image" => "photo",
        "sequence" => "photo.stack",
        "audio" => "waveform",
        "adjustment" | "effect" => "slider.horizontal.3",
        "null" => "circle.dashed",
        "camera" => "camera",
        "group" | "precomp" => "square.stack",
        "solid" => "square.fill",
        "light" => "lightbulb",
        _ => "square.dashed",
    }
}

/// Renders `name` at `points` in `color` (0xRRGGBB) at `scale` pixels per point.
/// `None` when the symbol does not exist on this system.
pub fn rasterize(
    name: &str,
    points: f32,
    weight: Weight,
    color: u32,
    scale: f32,
) -> Option<Arc<RenderImage>> {
    rasterize_turned(name, points, weight, color, scale, 0.)
}

/// [`rasterize`], turned `degrees` clockwise about its centre. Only a
/// vendored glyph turns; an SF Symbol is drawn upright.
pub fn rasterize_turned(
    name: &str,
    points: f32,
    _weight: Weight,
    color: u32,
    scale: f32,
    degrees: f32,
) -> Option<Arc<RenderImage>> {
    // Bundled artwork only depends on the final pixel size, tint and rotation.
    if let Some(glyph) = crate::icons::glyph(name) {
        thread_local! {
            static CACHE: IconCache<(u32, u32, u32)> = RefCell::default();
        }
        let side = (points * scale).ceil().max(1.) as u32;
        let tint = if glyph.full_color {
            0
        } else {
            glyph.color.unwrap_or(color)
        };
        return CACHE.with(|cache| {
            cached(cache, name, (side, tint, degrees.to_bits()), || {
                let pixels = crate::icons::tinted_bgra(glyph, side, tint, degrees)?;
                from_bgra(side, side, pixels)
            })
        });
    }
    #[cfg(target_os = "linux")]
    {
        None
    }
    #[cfg(target_os = "macos")]
    {
        thread_local! {
            static SYSTEM: IconCache<(u32, Weight, u32, u32)> = RefCell::default();
        }
        let key = (points.to_bits(), _weight, color, scale.to_bits());
        SYSTEM.with(|cache| {
            cached(cache, name, key, || {
                draw(name, points, _weight, color, scale)
            })
        })
    }
}

#[cfg(target_os = "macos")]
fn draw(
    name: &str,
    points: f32,
    weight: Weight,
    color: u32,
    scale: f32,
) -> Option<Arc<RenderImage>> {
    let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let w = match weight {
        Weight::Regular => unsafe { NSFontWeightRegular },
        Weight::Medium => unsafe { NSFontWeightMedium },
        Weight::Semibold => unsafe { NSFontWeightSemibold },
    };
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(points as f64, w);
    let symbol = symbol.imageWithSymbolConfiguration(&config)?;
    // Square canvas of the point size; the symbol is centred in it (SF Symbols
    // are drawn on a square template grid at their point size).
    let side = (points * scale).ceil().max(1.) as isize;
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            side,
            side,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            side * 4,
            32,
        )?
    };
    // Token colours are sRGB; tag the bitmap so they are not colour-matched away.
    let rep = rep.bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    let size = symbol.size();
    let canvas = side as f64;
    // Fit the symbol's own bounds (it may be wider than tall) into the canvas.
    let fit = (canvas / (size.width * scale as f64))
        .min(canvas / (size.height * scale as f64))
        .min(1.);
    let (dw, dh) = (
        size.width * scale as f64 * fit,
        size.height * scale as f64 * fit,
    );
    let r = NSRect::new(
        NSPoint::new((canvas - dw) / 2., (canvas - dh) / 2.),
        NSSize::new(dw, dh),
    );
    symbol.drawInRect(r);
    crate::native::native_color(color).set();
    NSRectFillUsingOperation(
        NSRect::new(NSPoint::ZERO, NSSize::new(canvas, canvas)),
        NSCompositingOperation::SourceAtop,
    );
    ctx.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let data = rep.bitmapData();
    if data.is_null() {
        return None;
    }
    let len = (side * side * 4) as usize;
    let mut pixels = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    crate::icons::straight_bgra(&mut pixels);
    from_bgra(side as u32, side as u32, pixels)
}

/// An SF Symbol element `points` square, tinted `color`. Draws nothing (but
/// keeps its size) when the symbol is unavailable.
pub fn symbol(name: &str, points: f32, weight: Weight, color: u32, window: &Window) -> AnyElement {
    symbol_turned(name, points, weight, color, 0., window)
}

/// [`symbol`] turned `degrees` clockwise (a chevron whose menu is open).
pub fn symbol_turned(
    name: &str,
    points: f32,
    weight: Weight,
    color: u32,
    degrees: f32,
    window: &Window,
) -> AnyElement {
    match rasterize_turned(name, points, weight, color, window.scale_factor(), degrees) {
        Some(image) => img(ImageSource::Render(image))
            .flex_none()
            .size(px(points))
            .into_any_element(),
        None => div().flex_none().size(px(points)).into_any_element(),
    }
}

/// The shared panel identity used by library covers and workspace maps.
pub fn panel_symbol(id: &str) -> &'static str {
    match id {
        "viewer" => "viewfinder",
        "inspector" => "slider.horizontal.3",
        "timeline" => "timeline.selection",
        "project" | "assets" => "folder",
        "effects" | "fxbrowser" => "wand.and.stars",
        "effect-controls" | "layer-effects" => "diamond",
        "agent" => "sparkles",
        "notes" => "note.text",
        "perf" => "speedometer",
        "shader" => "chevron.left.forwardslash.chevron.right",
        "takes" => "square.stack.3d.up",
        "workspaces" => "rectangle.3.group",
        "captions" => "captions.bubble",
        "transcript" => "textformat",
        "mixer" => "speaker.wave.2",
        "easing" => "point.topleft.down.to.point.bottomright.curvepath",
        "color" => "paintpalette",
        "scopes" => "waveform.path.ecg",
        "gradient" => "circle.lefthalf.filled",
        _ => "rectangle.on.rectangle",
    }
}

/// Extensions may supply an SF Symbol; unrecognised icon formats keep the neutral fallback.
pub fn panel_symbol_with_manifest<'a>(id: &str, manifest: Option<&'a str>) -> &'a str {
    let builtin = panel_symbol(id);
    if builtin != "rectangle.on.rectangle" {
        return builtin;
    }
    manifest
        .filter(|name| rasterize(name, 14., Weight::Regular, 0, 1.).is_some())
        .unwrap_or(builtin)
}

#[cfg(test)]
mod panel_symbol_tests {
    #[test]
    fn bundled_symbols_share_pixels_only_for_equivalent_styles() {
        use super::{Weight::*, rasterize_turned};
        use std::sync::Arc;

        let draw = |size, weight, color, scale, degrees| {
            rasterize_turned("scissors", size, weight, color, scale, degrees).unwrap()
        };
        let a = draw(14., Regular, 0x123456, 1.5, 90.);
        let b = draw(21., Semibold, 0x123456, 1., 90.);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.as_bytes(0).unwrap().len(), 21 * 21 * 4);
        for other in [
            draw(14., Regular, 0x123456, 1.5, 0.),
            draw(14., Regular, 0x123456, 2., 90.),
            draw(14., Regular, 0xff0000, 1.5, 90.),
        ] {
            assert_ne!(a.as_bytes(0), other.as_bytes(0));
        }
    }

    #[test]
    fn builtins_aliases_and_unknown_panels_have_symbols() {
        assert_eq!(super::panel_symbol("timeline"), "timeline.selection");
        assert_eq!(
            super::panel_symbol_with_manifest("timeline", Some("unknown-icon")),
            "timeline.selection"
        );
        assert_eq!(
            super::panel_symbol_with_manifest("custom", None),
            "rectangle.on.rectangle"
        );
        assert_eq!(
            super::panel_symbol("assets"),
            super::panel_symbol("project")
        );
        assert_eq!(
            super::panel_symbol("com.example.custom"),
            "rectangle.on.rectangle"
        );
    }
}

/// A picture already decoded (straight RGBA, `width` × `height`) as GPUI
/// draws it: shown from the first frame it is laid out in, where a path
/// loads after it.
pub fn picture(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Arc<RenderImage>> {
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    from_bgra(width, height, rgba)
}

fn from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// An app installed on this Mac, found by its file name's start and its
/// bundle id's (`"Adobe After Effects|com.adobe.AfterEffects"`): in
/// /Applications, a folder inside it (Resolve's, Adobe's) or ~/Applications,
/// the newest by name.
#[cfg(target_os = "macos")]
fn installed_app(spec: &str) -> Option<String> {
    let (name, bundle) = spec.split_once('|')?;
    let mut roots = vec![std::path::PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::Path::new(&home).join("Applications"));
    }
    let mut found: Vec<std::path::PathBuf> = vec![];
    let mut look = |dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>, deeper: bool| {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return vec![];
        };
        let mut folders = vec![];
        for entry in entries.flatten() {
            let path = entry.path();
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.ends_with(".app") {
                if file.starts_with(name) {
                    found.push(path);
                }
            } else if deeper && path.is_dir() {
                folders.push(path);
            }
        }
        folders
    };
    for root in &roots {
        for folder in look(root, &mut found, true) {
            look(&folder, &mut found, false);
        }
    }
    found.sort();
    found.into_iter().rev().find_map(|path| {
        let path = path.to_string_lossy().into_owned();
        let id = objc2_foundation::NSBundle::bundleWithPath(&NSString::from_str(&path))?
            .bundleIdentifier()?
            .to_string();
        id.starts_with(bundle).then_some(path)
    })
}

/// The app's own icon `points` square at the window's scale, its squircle
/// (824 of the icon's 1024-point canvas) filling the square; `None` when the
/// app isn't installed. Cached per app and size.
#[cfg(target_os = "macos")]
pub fn app_icon_image(spec: &str, points: f32, scale: f32) -> Option<Arc<RenderImage>> {
    thread_local! {
        static ICONS: IconCache<u32> = RefCell::default();
    }
    let side = (points * scale).ceil().max(1.) as isize;
    let draw = || -> Option<Arc<RenderImage>> {
        let path = installed_app(spec)?;
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path));
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                side,
                side,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                side * 4,
                32,
            )?
        };
        let rep = rep.bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())?;
        let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&ctx));
        ctx.setImageInterpolation(NSImageInterpolation::High);
        let canvas = side as f64;
        let grown = canvas * 1024. / 824.;
        let at = (canvas - grown) / 2.;
        icon.drawInRect(NSRect::new(NSPoint::new(at, at), NSSize::new(grown, grown)));
        ctx.flushGraphics();
        NSGraphicsContext::restoreGraphicsState_class();
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        let len = (side * side * 4) as usize;
        let mut pixels = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        crate::icons::straight_bgra(&mut pixels);
        from_bgra(side as u32, side as u32, pixels)
    };
    ICONS.with(|cache| cached(cache, spec, side as u32, draw))
}

/// A mark that may be an installed app's icon: `"app:<name>|<bundle id>|<symbol>"`
/// is that app's icon, else (not installed) the copy bundled in
/// `assets/editors`, else its symbol. Returns the icon
/// element, or the symbol to draw instead.
pub fn app_mark(mark: &str, points: f32, window: &Window) -> Result<AnyElement, String> {
    let Some(spec) = mark.strip_prefix("app:") else {
        return Err(mark.to_owned());
    };
    let (app, fallback) = spec.rsplit_once('|').unwrap_or((spec, "app"));
    let scale = window.scale_factor();
    #[cfg(target_os = "macos")]
    let installed = app_icon_image(app, points, scale);
    #[cfg(target_os = "linux")]
    let installed = None;
    match installed.or_else(|| bundled_icon_image(app, points, scale)) {
        Some(image) => Ok(img(ImageSource::Render(image))
            .flex_none()
            .size(px(points))
            .into_any_element()),
        None => Err(fallback.to_owned()),
    }
}

/// A picture the repository may not ship (third-party app icons and window
/// pictures whose licences are still being cleared): read once from the
/// crate's `assets/` folder when it is there (a checkout that has them),
/// `None` otherwise, so builds never depend on it.
pub(crate) fn optional_asset(rel: &str) -> Option<Vec<u8>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join(rel);
    std::fs::read(path).ok()
}
/// The copy of an editor's icon bundled in `assets/editors` (see its
/// ATTRIBUTION.md), for when the editor isn't installed: its squircle filling
/// the square, resampled once to `points` at the window's scale.
fn bundled_icon_image(spec: &str, points: f32, scale: f32) -> Option<Arc<RenderImage>> {
    thread_local! {
        static ICONS: IconCache<u32> = RefCell::default();
    }
    let bundle = spec.split_once('|').map_or(spec, |(_, id)| id);
    let asset = match bundle {
        "com.blackmagic-design.DaVinciResolve" => "editors/davinci-resolve.png",
        "com.adobe.AfterEffects" => "editors/after-effects.png",
        "com.adobe.PremierePro" => "editors/premiere-pro.png",
        "com.apple.FinalCut" => "editors/final-cut-pro.png",
        "com.lemon.lvoverseas" => "editors/capcut.png",
        "org.blenderfoundation.blender" => "editors/blender.png",
        _ => return None,
    };
    let side = (points * scale).ceil().max(1.) as u32;
    let decode = || -> Option<Arc<RenderImage>> {
        let rgba =
            image::load_from_memory_with_format(&optional_asset(asset)?, image::ImageFormat::Png)
                .ok()?
                .into_rgba8();
        let fitted =
            image::imageops::resize(&rgba, side, side, image::imageops::FilterType::Lanczos3);
        picture(side, side, fitted.into_raw())
    };
    ICONS.with(|cache| cached(cache, asset, side, decode))
}
