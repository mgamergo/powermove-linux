//! Shared font queries for the headless control plane, live panels and extension host.
use crate::{Error, Result};
use pm_text::{
    compat::{BASELINE, Compat, Measure, TextContent, text_source_lines},
    registry::CoreTextRegistry,
};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// Public system families, excluding the platform's hidden faces.
pub fn families() -> &'static [String] {
    static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut names = CoreTextRegistry::installed_family_names();
        names.retain(|name| !name.is_empty() && !name.starts_with('.'));
        names.sort_unstable();
        names.dedup();
        names
    });
    &NAMES
}

struct Metrics {
    width: f64,
    lines: usize,
    ascent: f64,
    descent: f64,
    height: f64,
}

fn shaped(content: &TextContent) -> Option<Metrics> {
    let mut engine = Compat::new(CoreTextRegistry::try_new()?);
    let mut measurer = engine.measurer(content);
    let leading = content.line_height();
    // The caller needs aggregate bounds. Computing every caret would shape
    // every prefix of each line, including for long unwrapped paragraphs.
    let rows = text_source_lines(content, &mut measurer, leading);
    let width = rows
        .iter()
        .map(|row| measurer.width(&row.text))
        .fold(0., f64::max);
    let ascent = content.size() * BASELINE;
    Some(Metrics {
        width,
        lines: rows.len(),
        height: rows.len() as f64 * leading,
        ascent,
        descent: (leading - ascent).max(content.size() * 0.18),
    })
}

// The native registry can be unavailable on a headless worker.
fn estimated(text: &str, size: f64, leading: f64, max_width: Option<f64>) -> Metrics {
    let mut width: f64 = 0.;
    let mut lines: usize = 0;
    for row in text.split('\n') {
        let advance = row.chars().count() as f64 * (size * 0.54);
        if let Some(limit) = max_width.filter(|&limit| advance > limit) {
            width = width.max(limit);
            lines = lines.saturating_add((advance / limit).ceil() as usize);
        } else {
            width = width.max(advance);
            lines = lines.saturating_add(1);
        }
    }
    Metrics {
        width,
        lines,
        height: lines as f64 * leading,
        ascent: size * 0.8,
        descent: size * 0.2,
    }
}

/// The live panel and headless API have different historical defaults for leading.
pub fn measure(args: &Value, default_leading: f64) -> Result<Value> {
    let text = args["text"]
        .as_str()
        .ok_or_else(|| Error::invalid("fonts.measure requires text"))?;
    let positive = |key: &str| {
        args[key]
            .as_f64()
            .filter(|n| *n > 0. && (*n as f32).is_finite())
    };
    let font = args["font"].as_str().unwrap_or("Inter");
    let size = positive("size").unwrap_or(16.);
    let line_height = positive("lineHeight").unwrap_or(size * default_leading);
    let max_width = positive("maxWidth");
    let content = TextContent {
        text: text.to_owned(),
        font: Some(font.to_owned()),
        weight: positive("weight"),
        size: Some(size),
        leading: Some(line_height / size.max(1.)),
        box_width: max_width,
        paragraph: Some(max_width.is_some()),
        ..Default::default()
    };
    let metrics = shaped(&content).unwrap_or_else(|| estimated(text, size, line_height, max_width));
    let rounded = |n: f64| (n * 100.).round() / 100.;
    Ok(json!({
        "font": font,
        "size": size,
        "width": rounded(metrics.width),
        "height": rounded(metrics.height),
        "ascent": rounded(metrics.ascent),
        "descent": rounded(metrics.descent),
        "lineHeight": rounded(line_height),
        "lines": metrics.lines,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_defaults_and_headless_fallback() {
        assert!(measure(&json!({}), 1.25).is_err());
        for (factor, expected) in [(1.15, 18.4), (1.25, 20.)] {
            let empty = measure(&json!({"text":""}), factor).unwrap();
            assert_eq!(empty["lines"], 1);
            assert_eq!(empty["lineHeight"], expected);
            assert_eq!(empty["width"], 0.);
        }
        let wrapped = estimated("abcd\n", 10., 12., Some(12.));
        assert_eq!(
            (wrapped.width, wrapped.height, wrapped.lines),
            (12., 36., 3)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installed_fonts_and_summary_match_editor_layout() {
        let Some(registry) = CoreTextRegistry::try_new() else {
            return;
        };
        let names = families();
        assert!(!names.is_empty());
        assert!(names.windows(2).all(|a| a[0] < a[1]));
        let font = names
            .iter()
            .find(|name| name.as_str() == "DejaVu Sans")
            .unwrap_or(&names[0]);
        let width = |text| {
            measure(&json!({"text":text,"font":font}), 1.25).unwrap()["width"]
                .as_f64()
                .unwrap()
        };
        if font == "DejaVu Sans" {
            assert!(width("WWWW") > width("iiii"));
        }
        let mut reference = Compat::new(registry);
        for (text, limit) in [
            ("Wi\nÅ", None),
            ("ab cd ef", Some(36.)),
            ("", None),
            ("A\n", Some(6.)),
        ] {
            let content = TextContent {
                text: text.into(),
                font: Some(font.clone()),
                size: Some(24.),
                weight: Some(700.),
                leading: Some(1.25),
                box_width: limit,
                paragraph: Some(limit.is_some()),
                ..Default::default()
            };
            let summary = shaped(&content).unwrap();
            let full = pm_text::measure::measure_compat(&mut reference, &content).unwrap();
            assert_eq!(summary.lines, full.lines.len());
            assert_eq!(summary.width, full.layout_bounds.width());
            assert_eq!(summary.height, full.layout_bounds.height());
            assert_eq!(summary.ascent, full.lines[0].baseline);
        }
    }
}
