//! Present directly to the compositor. The shader uses the same sampling
//! coordinates and original upload as compute, without a mapped output.
use super::{Compute, Frame, Prepared, Window, native::Native};
use crate::pins::{
    Image, ImageMemoryReservation, PIN_BORDER_LOGICAL_PIXELS, PIN_BORDER_RGB, PaintCancellation,
    PinPaintState, PinSampler, PinSliceGeometry, menu_edge_to_buffer, premultiply, scaled_alpha,
};
use std::sync::atomic::Ordering;
use wgpu::{CompositeAlphaMode, CurrentSurfaceTexture, TextureFormat};

const FORMAT: TextureFormat = TextureFormat::Bgra8Unorm;

struct Target {
    native: Native,
    config: wgpu::SurfaceConfiguration,
    memory: ImageMemoryReservation,
}

#[derive(Default)]
pub(in crate::pins) struct Swapchain {
    target: Option<Target>,
    unsupported: bool,
    opaque_only: bool,
}

impl std::fmt::Debug for Swapchain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Swapchain")
            .field("active", &self.active())
            .field("unsupported", &self.unsupported)
            .field("opaque_only", &self.opaque_only)
            .finish_non_exhaustive()
    }
}

impl Swapchain {
    pub(in crate::pins) fn active(&self) -> bool {
        self.target.is_some()
    }

    pub(in crate::pins) fn release(&mut self) {
        self.target = None;
    }

    pub(in crate::pins) fn bytes(&self) -> u64 {
        self.target
            .as_ref()
            .map_or(0, |target| target.memory.bytes())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::pins) fn present(
        &mut self,
        window: Window<'_>,
        frame: Frame<'_>,
        source: &Image,
        paint: PinPaintState,
        geometry: PinSliceGeometry,
        cancel: &PaintCancellation<'_>,
        before_present: impl FnOnce(),
    ) -> bool {
        let surface = geometry.surface;
        let (width, height) = (surface.buffer_width, surface.buffer_height);
        if self.unsupported
            || (self.opaque_only && paint.opacity < 1.0)
            || paint.crop.is_some()
            || paint.handle.is_some()
            || matches!(&window,Window::X11(win) if !win.composited())
        {
            return false;
        }
        let Some(forced) = Frame::mode(geometry, true) else {
            return false;
        };
        if cancel.is_cancelled() {
            return false;
        }
        let Some(gpu) = frame.renderer.get(forced) else {
            return false;
        };
        if gpu.failed.load(Ordering::Acquire) {
            return false;
        }

        if width.max(height) > gpu.device.limits().max_texture_dimension_2d {
            return false;
        }
        // Request one frame in flight, allowing a third image for WSI's minimum.
        let bytes = u64::from(width) * u64::from(height) * 12;
        if self.target.is_none() {
            let Ok(memory) = frame.budget.try_reserve(bytes) else {
                return false;
            };
            let Some(target) = Target::new(window, gpu, width, height, memory) else {
                self.unsupported = true;
                if forced {
                    eprintln!("Rolling Pin: direct Vulkan surface unavailable");
                }
                return false;
            };
            if target.config.alpha_mode == CompositeAlphaMode::Opaque {
                // Some X11 drivers expose only opaque swapchains, even for
                // composited ARGB visuals. The source is immutable per view.
                if !self.opaque_only
                    && !source.known_opaque()
                    && !source
                        .as_rgba()
                        .chunks_exact(4)
                        .all(|pixel| pixel[3] == 255)
                {
                    self.unsupported = true;
                    return false;
                }
                self.opaque_only = true;
                if paint.opacity < 1.0 {
                    return false;
                }
            }
            self.target = Some(target);
        }
        let Some(target) = self.target.as_mut() else {
            return false;
        };
        if target.config.width != width || target.config.height != height {
            if target.memory.try_resize(bytes).is_err() {
                return false;
            }
            target.config.width = width;
            target.config.height = height;
            target.native.surface.configure(&gpu.device, &target.config);
        }
        let sampler = PinSampler::new(source, paint.view, paint.opacity);
        let columns = (0..width as usize).map(|i| sampler.column(i, width as usize, geometry));
        let Some(mut prepared) = frame.prepare(&sampler, columns, geometry, cancel, 0) else {
            return false;
        };
        prepared.border(geometry, paint.opacity);
        if gpu.failed.load(Ordering::Acquire) || cancel.is_cancelled() {
            return false;
        }
        let Some(texture) = prepared.render(&target.native.surface) else {
            return false;
        };
        if cancel.is_cancelled() || gpu.failed.load(Ordering::Acquire) {
            return false;
        }
        before_present();
        gpu.queue.present(texture);
        if prepared.forced {
            eprintln!("Rolling Pin: Vulkan direct {width}x{height}");
        }
        true
    }
}

