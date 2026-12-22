use super::RenderNodeCpu;

#[cfg(feature = "wgpu")]
struct UnpremultiplyPipeline {
    render_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
}

/// Turns premultiplied colour into straight colour: each channel divided by the
/// pixel's alpha, clamped to the maximum.
///
/// A pixel that is fully transparent or fully opaque is left as it is, as `FFmpeg`'s
/// `unpremultiply` leaves it, so an opaque frame passes through unchanged.
#[derive(Default)]
pub struct UnpremultiplyNode {
    #[cfg(feature = "wgpu")]
    pipeline: std::sync::OnceLock<UnpremultiplyPipeline>,
}

impl UnpremultiplyNode {
    /// Creates the node.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl RenderNodeCpu for UnpremultiplyNode {
    fn process_cpu(&self, rgba: &mut [u8], _w: u32, _h: u32) {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            let a = u32::from(pixel[3]);
            if a == 0 || a == 255 {
                continue;
            }
            for c in &mut pixel[0..3] {
                // FFmpeg's integer formula, so this path and the CPU export agree.
                *c = u8::try_from((u32::from(*c) * 255 / a).min(255)).unwrap_or(u8::MAX);
            }
        }
    }
}

#[cfg(feature = "wgpu")]
impl UnpremultiplyNode {
    fn get_or_create_pipeline(
        &self,
        ctx: &crate::context::RenderContext,
    ) -> &UnpremultiplyPipeline {
        self.pipeline.get_or_init(|| {
            let device = &ctx.device;

            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Unpremultiply shader"),
                source: wgpu::ShaderSource::Wgsl(
                    include_str!("../shaders/unpremultiply.wgsl").into(),
                ),
            });

            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Unpremultiply BGL"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                }],
            });

            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Unpremultiply layout"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });

            let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Unpremultiply pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

            UnpremultiplyPipeline {
                render_pipeline,
                bind_group_layout: bgl,
            }
        })
    }
}

#[cfg(feature = "wgpu")]
impl super::RenderNode for UnpremultiplyNode {
    fn process(
        &self,
        inputs: &[&wgpu::Texture],
        outputs: &[&wgpu::Texture],
        ctx: &crate::context::RenderContext,
    ) {
        let Some(input) = inputs.first() else {
            log::warn!("UnpremultiplyNode::process called with no inputs");
            return;
        };
        let Some(output) = outputs.first() else {
            log::warn!("UnpremultiplyNode::process called with no outputs");
            return;
        };

        let pd = self.get_or_create_pipeline(ctx);
        let input_view = input.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = output.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Unpremultiply BG"),
            layout: &pd.bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&input_view),
            }],
        });

        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Unpremultiply pass"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Unpremultiply pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pd.render_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        ctx.queue.submit(std::iter::once(encoder.finish()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpremultiply_node_should_divide_colour_by_alpha() {
        // Red premultiplied at half alpha is 128; straight it is full red.
        let mut rgba = vec![128, 64, 0, 128, 10, 20, 30, 0, 10, 20, 30, 255];
        UnpremultiplyNode::new().process_cpu(&mut rgba, 3, 1);
        assert_eq!(&rgba[0..4], &[255, 127, 0, 128]);
        // Fully transparent and fully opaque pixels are left alone.
        assert_eq!(&rgba[4..12], &[10, 20, 30, 0, 10, 20, 30, 255]);
    }
}

#[cfg(all(test, feature = "wgpu"))]
mod gpu_tests {
    use super::*;
    use crate::context::RenderContext;
    use crate::graph::RenderGraph;
    use std::sync::Arc;

    /// A headless GPU context, or `None` when no adapter is available (CI).
    fn ctx() -> Option<Arc<RenderContext>> {
        match futures::executor::block_on(RenderContext::init()) {
            Ok(ctx) => Some(Arc::new(ctx)),
            Err(_) => None,
        }
    }

    #[test]
    fn unpremultiply_gpu_should_match_the_cpu_node_within_one_level() {
        let Some(ctx) = ctx() else {
            return;
        };
        let frame = vec![
            128, 64, 0, 128, 10, 20, 30, 0, 10, 20, 30, 255, 60, 30, 90, 200,
        ];
        let gpu = RenderGraph::new(Arc::clone(&ctx))
            .push(UnpremultiplyNode::new())
            .process_gpu(&frame, 4, 1)
            .expect("gpu unpremultiply");
        let mut cpu = frame.clone();
        UnpremultiplyNode::new().process_cpu(&mut cpu, 4, 1);
        for (i, (g, c)) in gpu.iter().zip(&cpu).enumerate() {
            assert!(g.abs_diff(*c) <= 1, "byte {i}: gpu {g}, cpu {c}");
        }
    }
}
