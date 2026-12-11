//! Persistent Vulkan pipeline caches (Linux).
//!
//! wgpu's cache object is process-local; this module keeps one per device,
//! loads its bytes from the XDG cache directory, and writes them back
//! atomically. Cache files carry a checksum; a damaged or oversized entry is
//! ignored, and wgpu's fallback validation turns an invalid payload into an
//! empty cache instead of a failure.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_CACHE_BYTES: u64 = 512 << 20;
const FILE_MAGIC: &[u8; 8] = b"PMPCCH01";
const FILE_HEADER_BYTES: usize = FILE_MAGIC.len() + 32;
const MAX_CACHE_FILE_BYTES: u64 = MAX_CACHE_BYTES + FILE_HEADER_BYTES as u64;
const KEEP_DEVICES: usize = 8;

/// Powermove's Linux cache root (`${XDG_CACHE_HOME:-$HOME/.cache}/powermove`).
#[cfg(target_os = "linux")]
pub fn cache_root() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("powermove"))
}

#[cfg(not(target_os = "linux"))]
pub fn cache_root() -> Option<PathBuf> {
    None
}

/// The cross-process GLSL translation cache folder used on Linux.
pub fn shader_cache_dir() -> Option<PathBuf> {
    cache_root().map(|root| root.join("shader-cache"))
}

fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

fn adapter_key(info: &wgpu::AdapterInfo, driver_version: Option<u32>) -> Option<String> {
    if info.backend != wgpu::Backend::Vulkan {
        return None;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for part in [
        info.name.as_bytes(),
        info.driver.as_bytes(),
        info.driver_info.as_bytes(),
        info.device_pci_bus_id.as_bytes(),
    ] {
        hash = fnv1a(part, hash);
        hash = fnv1a(&[0], hash);
    }
    if let Some(version) = driver_version {
        hash = fnv1a(&version.to_le_bytes(), hash);
        hash = fnv1a(&[0], hash);
    }
    hash = fnv1a(&info.vendor.to_le_bytes(), hash);
    hash = fnv1a(&info.device.to_le_bytes(), hash);
    let version = driver_version.map_or_else(String::new, |version| format!("-{version:08x}"));
    Some(format!(
        "vulkan-{:04x}-{:04x}{version}-{hash:016x}.bin",
        info.vendor, info.device
    ))
}

fn cache_path(
    root: &Path,
    info: &wgpu::AdapterInfo,
    driver_version: Option<u32>,
) -> Option<PathBuf> {
    Some(
        root.join("pipeline-cache")
            .join(adapter_key(info, driver_version)?),
    )
}

/// The Vulkan driver version reported through the adapter's HAL properties.
#[cfg(target_os = "linux")]
pub(crate) fn vulkan_driver_version(adapter: &wgpu::Adapter) -> Option<u32> {
    // SAFETY: the HAL adapter is only inspected through its public properties;
    // its raw handles are neither destroyed nor mutated.
    unsafe {
        adapter.as_hal::<wgpu_hal::api::Vulkan>().map(|hal| {
            hal.physical_device_capabilities()
                .properties()
                .driver_version
        })
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn vulkan_driver_version(_adapter: &wgpu::Adapter) -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
fn device_key(device: &wgpu::Device) -> Option<u64> {
    // SAFETY: only the address of the live HAL device is read. Every registry
    // entry keeps a strong wgpu::Device, so that allocation cannot be freed and
    // reused while it is a key.
    unsafe {
        device
            .as_hal::<wgpu_hal::api::Vulkan>()
            .map(|hal| std::ptr::from_ref(&*hal) as usize as u64)
    }
}

#[cfg(not(target_os = "linux"))]
fn device_key(_device: &wgpu::Device) -> Option<u64> {
    None
}

struct Entry {
    cache: wgpu::PipelineCache,
    path: PathBuf,
    saved_hash: Mutex<Option<blake3::Hash>>,
    _device: wgpu::Device,
}

struct Registry {
    entries: HashMap<u64, (u64, Arc<Entry>)>,
    next: u64,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            entries: HashMap::new(),
            next: 0,
        })
    })
}

fn device_header_key(info: &wgpu::AdapterInfo) -> [u8; 15] {
    let vendor = info.vendor.to_be_bytes();
    let device = info.device.to_be_bytes();
    [
        255, 255, 255, vendor[0], vendor[1], vendor[2], vendor[3], device[0], device[1], device[2],
        device[3], 255, 255, 255, 255,
    ]
}