impl Target {
    fn new(
        window: Window<'_>,
        gpu: &Compute,
        width: u32,
        height: u32,
        memory: ImageMemoryReservation,
    ) -> Option<Self> {
        let x11 = matches!(window, Window::X11(_));
        let native = window.create(&gpu.instance)?;
        let caps = native.surface.get_capabilities(&gpu.adapter);
        if std::env::var("ROLLING_PIN_RENDERER").as_deref() == Ok("vulkan") {
            eprintln!(
                "Rolling Pin: Vulkan surface formats {:?}, alpha {:?}",
                caps.formats, caps.alpha_modes
            );
        }
        if !caps.formats.contains(&FORMAT) {
            return None;
        }
        let alpha_mode = if caps
            .alpha_modes
            .contains(&CompositeAlphaMode::PreMultiplied)
        {
            CompositeAlphaMode::PreMultiplied
        } else if x11 && caps.alpha_modes.contains(&CompositeAlphaMode::Inherit) {
            // The composited ARGB visual determines X11 alpha semantics.
            CompositeAlphaMode::Inherit
        } else if x11 && caps.alpha_modes.contains(&CompositeAlphaMode::Opaque) {
            CompositeAlphaMode::Opaque
        } else {
            return None;
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: FORMAT,
            width,
            height,
            color_space: wgpu::SurfaceColorSpace::Auto,
            alpha_mode,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            view_formats: vec![],
        };
        native.surface.configure(&gpu.device, &config);
        Some(Self {
            native,
            config,
            memory,
        })
    }
}

impl Prepared<'_> {
    fn border(&mut self, geometry: PinSliceGeometry, opacity: f64) {
        let [width, height, _] = self.axes[0];
        let edge_x = |value| {
            menu_edge_to_buffer(
                value,
                geometry.pin_offset_x,
                f64::from(width) / geometry.slice_width,
                width,
            )
        };
        let edge_y = |value| {
            menu_edge_to_buffer(
                value,
                geometry.pin_offset_y,
                f64::from(height) / geometry.slice_height,
                height,
            )
        };
        let thickness = f64::from(PIN_BORDER_LOGICAL_PIXELS);
        let alpha = scaled_alpha(255, opacity);
        let [red, green, blue] = PIN_BORDER_RGB.map(|channel| premultiply(channel, alpha));
        self.axes.push([
            edge_x(thickness),
            edge_y(thickness),
            edge_x(geometry.presentation_width - thickness),
        ]);
        self.axes.push([
            edge_y(geometry.presentation_height - thickness),
            u32::from_le_bytes([red, green, blue, alpha]),
            0,
        ]);
    }

    fn render(&self, surface: &wgpu::Surface<'_>) -> Option<wgpu::SurfaceTexture> {
        let gpu = self.gpu;
        let device = &gpu.device;
        let pipeline = gpu.render.get_or_init(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("direct pin"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &gpu.shader,
                    entry_point: Some("triangle"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &gpu.shader,
                    entry_point: Some("present_pin"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(FORMAT.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        if gpu.failed.load(Ordering::Acquire) {
            return None;
        }
        let coords = gpu.storage(bytemuck::cast_slice(&self.axes))?;
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.source.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: coords.as_entire_binding(),
                },
            ],
        });
        let (CurrentSurfaceTexture::Success(texture) | CurrentSurfaceTexture::Suboptimal(texture)) =
            surface.get_current_texture()
        else {
            return None;
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
        Some(texture)
    }
}
