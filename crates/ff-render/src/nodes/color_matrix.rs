//! A 3x3 colour matrix on RGB.
//!
//! Each output channel is a weighted sum of the input's red, green and blue, which is
//! what a hue rotation in YCbCr, a channel mix or a greyscale is once its conversion
//! to and from RGB is folded in. The matrix works on the stored (non-linearised)
//! values, as the other colour nodes do, and keeps alpha.

use super::RenderNodeCpu;

#[cfg(feature = "wgpu")]
use super::blur::{create_uniform, fullscreen_pipeline, run_fullscreen, texture_entry};

/// Applies `rows`, a row-major 3x3 matrix, to every pixel's RGB.
pub struct ColorMatrixNode {
    /// `rows[i]` weights red, green and blue into output channel `i`.
    pub rows: [[f32; 3]; 3],
    #[cfg(feature = "wgpu")]
    pipeline: std::sync::OnceLock<ColorMatrixPipeline>,
}

impl ColorMatrixNode {
    /// A node applying `rows`.
    #[must_use]
    pub fn new(rows: [[f32; 3]; 3]) -> Self {
        Self {
            rows,
            #[cfg(feature = "wgpu")]
            pipeline: std::sync::OnceLock::new(),
        }
    }
}

impl RenderNodeCpu for ColorMatrixNode {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn process_cpu(&self, rgba: &mut [u8], _w: u32, _h: u32) {
        for px in rgba.as_chunks_mut::<4>().0 {
            let c = [px[0], px[1], px[2]].map(|v| f32::from(v) / 255.0);
            for (out, row) in px.iter_mut().zip(self.rows) {
                let v = row[0] * c[0] + row[1] * c[1] + row[2] * c[2];
                *out = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
}

#[cfg(feature = "wgpu")]
struct ColorMatrixPipeline {
    render_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buf: wgpu::Buffer,
}

#[cfg(feature = "wgpu")]
impl ColorMatrixNode {
    fn get_or_create_pipeline(&self, ctx: &crate::context::RenderContext) -> &ColorMatrixPipeline {
        self.pipeline.get_or_init(|| {
            let device = &ctx.device;
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("ColorMatrix shader"),
                source: wgpu::ShaderSource::Wgsl(
                    include_str!("../shaders/color_matrix.wgsl").into(),
                ),
            });
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("ColorMatrix BGL"),
                entries: &[texture_entry(0), uniform_entry(1)],
            });
            let render_pipeline = fullscreen_pipeline(device, &shader, &bgl, "ColorMatrix");
            let uniform_buf = create_uniform(device, "ColorMatrix uniforms", 48);
            // Three rows, each padded to four floats as WGSL lays out a vec4.
            let mut bytes = [0u8; 48];
            for (i, row) in self.rows.iter().enumerate() {
                for (j, v) in row.iter().enumerate() {
                    let at = i * 16 + j * 4;
                    bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            ctx.queue.write_buffer(&uniform_buf, 0, &bytes);
            ColorMatrixPipeline {
                render_pipeline,
                bind_group_layout: bgl,
                uniform_buf,
            }
        })
    }
}

#[cfg(feature = "wgpu")]
impl super::RenderNode for ColorMatrixNode {
    fn process(
        &self,
        inputs: &[&wgpu::Texture],
        outputs: &[&wgpu::Texture],
        ctx: &crate::context::RenderContext,
    ) {
        let Some(input) = inputs.first() else {
            log::warn!("ColorMatrixNode::process called with no inputs");
            return;
        };
        let Some(output) = outputs.first() else {
            log::warn!("ColorMatrixNode::process called with no outputs");
            return;
        };
        let pd = self.get_or_create_pipeline(ctx);
        let input_view = input.create_view(&wgpu::TextureViewDescriptor::default());
        let output_view = output.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ColorMatrix BG"),
            layout: &pd.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&input_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: pd.uniform_buf.as_entire_binding(),
                },
            ],
        });
        run_fullscreen(
            ctx,
            &pd.render_pipeline,
            &bind_group,
            &output_view,
            "ColorMatrix pass",
        );
    }
}

#[cfg(feature = "wgpu")]
fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_should_keep_the_pixel() {
        let node = ColorMatrixNode::new([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let mut rgba = vec![200u8, 100, 50, 128];
        node.process_cpu(&mut rgba, 1, 1);
        assert_eq!(rgba, [200, 100, 50, 128]);
    }

    #[test]
    fn a_row_should_weight_the_input_channels() {
        // Mutation: a transposed matrix reads the columns and swaps red and blue here.
        let node = ColorMatrixNode::new([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
        let mut rgba = vec![200u8, 100, 50, 255];
        node.process_cpu(&mut rgba, 1, 1);
        assert_eq!(rgba, [50, 100, 200, 255]);
    }
}

#[cfg(all(test, feature = "wgpu"))]
mod gpu_tests {
    use super::*;
    use crate::context::RenderContext;
    use crate::graph::RenderGraph;
    use std::sync::Arc;

    #[test]
    fn the_gpu_should_apply_rows_as_the_cpu_does() {
        let Ok(ctx) = futures::executor::block_on(RenderContext::init()) else {
            return;
        };
        let rows = [[0.0, 0.0, 1.0], [0.5, 0.5, 0.0], [1.0, 0.0, 0.0]];
        let frame = vec![200u8, 100, 50, 255];
        let gpu = RenderGraph::new(Arc::new(ctx))
            .push(ColorMatrixNode::new(rows))
            .process_gpu(&frame, 1, 1)
            .expect("gpu colour matrix");
        let mut cpu = frame.clone();
        ColorMatrixNode::new(rows).process_cpu(&mut cpu, 1, 1);
        for (g, c) in gpu.iter().zip(&cpu) {
            assert!(g.abs_diff(*c) <= 1, "gpu {gpu:?} cpu {cpu:?}");
        }
    }
}