fn has_avoidable_device_mismatch(data: &[u8], info: &wgpu::AdapterInfo) -> bool {
    // wgpu's header is big-endian: magic/version/abi, then one backend byte
    // and Vulkan's fifteen-byte vendor/device key. DeviceMismatch is the one
    // validation error wgpu treats as caller-avoidable even with fallback.
    data.len() >= 32 && (data[16] != info.backend as u8 || data[17..32] != device_header_key(info))
}

fn encode_cache_file(payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(FILE_HEADER_BYTES + payload.len());
    bytes.extend_from_slice(FILE_MAGIC);
    bytes.extend_from_slice(blake3::hash(payload).as_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn decode_cache_file(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < FILE_HEADER_BYTES || !bytes.starts_with(FILE_MAGIC) {
        return None;
    }
    let checksum = &bytes[FILE_MAGIC.len()..FILE_HEADER_BYTES];
    let payload = &bytes[FILE_HEADER_BYTES..];
    if payload.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let expected = blake3::hash(payload);
    if checksum != &expected.as_bytes()[..] {
        return None;
    }
    Some(payload)
}

fn read_cache_file(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CACHE_FILE_BYTES {
        return None;
    }
    decode_cache_file(&bytes)?;
    Some(bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("pipeline-cache"),
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, bytes)?;
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

fn save_entry(entry: &Entry) -> bool {
    let mut saved_hash = entry.saved_hash.lock().unwrap_or_else(|e| e.into_inner());
    let Some(data) = entry.cache.get_data() else {
        return false;
    };
    if data.len() as u64 > MAX_CACHE_BYTES {
        return false;
    }
    let hash = blake3::hash(&data);
    if *saved_hash == Some(hash) {
        return true;
    }
    if write_atomic(&entry.path, &encode_cache_file(&data)).is_err() {
        return false;
    }
    *saved_hash = Some(hash);
    true
}

fn install_in(
    device: &wgpu::Device,
    info: &wgpu::AdapterInfo,
    driver_version: Option<u32>,
    root: Option<&Path>,
) -> Option<Arc<Entry>> {
    if info.backend != wgpu::Backend::Vulkan
        || !device.features().contains(wgpu::Features::PIPELINE_CACHE)
    {
        return None;
    }
    let path = cache_path(root?, info, driver_version)?;
    let key = device_key(device)?;
    let mut registry = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, entry)) = registry.entries.get(&key) {
        return Some(entry.clone());
    }
    let file = read_cache_file(&path);
    let payload = file
        .as_ref()
        .map(|bytes| &bytes[FILE_HEADER_BYTES..])
        .filter(|data| !has_avoidable_device_mismatch(data, info));
    let initial_hash = payload.map(blake3::hash);
    // SAFETY: data read here is a checksummed payload previously written from
    // PipelineCache::get_data for this adapter key. wgpu validates its own
    // header and driver key because fallback is true.
    let cache = unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("powermove persistent pipeline cache"),
            data: payload,
            fallback: true,
        })
    };
    let entry = Arc::new(Entry {
        cache,
        path,
        saved_hash: Mutex::new(initial_hash),
        _device: device.clone(),
    });
    registry.next += 1;
    let inserted = registry.next;
    registry.entries.insert(key, (inserted, entry.clone()));
    while registry.entries.len() > KEEP_DEVICES {
        let oldest = registry
            .entries
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(key, _)| *key);
        let Some(oldest) = oldest else { break };
        registry.entries.remove(&oldest);
    }
    Some(entry)
}

/// Installs the device's persistent pipeline cache when the Vulkan device
/// has `Features::PIPELINE_CACHE`. Unsupported backends and devices are a
/// no-op, so macOS and uncached devices keep their existing behavior.
pub fn install(device: &wgpu::Device, info: &wgpu::AdapterInfo) -> bool {
    install_with_driver_version(device, info, None)
}

/// [`install`] using the adapter's identity and numeric driver version.
pub fn install_for_adapter(device: &wgpu::Device, adapter: &wgpu::Adapter) -> bool {
    install_with_driver_version(device, &adapter.get_info(), vulkan_driver_version(adapter))
}

/// [`install`] with the adapter's numeric driver version in the key.
pub(crate) fn install_with_driver_version(
    device: &wgpu::Device,
    info: &wgpu::AdapterInfo,
    driver_version: Option<u32>,
) -> bool {
    if std::env::var_os("PM_GPU_PIPELINE_CACHE").is_some_and(|v| v == "0") {
        return false;
    }
    install_in(device, info, driver_version, cache_root().as_deref()).is_some()
}

