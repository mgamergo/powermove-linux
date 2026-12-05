//! Linux FFmpeg hardware decoder selection.
//!
//! VA-API devices are DRM render nodes. NVIDIA decoding uses FFmpeg's CUDA
//! hwaccel (NVDEC). `PM_GPU_ADAPTER` is only a hint for the probe order; every
//! candidate is still tried by the decoder opener and failure falls back to
//! software.

use crate::sys::ffmpeg as ff;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HwApi {
    Cuda,
    Vaapi,
}

impl HwApi {
    pub(crate) fn device_type(self) -> ff::AVHWDeviceType {
        match self {
            HwApi::Cuda => ff::AV_HWDEVICE_TYPE_CUDA,
            HwApi::Vaapi => ff::AV_HWDEVICE_TYPE_VAAPI,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            HwApi::Cuda => "CUDA/NVDEC",
            HwApi::Vaapi => "VA-API",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub(crate) api: HwApi,
    pub(crate) device: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Auto,
    Vaapi,
    Nvdec,
}

pub(crate) fn mode_value(value: Option<&str>) -> Mode {
    match value.unwrap_or("auto").trim().to_ascii_lowercase().as_str() {
        "off" => Mode::Off,
        "vaapi" => Mode::Vaapi,
        "nvdec" => Mode::Nvdec,
        _ => Mode::Auto,
    }
}

pub(crate) fn mode() -> Mode {
    mode_value(std::env::var("PM_HWACCEL").ok().as_deref())
}

fn vendor_hint(selection: &str) -> Option<u32> {
    let s = selection.trim().to_ascii_lowercase();
    if s == "nvidia" || s.contains("geforce") || s.contains("rtx") || s.contains("nvidia") {
        Some(0x10de)
    } else if s == "amd" || s.contains("radeon") || s.contains("amd") {
        Some(0x1002)
    } else if s == "intel" || s.contains("intel") {
        Some(0x8086)
    } else {
        None
    }
}

fn selected_vendor() -> Option<u32> {
    vendor_hint(&std::env::var("PM_GPU_ADAPTER").ok()?)
}

fn node_vendor(name: &str) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor")).ok()?;
    u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
}

fn vaapi_nodes(prefer: Option<u32>) -> Vec<Candidate> {
    let mut nodes = vec![];
    if let Ok(entries) = std::fs::read_dir("/dev/dri") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") {
                nodes.push((entry.path(), node_vendor(&name)));
            }
        }
    }
    nodes.sort_by(|(a, av), (b, bv)| {
        let rank = |v: &Option<u32>| usize::from(*v != prefer);
        rank(av).cmp(&rank(bv)).then_with(|| a.cmp(b))
    });
    nodes
        .into_iter()
        .map(|(path, _)| Candidate {
            api: HwApi::Vaapi,
            device: Some(path),
        })
        .collect()
}

/// The `/dev` entry names an NVIDIA driver exposes: `nvidiactl` for the
/// driver and `nvidiaN` per device.
fn nvidia_node(name: &str) -> bool {
    match name.strip_prefix("nvidia") {
        Some(rest) => {
            name == "nvidiactl" || (!rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        }
        None => false,
    }
}

/// A CUDA candidate only where the driver exposes a node: `PM_HWACCEL=nvdec`
/// on a host with no NVIDIA device asks for a decoder that cannot open, and
/// reporting it as available would claim a hardware decode that falls back to
/// software.
fn cuda_nodes() -> Vec<Candidate> {
    let present = std::fs::read_dir("/dev")
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| nvidia_node(&entry.file_name().to_string_lossy()))
        })
        .unwrap_or(false);
    let mut nodes = Vec::new();
    if present {
        nodes.push(Candidate {
            api: HwApi::Cuda,
            device: None,
        });
    }
    nodes
}

pub(crate) fn candidates() -> Vec<Candidate> {
    let mode = mode();
    if mode == Mode::Off {
        return vec![];
    }
    let prefer = selected_vendor();
    let vaapi = vaapi_nodes(prefer);
    match mode {
        Mode::Off => vec![],
        Mode::Nvdec => cuda_nodes(),
        Mode::Vaapi => vaapi,
        Mode::Auto => match prefer {
            Some(0x1002) | Some(0x8086) => vaapi.into_iter().chain(cuda_nodes()).collect(),
            Some(0x10de) => cuda_nodes().into_iter().chain(vaapi).collect(),
            _ => vaapi.into_iter().chain(cuda_nodes()).collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwaccel_mode_values() {
        assert_eq!(mode_value(None), Mode::Auto);
        assert_eq!(mode_value(Some("off")), Mode::Off);
        assert_eq!(mode_value(Some("VAAPI")), Mode::Vaapi);
        assert_eq!(mode_value(Some("nvdec")), Mode::Nvdec);
        assert_eq!(mode_value(Some("bogus")), Mode::Auto);
    }

    #[test]
    fn nvidia_device_nodes() {
        for name in ["nvidiactl", "nvidia0", "nvidia12"] {
            assert!(nvidia_node(name), "{name} names a driver device");
        }
        for name in [
            "nvidia",
            "nvidia0x",
            "card0",
            "renderD128",
            "nvidiactl0",
            "",
        ] {
            assert!(!nvidia_node(name), "{name} is not a driver device");
        }
    }

    #[test]
    fn gpu_adapter_vendor_hints() {
        assert_eq!(vendor_hint("nvidia"), Some(0x10de));
        assert_eq!(vendor_hint("amd"), Some(0x1002));
        assert_eq!(vendor_hint("Radeon 860M"), Some(0x1002));
        assert_eq!(vendor_hint("intel"), Some(0x8086));
        assert_eq!(vendor_hint("gb207m"), None);
    }
}
