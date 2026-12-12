//! Viewer-only compositor pass. Geometry arrives in device pixels so a
//! handle keeps its screen size at every composition zoom.
use std::sync::Arc;
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4
];

pub type Color = [f32; 4];

pub enum Primitive {
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        color: Color,
    },
    Mark {
        center: [f32; 2],
        radius: f32,
        circle: bool,
        fill: Color,
        stroke: Color,
        width: f32,
    },
    Arrow {
        tip: [f32; 2],
        direction: [f32; 2],
        length: f32,
        color: Color,
    },
}

pub struct Renderer {
    pipeline: wgpu::RenderPipeline,
    targets: Vec<Arc<wgpu::Texture>>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Viewer overlay WGSL"),
            source: wgpu::ShaderSource::Wgsl(include_str!("overlay.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Viewer overlay"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 20 * 4,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &ATTRIBUTES,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: pm_gpu::pipeline_cache::for_device(device).as_ref(),
        });
        Self {
            pipeline,
            targets: Vec::new(),
        }
    }

    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        [width, height]: [u32; 2],
        primitives: impl IntoIterator<Item = Primitive>,
    ) -> Option<Arc<wgpu::Texture>> {
        if width == 0 || height == 0 {
            return None;
        }
        let mut bytes = Vec::new();
        for primitive in primitives {
            let (mut quad, shape, style, fill, stroke) = primitive.parameters();
            if !quad
                .iter()
                .chain(&shape)
                .chain(&style)
                .chain(&fill)
                .chain(&stroke)
                .all(|v| v.is_finite())
                || quad[2] <= 0.
                || quad[3] <= 0.
                || quad[0] >= width as f32
                || quad[1] >= height as f32
            {
                continue;
            }
            for i in [0, 2] {
                quad[i] = (quad[i] / width as f32 * 2. - 1.).clamp(-1., 1.);
            }
            for i in [1, 3] {
                quad[i] = (1. - quad[i] / height as f32 * 2.).clamp(-1., 1.);
            }
            bytes.extend(
                quad.into_iter()
                    .chain(shape)
                    .chain(style)
                    .chain(fill)
                    .chain(stroke)
                    .flat_map(f32::to_ne_bytes),
            );
        }
        if bytes.is_empty() {
            return None;
        }
        self.targets
            .retain(|t| t.width() == width && t.height() == height);
        let texture = if let Some(texture) = self.targets.iter().find(|t| Arc::strong_count(t) == 1)
        {
            texture.clone()
        } else {
            let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Transparent viewer overlay"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }));
            self.targets.push(texture.clone());
            texture
        };
        let instances = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Viewer overlay primitives"),
            contents: &bytes,
            usage: wgpu::BufferUsages::VERTEX,
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Viewer overlay pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, instances.slice(..));
            pass.draw(0..4, 0..(bytes.len() / (20 * 4)) as u32);
        }
        queue.submit([encoder.finish()]);
        Some(texture)
    }
}

impl Primitive {
    fn parameters(self) -> ([f32; 4], [f32; 4], [f32; 4], Color, Color) {
        match self {
            Self::Line {
                from: [ax, ay],
                to: [bx, by],
                width,
                color,
            } => {
                let pad = width / 2. + 1.;
                (
                    [
                        ax.min(bx) - pad,
                        ay.min(by) - pad,
                        ax.max(bx) + pad,
                        ay.max(by) + pad,
                    ],
                    [ax, ay, bx, by],
                    [0., width / 2., 0., 0.],
                    color,
                    [0.; 4],
                )
            }
            Self::Mark {
                center: [x, y],
                radius,
                circle,
                fill,
                stroke,
                width,
            } => {
                let pad = radius + width / 2. + 1.;
                (
                    [x - pad, y - pad, x + pad, y + pad],
                    [x, y, 0., 0.],
                    [if circle { 2. } else { 1. }, radius, width, 0.],
                    fill,
                    stroke,
                )
            }
            Self::Arrow {
                tip: [x, y],
                direction: [dx, dy],
                length,
                color,
            } => {
                let pad = length * 1.2 + 1.;
                (
                    [x - pad, y - pad, x + pad, y + pad],
                    [x, y, dx, dy],
                    [3., length, 0., 0.],
                    color,
                    [0.; 4],
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Primitive, Renderer};

    fn read_rgba(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let size = u64::from(stride) * u64::from(height);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay test readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let submission = queue.submit([encoder.finish()]);
        let slice = buffer.slice(..size);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let mut out = vec![0; (width * height * 4) as usize];
        for row in 0..height as usize {
            let from = row * stride as usize;
            let to = row * width as usize * 4;
            out[to..to + width as usize * 4]
                .copy_from_slice(&data[from..from + width as usize * 4]);
        }
        drop(data);
        buffer.unmap();
        out
    }

    #[test]
    fn offscreen_line_overlay_matches_reference_pixels_within_tolerance() {
        let _gpu = pm_gpu::test_admission::acquire();
        let gpu = match pm_gpu::Gpu::new("viewer overlay test") {
            Ok(gpu) => gpu,
            Err(error) => {
                eprintln!(
                    "NOT RUN: no usable headless GPU adapter for viewer overlay test: {error}"
                );
                return;
            }
        };
        let (width, height) = (8, 8);
        let mut renderer = Renderer::new(&gpu.device);
        let texture = renderer
            .render(
                &gpu.device,
                &gpu.queue,
                [width, height],
                [Primitive::Line {
                    from: [1., 4.],
                    to: [7., 4.],
                    width: 2.,
                    color: [1., 0., 0., 1.],
                }],
            )
            .unwrap();
        let pixels = read_rgba(&gpu.device, &gpu.queue, &texture, width, height);
        let at = |x: usize, y: usize| &pixels[(y * width as usize + x) * 4..][..4];
        let center = at(4, 4);
        // The mathematical reference is opaque premultiplied red at the line's
        // centre; allow rasterization and integer rounding tolerance.
        for (actual, expected) in center.iter().copied().zip([255, 0, 0, 255]) {
            assert!(
                actual.abs_diff(expected) <= 8,
                "centre pixel {center:?}, expected within 8 of [255, 0, 0, 255]"
            );
        }
        let away = at(4, 1);
        assert!(away[3] <= 8, "away pixel must stay transparent: {away:?}");
    }
}