fn entry_for(device: &wgpu::Device) -> Option<Arc<Entry>> {
    let key = device_key(device)?;
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .get(&key)
        .map(|(_, entry)| entry.clone())
}

/// The process cache installed for `device`, for one pipeline descriptor.
/// Cloning the wgpu handle is cheap; the underlying driver cache is shared.
pub fn for_device(device: &wgpu::Device) -> Option<wgpu::PipelineCache> {
    entry_for(device).map(|entry| entry.cache.clone())
}

/// Writes any new pipeline data for `device` to disk atomically.
pub fn save_for_device(device: &wgpu::Device) -> bool {
    entry_for(device).is_some_and(|entry| save_entry(&entry))
}

/// Saves the device's cache when the owner of this token drops it.
pub struct SaveOnDrop(Option<Arc<Entry>>);

impl Drop for SaveOnDrop {
    fn drop(&mut self) {
        if let Some(entry) = &self.0 {
            save_entry(entry);
        }
    }
}

/// A token keeping the cache alive long enough for a final save. Renderers
/// hold one; pipeline creation itself only uses [`for_device`].
pub fn token(device: &wgpu::Device) -> Option<SaveOnDrop> {
    entry_for(device).map(|entry| SaveOnDrop(Some(entry)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(driver_info: &str) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: "adapter".into(),
            vendor: 0x1002,
            device: 0x1114,
            device_type: wgpu::DeviceType::IntegratedGpu,
            device_pci_bus_id: "0000:01:00.0".into(),
            driver: "radv".into(),
            driver_info: driver_info.into(),
            backend: wgpu::Backend::Vulkan,
            subgroup_min_size: 32,
            subgroup_max_size: 64,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn cache_key_changes_with_adapter_and_driver() {
        let base = info("driver 1");
        assert_eq!(adapter_key(&base, None), adapter_key(&base, None));
        let mut device = base.clone();
        device.device += 1;
        assert_ne!(adapter_key(&base, None), adapter_key(&device, None));
        let mut driver = base.clone();
        driver.driver_info = "driver 2".into();
        assert_ne!(adapter_key(&base, None), adapter_key(&driver, None));
        assert_ne!(adapter_key(&base, None), adapter_key(&base, Some(1)));
        assert_ne!(adapter_key(&base, Some(1)), adapter_key(&base, Some(2)));
        let mut backend = base.clone();
        backend.backend = wgpu::Backend::Metal;
        assert_eq!(adapter_key(&backend, None), None);
    }

    #[test]
    fn atomic_write_replaces_the_cache_file() {
        let root = std::env::temp_dir().join(format!(
            "pm-pipeline-cache-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("nested/cache.bin");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(root.join("nested")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_corrupt_payload_byte_falls_back_to_a_cold_compile() {
        let adapter = info("driver 1");
        let mut payload = vec![0; 32];
        payload[16] = wgpu::Backend::Vulkan as u8;
        payload[17..32].copy_from_slice(&device_header_key(&adapter));
        payload.extend_from_slice(b"pipeline data");
        assert!(!has_avoidable_device_mismatch(&payload, &adapter));

        let encoded = encode_cache_file(&payload);
        assert_eq!(decode_cache_file(&encoded), Some(payload.as_slice()));
        let mut corrupted = encoded;
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x80;
        assert_eq!(decode_cache_file(&corrupted), None);
    }

    #[test]
    fn an_oversized_cache_file_falls_back_to_a_cold_compile() {
        let root = std::env::temp_dir().join(format!(
            "pm-pipeline-cache-oversized-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("cache.bin");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_CACHE_FILE_BYTES + 1)
            .unwrap();
        assert!(read_cache_file(&path).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn corrupt_and_truncated_cache_data_fall_back_to_an_empty_cache() {
        let gpu = crate::Gpu::new("pipeline cache corruption test").unwrap();
        let root = std::env::temp_dir().join(format!(
            "pm-pipeline-cache-corrupt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = cache_path(&root, &gpu.info, None).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, encode_cache_file(b"corrupt")).unwrap();
        let key = device_key(&gpu.device).unwrap();
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .remove(&key);
        assert!(install_in(&gpu.device, &gpu.info, None, Some(&root)).is_some());
        assert!(for_device(&gpu.device).is_some());
        std::fs::write(&path, encode_cache_file(b"WGPUPLCH\x01")).unwrap();
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .remove(&key);
        assert!(install_in(&gpu.device, &gpu.info, None, Some(&root)).is_some());
        let _ = std::fs::remove_dir_all(root);
    }
}
