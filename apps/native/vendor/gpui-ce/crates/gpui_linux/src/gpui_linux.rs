#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::current_platform;

/// Extra rich-text clipboard data accompanies plain text or a preview image
/// without changing what ordinary text inputs paste.
pub const HTML_METADATA: &str = "text/html\n";

fn with_html(mut item: gpui::ClipboardItem, html: String) -> gpui::ClipboardItem {
    let metadata = format!("{HTML_METADATA}{html}");
    if let [gpui::ClipboardEntry::String(string)] = item.entries.as_mut_slice() {
        string.metadata.get_or_insert(metadata);
    } else {
        item.entries.push(gpui::ClipboardEntry::String(gpui::ClipboardString {
            text: String::new(),
            metadata: Some(metadata),
        }));
    }
    item
}

#[cfg(test)]
mod tests {
    #[test]
    fn rich_clipboards_keep_plain_text_and_native_metadata() {
        let item = gpui::ClipboardItem::new_string("plain".into());
        let rich = super::with_html(item, "<b>plain</b>".into());
        assert_eq!(rich.text().as_deref(), Some("plain"));
        assert_eq!(rich.metadata().map(String::as_str), Some("text/html\n<b>plain</b>"));
        let native = gpui::ClipboardItem::new_string_with_metadata("plain".into(), "custom".into());
        assert_eq!(super::with_html(native, "html".into()).metadata().map(String::as_str), Some("custom"));
    }
}

/// Creates a surface-free wgpu renderer for GPUI's headless app context.
#[cfg(feature = "frame-capture")]
pub fn current_headless_renderer() -> anyhow::Result<Box<dyn gpui::PlatformHeadlessRenderer>> {
    Ok(Box::new(gpui_wgpu::WgpuHeadlessRenderer::new()?))
}
