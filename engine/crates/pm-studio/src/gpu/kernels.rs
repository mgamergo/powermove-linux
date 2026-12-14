//! Shader variants share a tracing core. Compile each entry on first use so
//! picking a surface never has to compile path tracing, caustics or denoising.
use std::sync::{Arc, OnceLock};
use wgpu::{BindGroupLayout, ComputePipeline, Device, PipelineLayout, ShaderModule};

const PORTABLE: &str = r#"
fn intersect_from(ro: vec3f, rd: vec3f, minimum: f32, tmax: f32, any: bool) -> Hit {
  return intersect_bvh_from(ro, rd, minimum, tmax, any);
}
"#;

const UNIFORM_LIGHTS: &str = r#"
fn begin_sampling(idx: u32) {}
fn sample_lights(p: vec3f, n: vec3f, v: vec3f, m: Material, w: Lobes, floor_hit: bool) -> vec3f {
  return sample_lights_uniform(p, n, v, m, w, floor_hit);
}
"#;

fn assemble(hardware: bool, lighting: &str) -> String {
    let (header, traversal) = if hardware {
        (
            "enable wgpu_ray_query;",
            include_str!("../shaders/ray-query.wgsl"),
        )
    } else {
        ("", PORTABLE)
    };
    [
        header,
        include_str!("../shaders/trace.wgsl"),
        traversal,
        lighting,
    ]
    .join("\n")
}

pub(super) fn trace_source(hardware: bool) -> String {
    assemble(hardware, UNIFORM_LIGHTS)
}

pub(super) fn trace_reservoirs() -> String {
    assemble(true, include_str!("../shaders/resampled.wgsl"))
}

fn tracer_source(hardware: bool) -> String {
    // Query outputs occupy group 2, bindings 0 and 1. Hardware traversal
    // reserves group 1 for its acceleration structure.
    let group = if hardware { 2 } else { 1 };
    let mut source = trace_source(hardware);
    source.push_str(&format!(
        "\n@group({group}) @binding(2) var<storage, read_write> aov: array<vec4f>;\n"
    ));
    source.push_str(include_str!("../shaders/aov.wgsl"));
    source.push('\n');
    source.push_str(include_str!("../shaders/query.wgsl"));
    source
}

pub(super) struct Program {
    device: Device,
    label: &'static str,
    source: fn() -> String,
    compiled: OnceLock<ShaderModule>,
}

impl Program {
    pub fn shared(device: &Device, label: &'static str, source: fn() -> String) -> Arc<Self> {
        Arc::new(Self {
            device: device.clone(),
            label,
            source,
            compiled: OnceLock::new(),
        })
    }

    pub fn kernel(self: &Arc<Self>, entry: &'static str, groups: &[&BindGroupLayout]) -> Kernel {
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: &groups.iter().copied().map(Some).collect::<Vec<_>>(),
                immediate_size: 0,
            });
        Kernel {
            program: self.clone(),
            layout,
            entry,
            compiled: OnceLock::new(),
        }
    }
}

pub(super) struct Kernel {
    program: Arc<Program>,
    layout: PipelineLayout,
    entry: &'static str,
    compiled: OnceLock<ComputePipeline>,
}

impl Kernel {
    pub fn module(&self) -> &ShaderModule {
        let p = &self.program;
        p.compiled.get_or_init(|| {
            p.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(p.label),
                source: wgpu::ShaderSource::Wgsl((p.source)().into()),
            })
        })
    }

    pub fn get(&self) -> &ComputePipeline {
        self.compiled.get_or_init(|| {
            let device = &self.program.device;
            let cache = pm_gpu::pipeline_cache::for_device(device);
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(self.entry),
                layout: Some(&self.layout),
                module: self.module(),
                entry_point: Some(self.entry),
                compilation_options: Default::default(),
                cache: cache.as_ref(),
            })
        })
    }
}

pub(super) struct Tracer {
    pub main: Kernel,
    pub photons: Kernel,
    pub aovs: Kernel,
}

impl Tracer {
    pub fn new(
        device: &Device,
        trace: &BindGroupLayout,
        rays: Option<&BindGroupLayout>,
        aov: &BindGroupLayout,
    ) -> Self {
        let mut groups = vec![trace];
        let program = if let Some(layout) = rays {
            groups.push(layout);
            Program::shared(device, "trace rt", || tracer_source(true))
        } else {
            Program::shared(device, "trace", || tracer_source(false))
        };
        let main = program.kernel("main", &groups);
        let photons = program.kernel("photons", &groups);
        groups.push(aov);
        Self {
            main,
            photons,
            aovs: program.kernel("aovs", &groups),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    #[test]
    fn every_tracing_program_validates_without_requiring_ray_hardware() {
        for source in [
            tracer_source(false),
            tracer_source(true),
            trace_reservoirs(),
            format!(
                "{}\n{}",
                trace_source(false),
                include_str!("../shaders/metalfx-guides.wgsl")
            ),
            format!(
                "{}\n{}",
                trace_source(true),
                include_str!("../shaders/metalfx-guides.wgsl")
            ),
        ] {
            let module = wgsl::parse_str(&source)
                .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
            Validator::new(ValidationFlags::all(), Capabilities::all())
                .validate(&module)
                .unwrap();
        }
    }
}
