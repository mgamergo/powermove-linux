# Powermove native engine

Rust workspace for the native engine. The design and plan are in
[`docs/rust-engine.md`](../docs/rust-engine.md).

```sh
source engine/env.sh        # pinned toolchain (rustup, see rust-toolchain.toml)
cd engine && cargo build
```

Crates map to the plan's crate table (section 4). Contracts live in `pm-protocol`
with RFCs in `docs/engine/rfcs/`.

On Linux, native offscreen rendering uses Vulkan. Set `PM_GPU_ADAPTER=nvidia`
or `PM_GPU_ADAPTER=amd` to select by vendor, or set it to a case-insensitive
substring of the device name, such as `radeon 860m`. An unmatched value reports
the available Vulkan devices. With the variable unset, wgpu selects a
high-performance adapter.

### Linux GPU tests

Running many Studio path tracers at once can exhaust Vulkan driver memory even
with small test images. The Studio and scene3d GPU fixtures acquire one shared
slot before creating devices, keeping it until their renderers drop. This
leaves CPU tests parallel. For new GPU-heavy tests, enable `pm-gpu`'s
`test-admission` feature in dev-dependencies and place
`let _gpu = pm_gpu::test_admission::acquire();` at the start of the test.
Acquire only once, even when comparing multiple renderers.

On Linux the slot spans test binaries and checkouts that share the same
`XDG_RUNTIME_DIR`. Without that directory it covers one process, so run one
GPU test binary at a time. For suites without guards, use `-- --test-threads=1`.
Cargo's `-j` controls build jobs separately. For isolated shader caches, point
`XDG_CACHE_HOME` at a disposable directory while keeping `XDG_RUNTIME_DIR`
shared.
