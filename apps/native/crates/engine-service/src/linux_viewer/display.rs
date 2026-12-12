//! Viewer-only presentation pass for Linux's wgpu presenter. This is the
//! equivalent of the channel branch in `viewer.metal`; it never changes the
//! rendered frame, only the texture handed to the window.
use crate::Channels;
use pm_render::CommandBracket;
use std::sync::Arc;
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    channels: u32,
    target_width: u32,
    target_height: u32,
    mastering_mode: u32,
    mastering_source: f32,
    mastering_target: f32,
    mastering_reference: f32,
    pad0: f32,
}

pub struct Renderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    targets: Vec<Arc<wgpu::Texture>>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Viewer channel display WGSL"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "{}\n{}",
                    pm_color::wgsl::CSS_GAMUT,
                    include_str!("display.wgsl")
                )
                .into(),
            ),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Viewer channel display bindings"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Viewer channel display layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Viewer channel display"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: pm_gpu::pipeline_cache::for_device(device).as_ref(),
        });
        Self {
            pipeline,
            layout,
            targets: Vec::new(),
        }
    }

    /// Scale `source` to presentation pixels and convert it for `channels`.
    /// The source is the renderer's pre-SDR-clip floating-point, display-encoded
    /// premultiplied frame. `span`, when timestamp queries are enabled, measures
    /// this pass as part of the preview's GPU cost.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &wgpu::Texture,
        channels: Channels,
        mastering: crate::color::Mastering,
        target_width: u32,
        target_height: u32,
        span: Option<&pm_export::gpu_time::GpuSpan>,
    ) -> anyhow::Result<Arc<wgpu::Texture>> {
        anyhow::ensure!(
            !matches!(mastering, crate::color::Mastering::Edr),
            "EDR output is unsupported by the Linux display pass"
        );
        let [
            mastering_mode,
            mastering_source,
            mastering_target,
            mastering_reference,
        ] = mastering.params()?;
        let (width, height) = (target_width.max(1), target_height.max(1));
        self.targets
            .retain(|t| t.width() == width && t.height() == height);
        let texture = if let Some(texture) = self.targets.iter().find(|t| Arc::strong_count(t) == 1)
        {
            texture.clone()
        } else {
            let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Viewer channel display target"),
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
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Viewer channel display params"),
            contents: bytemuck::bytes_of(&Params {
                channels: channels as u32,
                target_width: width,
                target_height: height,
                mastering_mode: mastering_mode as u32,
                mastering_source,
                mastering_target,
                mastering_reference,
                pad0: 0.,
            }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let source_view = source.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Viewer channel display bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        let target_view = texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        if let Some(span) = span {
            span.begin(&mut encoder);
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Viewer channel display pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some(span) = span {
            span.end(&mut encoder, &target_view);
        }
        queue.submit([encoder.finish()]);
        Ok(texture)
    }
}

/// CPU reference of the display-only channel algebra for deterministic tests.
/// Input and output are display-encoded premultiplied values after the SDR
/// delivery clip; range classification itself is tested on the GPU because it
/// reads the unclipped floating-point source.
#[cfg(test)]
pub(crate) fn channel_pixel(input: [f32; 4], channels: Channels) -> [f32; 4] {
    let [r, g, b, a] = input;
    let source = if a > 0. {
        [r / a, g / a, b / a]
    } else {
        [0.; 3]
    };
    let (v, alpha) = match channels {
        Channels::Rgb => (source, a),
        Channels::Red | Channels::Green | Channels::Blue => {
            let x = source[channels as usize - 1];
            ([x, x, x], 1.)
        }
        Channels::Alpha => ([a, a, a], 1.),
        Channels::AlphaOverlay => {
            let m = 0.5 * (1. - a);
            (
                [
                    source[0] * a * (1. - m) + m,
                    source[1] * a * (1. - m),
                    source[2] * a * (1. - m),
                ],
                1.,
            )
        }
        Channels::RangeOverlay => (source, a),
    };
    [v[0] * alpha, v[1] * alpha, v[2] * alpha, alpha]
}

#[cfg(test)]
mod tests {
    use super::{Channels, FORMAT, Renderer, channel_pixel};

    #[test]
    fn channel_modes_match_the_presenter_algebra() {
        let p = [0.4, 0.2, 0.1, 0.5];
        assert_eq!(channel_pixel(p, Channels::Rgb), p);
        assert_eq!(channel_pixel(p, Channels::Red), [0.8, 0.8, 0.8, 1.]);
        assert_eq!(channel_pixel(p, Channels::Green), [0.4, 0.4, 0.4, 1.]);
        assert_eq!(channel_pixel(p, Channels::Blue), [0.2, 0.2, 0.2, 1.]);
        assert_eq!(channel_pixel(p, Channels::Alpha), [0.5, 0.5, 0.5, 1.]);
        let overlay = channel_pixel(p, Channels::AlphaOverlay);
        assert_eq!(overlay[3], 1.);
        assert!(overlay[0] > overlay[1] && overlay[1] > overlay[2]);
    }

    fn dec(v: f32) -> f32 {
        let m = v.abs();
        v.signum()
            * if m <= 0.04045 {
                m / 12.92
            } else {
                ((m + 0.055) / 1.055).powf(2.4)
            }
    }

    fn pq(n: f32) -> f32 {
        let y = (n.max(0.) / 10000.).powf(2610. / 16384.);
        ((3424. / 4096. + 2413. / 128. * y) / (1. + 2392. / 128. * y)).powf(2523. / 32.)
    }

    fn unpq(e: f32) -> f32 {
        let p = e.max(0.).powf(32. / 2523.);
        10000.
            * ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p)).powf(16384. / 2610.)
    }

    fn eetf(n: f32, source: f32, target: f32) -> f32 {
        let pw = pq(source);
        let m = pq(target) / pw;
        let e = (pq(n) / pw).clamp(0., 1.);
        let k = 1.5 * m - 0.5;
        if m >= 1. || e < k {
            return unpq(e * pw);
        }
        let t = (e - k) / (1. - k);
        let t2 = t * t;
        let t3 = t2 * t;
        unpq(
            ((2. * t3 - 3. * t2 + 1.) * k
                + (t3 - 2. * t2 + t) * (1. - k)
                + (-2. * t3 + 3. * t2) * m)
                * pw,
        )
    }

    fn hlg(l: f32) -> f32 {
        if l <= 1. / 12. {
            (3. * l.max(0.)).sqrt()
        } else {
            0.17883277 * (12. * l - 0.28466892).ln() + 0.55991073
        }
    }

    fn unhlg(e: f32) -> f32 {
        if e <= 0.5 {
            e.max(0.) * e.max(0.) / 3.
        } else {
            (((e - 0.55991073) / 0.17883277).exp() + 0.28466892) / 12.
        }
    }

    #[test]
    fn pq_encode_decode_round_trips_known_light() {
        for (nits, encoded) in [
            (100., 0.50807842),
            (203., 0.58068888),
            (1000., 0.75182710),
            (10_000., 1.),
        ] {
            assert!(
                (pq(nits) - encoded).abs() < 0.00001,
                "PQ inverse EOTF at {nits} cd/m²: {} != {encoded}",
                pq(nits)
            );
            assert!(
                (unpq(pq(nits)) - nits).abs() < nits * 0.0001,
                "PQ round trip at {nits} cd/m²"
            );
        }
        assert_eq!(unpq(0.), 0., "PQ signal zero is display black");
    }

    #[test]
    fn hlg_encode_decode_round_trips_known_scene_light() {
        for (scene, encoded) in [
            (0., 0.),
            (0.01, 0.17320508),
            (1. / 12., 0.5),
            (0.203, 0.69691215),
            (1., 1.),
        ] {
            assert!(
                (hlg(scene) - encoded).abs() < 0.000001,
                "HLG OETF at scene light {scene}: {} != {encoded}",
                hlg(scene)
            );
            assert!(
                (unhlg(hlg(scene)) - scene).abs() < 0.000001,
                "HLG round trip at scene light {scene}"
            );
        }
    }

    /// CPU reference of the WGSL HDR branch, for the same premultiplied,
    /// display-encoded input the presenter receives.
    fn mastering_pixel(encoded: [f32; 3], mastering: crate::color::Mastering) -> [f32; 3] {
        let [mode, source, target, reference] = mastering.params().unwrap();
        let linear = encoded.map(dec);
        let p3 = [
            0.8224621 * linear[0] + 0.1775380 * linear[1],
            0.0331941 * linear[0] + 0.9668058 * linear[1],
            0.0170827 * linear[0] + 0.0723974 * linear[1] + 0.9105199 * linear[2],
        ];
        let mut c = [
            (0.753833 * p3[0] + 0.198597 * p3[1] + 0.047570 * p3[2]) * reference,
            (0.045744 * p3[0] + 0.941777 * p3[1] + 0.012479 * p3[2]) * reference,
            (-0.001210 * p3[0] + 0.017602 * p3[1] + 0.983609 * p3[2]) * reference,
        ];
        c = c.map(|v| eetf(v, source, target));
        if mode == 1. {
            return c.map(pq);
        }
        c = c.map(|v| (v / target).max(0.));
        let y = 0.2627 * c[0] + 0.6780 * c[1] + 0.0593 * c[2];
        let gamma = 1.2 + 0.42 * (target / 1000.).log10();
        let scale = if y > 0. { y.powf(1. / gamma - 1.) } else { 0. };
        c.map(|v| hlg(v * scale))
    }

    #[test]
    fn pq_white_matches_the_shared_st2084_inverse_eotf() {
        let mastering = crate::color::Mastering::Pq {
            source_peak: 1000.,
            target_peak: 1000.,
        };
        let encoded = mastering_pixel([1., 1., 1.], mastering);
        let expected = pm_color::tonemap::pq_inverse_eotf(203.) as f32;
        for channel in encoded {
            assert!(
                (channel - expected).abs() < 0.00001,
                "PQ reference white {channel} != {expected}"
            );
        }
    }

    #[test]
    fn bt2390_rolloff_matches_the_shared_reference_math() {
        let encoded = pq(eetf(1000., 4000., 203.));
        let shared = pm_color::tonemap::eetf(pm_color::tonemap::pq_inverse_eotf(1000.), 4000.);
        assert!(
            (f64::from(encoded) - shared).abs() < 0.0001,
            "BT.2390 encoded output {encoded} != shared reference {shared}"
        );
    }

    #[test]
    fn hlg_white_matches_the_inverse_ootf_reference_math() {
        let mastering = crate::color::Mastering::Hlg {
            source_peak: 1000.,
            target_peak: 1000.,
        };
        let encoded = mastering_pixel([1., 1., 1.], mastering);
        let normalized: f32 = 203. / 1000.;
        let scene = normalized * normalized.powf(1. / 1.2 - 1.);
        let expected = pm_color::tonemap::hlg_oetf(scene as f64) as f32;
        for channel in encoded {
            assert!(
                (channel - expected).abs() < 0.00001,
                "HLG reference white {channel} != {expected}"
            );
        }
    }

    fn gpu(what: &str) -> Option<pm_gpu::Gpu> {
        match pm_gpu::Gpu::new(what) {
            Ok(gpu) => Some(gpu),
            Err(error) => {
                eprintln!("NOT RUN: no usable headless GPU adapter for {what}: {error}");
                None
            }
        }
    }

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
            label: Some("display test readback"),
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

    fn rgba16_source(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        pixels: &[f32],
    ) -> wgpu::Texture {
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("display test source"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let texels: Vec<half::f16> = pixels.iter().map(|v| half::f16::from_f32(*v)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(texels.as_ptr().cast::<u8>(), size_of_val(texels.as_slice()))
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        texture
    }

    #[test]
    fn gpu_pass_runs_every_mode_and_reads_back_pixels() {
        let _gpu = pm_gpu::test_admission::acquire();
        let Some(gpu) = gpu("viewer channel display test") else {
            return;
        };
        eprintln!(
            "viewer channel display adapter: {} ({:?})",
            gpu.info.name, gpu.info.backend
        );
        let (width, height) = (2u32, 1u32);
        let source = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("display test source"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // Premultiplied display-encoded input: opaque (0.8, 0.4, 0.2), then
        // half-alpha straight (0.2, 0.4, 1.2). The last channel is over SDR
        // white before presentation's delivery clip.
        let texels = [
            half::f16::from_f32(0.8),
            half::f16::from_f32(0.4),
            half::f16::from_f32(0.2),
            half::f16::from_f32(1.0),
            half::f16::from_f32(0.1),
            half::f16::from_f32(0.2),
            half::f16::from_f32(0.6),
            half::f16::from_f32(0.5),
        ];
        let bytes = unsafe {
            std::slice::from_raw_parts(texels.as_ptr().cast::<u8>(), size_of_val(&texels))
        };
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &source,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let mut renderer = Renderer::new(&gpu.device);
        for mode in [
            Channels::Rgb,
            Channels::Red,
            Channels::Green,
            Channels::Blue,
            Channels::Alpha,
            Channels::AlphaOverlay,
            Channels::RangeOverlay,
        ] {
            let out = renderer
                .render(
                    &gpu.device,
                    &gpu.queue,
                    &source,
                    mode,
                    crate::color::Mastering::LinearP3,
                    width,
                    height,
                    None,
                )
                .unwrap();
            let px = read_rgba(&gpu.device, &gpu.queue, &out, width, height);
            assert_eq!(out.format(), FORMAT);
            match mode {
                Channels::Rgb => {
                    assert!((px[0] as i32 - 204).abs() <= 1, "rgb red: {px:?}");
                    assert!((px[7] as i32 - 128).abs() <= 1, "rgb alpha: {px:?}");
                    assert!(
                        px[6] <= 128,
                        "SDR delivery clips the over-range blue channel: {px:?}"
                    );
                }
                Channels::Red => {
                    assert_eq!(px[3], 255);
                    assert_eq!(px[7], 255);
                    assert!(
                        (px[4] as i32 - 68).abs() <= 2,
                        "red follows the gamut-mapped delivered colour: {px:?}"
                    );
                }
                Channels::Green | Channels::Blue | Channels::Alpha | Channels::AlphaOverlay => {
                    assert_eq!(px[3], 255);
                    assert_eq!(px[7], 255);
                }
                Channels::RangeOverlay => {
                    assert!(
                        px[4] > px[5] * 2 && px[6] > px[5] * 2,
                        "over-range tint: {px:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpu_sdr_output_is_byte_exact_and_hdr_encodes_reference_pixels() {
        let _gpu = pm_gpu::test_admission::acquire();
        let Some(gpu) = gpu("viewer display regression test") else {
            return;
        };
        let mut renderer = Renderer::new(&gpu.device);

        let (width, height) = (2u32, 1u32);
        let source = rgba16_source(
            &gpu.device,
            &gpu.queue,
            width,
            height,
            // Alpha is just above one half so the premultiplied output does
            // not sit on a Vulkan driver's unorm rounding tie.
            &[0.8, 0.4, 0.2, 1.0, 0.1002, 0.2004, 0.6012, 0.501],
        );
        let out = renderer
            .render(
                &gpu.device,
                &gpu.queue,
                &source,
                Channels::Rgb,
                crate::color::Mastering::LinearP3,
                width,
                height,
                None,
            )
            .unwrap();
        let px = read_rgba(&gpu.device, &gpu.queue, &out, width, height);
        assert_eq!(
            px,
            vec![204, 102, 51, 255, 34, 59, 128, 128],
            "the SDR presentation bytes are the regression fixture"
        );

        let (width, height) = (2u32, 1u32);
        // The first pixel is chromatic display-encoded light above SDR white;
        // HDR mastering must not take the SDR delivery clip before encoding
        // it. The second is gray light near the 1000 cd/m² target, so the
        // 4000-to-1000 cd/m² cases exercise the BT.2390 rolloff without HLG's
        // inverse OOTF leaving the unorm presentation range.
        let input = [0.8, 0.4, 1.2, 1.0, 2.0, 2.0, 2.0, 1.0];
        let source = rgba16_source(&gpu.device, &gpu.queue, width, height, &input);
        for mastering in [
            crate::color::Mastering::Pq {
                source_peak: 1000.,
                target_peak: 1000.,
            },
            crate::color::Mastering::Pq {
                source_peak: 4000.,
                target_peak: 1000.,
            },
            crate::color::Mastering::Hlg {
                source_peak: 1000.,
                target_peak: 1000.,
            },
            crate::color::Mastering::Hlg {
                source_peak: 4000.,
                target_peak: 1000.,
            },
        ] {
            let out = renderer
                .render(
                    &gpu.device,
                    &gpu.queue,
                    &source,
                    Channels::Rgb,
                    mastering,
                    width,
                    height,
                    None,
                )
                .unwrap();
            let px = read_rgba(&gpu.device, &gpu.queue, &out, width, height);
            for pixel in 0..2 {
                let expected = mastering_pixel(
                    [input[pixel * 4], input[pixel * 4 + 1], input[pixel * 4 + 2]],
                    mastering,
                );
                for channel in 0..3 {
                    let byte = (expected[channel] * 255.).round() as i32;
                    let actual = px[pixel * 4 + channel];
                    assert!(
                        (actual as i32 - byte).abs() <= 2,
                        "{mastering:?} pixel {pixel} channel {channel}: gpu {actual} reference {byte} ({expected:?})"
                    );
                }
                assert_eq!(px[pixel * 4 + 3], 255);
            }
        }
    }
}
