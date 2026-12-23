//! Linux GPUI entry point. GPUI picks Wayland or X11 and supplies desktop
//! services such as portal dialogs, the clipboard and Secret Service.
use gpui::{App, Application};

mod menu_bar;
pub(crate) mod palette;
pub use crate::native::open_integrated;
pub use menu_bar::MenuBar;

pub const APP_ID: &str = "com.powermove.native";
pub const LAYERS_CLIPBOARD_METADATA: &str = "powermove-linux/layers-v1";
pub const KEYS_CLIPBOARD_METADATA: &str = "powermove-linux/keyframes-v1";

pub fn run(launch: impl FnOnce(&mut App) + 'static) -> anyhow::Result<()> {
    anyhow::ensure!(
        gpui::guess_compositor() != "Headless",
        "A Wayland or X11 session is required"
    );
    Application::with_platform(gpui_linux::current_platform(false))
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx| {
            cx.set_app_identity(APP_ID, "Powermove");
            launch(cx);
        });
    Ok(())
}

pub use gpui_linux::current_headless_renderer;
pub use gpui_linux::HTML_METADATA;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, ContentMask, DevicePixels, Quad, ScaledPixels, Scene, point, red, size};

    #[test]
    #[ignore = "requires a wgpu adapter"]
    fn captures_rgba_without_a_window() -> anyhow::Result<()> {
        let mut renderer = current_headless_renderer()?;
        let bounds = Bounds::new(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            size(ScaledPixels(11.), ScaledPixels(7.)),
        );
        let mut scene = Scene::default();
        scene.insert_primitive(Quad {
            bounds,
            content_mask: ContentMask {
                bounds,
                ..Default::default()
            },
            background: gpui::solid_background(red()).into(),
            ..Default::default()
        });
        scene.finish();
        let image =
            renderer.render_scene_to_image(&scene, size(DevicePixels(11), DevicePixels(7)))?;
        assert_eq!(image.dimensions(), (11, 7));
        assert_eq!(image.get_pixel(5, 3).0, [255, 0, 0, 255]);
        Ok(())
    }
}
