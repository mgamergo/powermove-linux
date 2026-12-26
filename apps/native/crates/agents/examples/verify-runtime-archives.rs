//! Verify/install public pinned macOS and Linux archives without executing them.
//! Run with the directory produced by scripts/capture-runtime-layout.py.
use pm_agents::runtime::{self, Arch, Os, Pin, Probe, Registry, Runtime};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};
struct Archive {
    pin: Pin,
    path: PathBuf,
}
impl Registry for Archive {
    fn metadata(&mut self, _: &str) -> io::Result<Value> {
        Ok(json!({
            "name": self.pin.package(),
            "version": self.pin.package_version(),
            "os": [match self.pin.os { Os::Macos => "darwin", Os::Linux => "linux" }],
            "cpu": [match self.pin.arch { Arch::Arm64 => "arm64", Arch::X64 => "x64" }],
            "dist": {"tarball": self.pin.url.clone(), "integrity": self.pin.integrity.clone()}
        }))
    }
    fn download(&mut self, _: &str) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(File::open(&self.path)?))
    }
}
struct HeaderProbe(String, Os);
impl Probe for HeaderProbe {
    fn version(&mut self, binary: &Path) -> io::Result<String> {
        let mut magic = [0; 4];
        File::open(binary)?.read_exact(&mut magic)?;
        let expected = match self.1 {
            Os::Macos => [0xcf, 0xfa, 0xed, 0xfe],
            Os::Linux => [0x7f, b'E', b'L', b'F'],
        };
        if magic != expected {
            return Err(io::Error::other(
                "Expected a native Mach-O or ELF executable",
            ));
        }
        Ok(self.0.clone())
    }
}
fn main() -> io::Result<()> {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| io::Error::other("Pass the public tarball fixture directory"))?,
    );
    for provider in [Runtime::Codex, Runtime::Claude] {
        for (os, system) in [(Os::Macos, "darwin"), (Os::Linux, "linux")] {
            for (arch, name) in [(Arch::Arm64, "arm64"), (Arch::X64, "x64")] {
                let pin = runtime::bundled_pin_for(provider, arch, os);
                let mut source = Archive {
                    pin: pin.clone(),
                    path: dir.join(format!("{}-{system}-{name}.tgz", provider.name())),
                };
                let root = dir.join(format!(
                    "verified-runtimes-{}-{system}-{name}",
                    provider.name()
                ));
                let binary = runtime::install_with(
                    &root,
                    "layout-check",
                    &pin,
                    &mut source,
                    &mut HeaderProbe(pin.version.clone(), os),
                    &mut |_| true,
                )?;
                if provider == Runtime::Codex {
                    let tree = binary.parent().unwrap().parent().unwrap();
                    for relative in ["bin/codex-code-mode-host", "codex-path/rg"] {
                        if !fs::metadata(tree.join(relative))?.is_file() {
                            return Err(io::Error::other("Native helper/resource is missing"));
                        }
                    }
                    if tree.join("codex-resources/voice").exists() {
                        return Err(io::Error::other("Excluded voice resource was installed"));
                    }
                }
                println!(
                    "{} {system} {name}: pinned URL, SRI, extraction and native header verified; no executable launched",
                    provider.name()
                );
            }
        }
    }
    Ok(())
}
