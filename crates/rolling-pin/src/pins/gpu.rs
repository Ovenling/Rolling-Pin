//! Vulkan presentation and compute readback for Wayland and X11. Keep the
//! original immutable upload with the pin, never with an output or crop.
mod native;
mod present;
use super::{
    ImageMemoryBudget, ImageMemoryReservation, PaintCancellation, PinSampler, PinSliceGeometry,
    SampleAxis,
};
pub(super) use native::Window;
pub(super) use present::Swapchain;
use std::{
    cell::OnceCell,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use wgpu::{Buffer, BufferUsages as Usage};

#[derive(Debug, Default, Clone)]
pub(super) struct Upload(OnceCell<(Buffer, ImageMemoryReservation)>);

#[derive(Debug, Default)]
pub(super) struct Renderer {
    // A cold Vulkan device can take longer to open than a CPU repaint.
    // Start it once on demand and never block automatic presentation on it.
    device: OnceCell<Arc<OnceLock<Option<Compute>>>>,
}

impl Renderer {
    fn get(&self, forced: bool) -> Option<&Compute> {
        let slot = self.device.get_or_init(|| {
            let slot = Arc::new(OnceLock::new());
            if forced {
                let _ = slot.set(Compute::open(true));
            } else {
                let ready = slot.clone();
                let _ = std::thread::Builder::new()
                    .name("pin-vulkan".into())
                    .spawn(move || {
                        let _ = ready.set(Compute::open(false));
                    });
            }
            slot
        });
        slot.get()?.as_ref()
    }
}

#[derive(Debug)]
struct Compute {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    shader: wgpu::ShaderModule,
    render: OnceLock<wgpu::RenderPipeline>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    failed: Arc<AtomicBool>,
}

#[derive(Clone, Copy)]
pub(super) struct Frame<'a> {
    pub renderer: &'a Renderer,
    pub upload: &'a Upload,
    pub budget: &'a ImageMemoryBudget,
}

struct Prepared<'a> {
    gpu: &'a Compute,
    source: &'a Buffer,
    axes: Vec<[u32; 3]>,
    _temporary: ImageMemoryReservation,
    forced: bool,
}

impl<'a> Frame<'a> {
    fn mode(geometry: PinSliceGeometry, direct: bool) -> Option<bool> {
        let forced = match std::env::var("ROLLING_PIN_RENDERER").as_deref() {
            Ok("cpu") => return None,
            Ok("readback") if direct => return None,
            Ok("vulkan") => true,
            _ => false,
        };
        // The shader reads RGBA words and returns native little-endian BGRA.
        if cfg!(target_endian = "big")
            || (!forced && geometry.surface.buffer_len().ok()? < 1024 * 1024)
        {
            return None;
        }
        Some(forced)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "buffer limits bound shader offsets to u32"
    )]
    fn prepare(
        &self,
        sampler: &PinSampler<'_>,
        columns: impl Iterator<Item = SampleAxis>,
        geometry: PinSliceGeometry,
        cancel: &PaintCancellation<'_>,
        readback: u64,
    ) -> Option<Prepared<'a>> {
        let forced = Self::mode(geometry, readback == 0)?;
        let width = geometry.surface.buffer_width as usize;
        let height = geometry.surface.buffer_height as usize;

        let input = sampler.pixels.len() as u64;
        let metadata = (3 + width + height) as u64 * 12;
        let temporary = 2 * (readback + metadata);
        let upload_bytes = if self.upload.0.get().is_none() {
            input
        } else {
            0
        };
        if self.budget.available() < temporary + upload_bytes || cancel.is_cancelled() {
            return None;
        }
        let gpu = self.renderer.get(forced)?;
        if gpu.failed.load(Ordering::Acquire) || cancel.is_cancelled() {
            return None;
        }
        let limits = gpu.device.limits();
        let max = limits.max_compute_workgroups_per_dimension as usize;
        if width.max(height).div_ceil(16) > max
            || readback.max(input).max(metadata)
                > limits
                    .max_storage_buffer_binding_size
                    .min(limits.max_buffer_size)
        {
            return None;
        }
        // Output, mapped readback and two copies of the coordinate table.
        let Ok(reservation) = self.budget.try_reserve(temporary) else {
            return None;
        };
        if self.upload.0.get().is_none() {
            let Ok(memory) = self.budget.try_reserve(input) else {
                return None;
            };
            let buffer = gpu.storage(sampler.pixels)?;
            let _ = self.upload.0.set((buffer, memory));
        }
        let (source, _) = self.upload.0.get()?;
        let mut axes = Vec::new();
        if axes.try_reserve_exact(3 + width + height).is_err() {
            return None;
        }
        axes.push([width as u32, height as u32, sampler.opacity.to_bits()]);
        let rows = (0..height).map(|j| sampler.row(j, height, geometry));
        for axis in columns.chain(rows) {
            axes.push([axis.first as u32, axis.second as u32, axis.blend.to_bits()]);
        }
        if cancel.is_cancelled() {
            return None;
        }
        Some(Prepared {
            gpu,
            source,
            axes,
            _temporary: reservation,
            forced,
        })
    }

    pub fn paint(
        &self,
        target: &mut [u8],
        sampler: &PinSampler<'_>,
        horizontal: &[SampleAxis],
        geometry: PinSliceGeometry,
        cancel: &PaintCancellation<'_>,
    ) -> bool {
        if geometry.surface.buffer_len().ok() != Some(target.len())
            || horizontal.len() != geometry.surface.buffer_width as usize
        {
            return false;
        }
        let Some(Prepared {
            gpu,
            source,
            axes,
            _temporary,
            forced,
        }) = self.prepare(
            sampler,
            horizontal.iter().copied(),
            geometry,
            cancel,
            target.len() as u64,
        )
        else {
            return false;
        };
        if gpu.dispatch(source, &axes, target).is_none() {
            gpu.failed.store(true, Ordering::Release);
            eprintln!("Rolling Pin: Vulkan resampling failed, reverting to CPU");
            return false;
        }
        if forced {
            eprintln!("Rolling Pin: Vulkan scaled {}x{}", axes[0][0], axes[0][1]);
        }
        true
    }
}

impl Compute {
    fn open(verbose: bool) -> Option<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(desc);
        let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        adapters.sort_by_key(|a| a.get_info().device_type == wgpu::DeviceType::Cpu);
        for adapter in adapters {
            let info = adapter.get_info();
            if !verbose && info.device_type == wgpu::DeviceType::Cpu {
                continue;
            }
            let Ok((device, queue)) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            else {
                continue;
            };
            let failed = Arc::new(AtomicBool::new(false));
            let flag = failed.clone();
            device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Release));
            let flag = failed.clone();
            device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                flag.store(true, Ordering::Release);
                eprintln!("Rolling Pin Vulkan: {error}");
            }));
            let shader = device.create_shader_module(wgpu::include_wgsl!("scale.wgsl"));
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("pin scale"),
                layout: None,
                module: &shader,
                entry_point: None,
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            if failed.load(Ordering::Acquire) {
                continue;
            }
            if verbose {
                eprintln!("Rolling Pin Vulkan: {} ({:?})", info.name, info.device_type);
            }
            return Some(Self {
                instance,
                adapter,
                shader,
                render: OnceLock::new(),
                device,
                queue,
                pipeline,
                failed,
            });
        }
        if verbose {
            eprintln!("Rolling Pin: no usable Vulkan adapter, using CPU");
        }
        None
    }

    fn storage(&self, contents: &[u8]) -> Option<Buffer> {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: contents.len() as u64,
            mapped_at_creation: true,
            usage: Usage::STORAGE,
        });
        if self.failed.load(Ordering::Acquire) {
            return None;
        }
        buffer
            .get_mapped_range_mut(..)
            .ok()?
            .slice(..)
            .copy_from_slice(contents);
        buffer.unmap();
        Some(buffer)
    }

    fn dispatch(&self, source: &Buffer, axes: &[[u32; 3]], target: &mut [u8]) -> Option<()> {
        let size = target.len() as u64;
        let buffer = |usage| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let coordinates = self.storage(bytemuck::cast_slice(axes))?;
        let output = buffer(Usage::STORAGE | Usage::COPY_SRC);
        let readback = buffer(Usage::COPY_DST | Usage::MAP_READ);
        if self.failed.load(Ordering::Acquire) {
            return None;
        }
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: source.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: coordinates.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(axes[0][0].div_ceil(16), axes[0][1].div_ceil(16), 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(2)),
            })
            .ok()?;
        rx.try_recv().ok()?.ok()?;
        if self.failed.load(Ordering::Acquire) {
            return None;
        }
        target.copy_from_slice(&readback.get_mapped_range(..).ok()?);
        readback.unmap();
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pins::{Image, PaintOutcome, ReferenceView, SurfaceGeometry, paint_pin_slice_view};
    use std::{sync::atomic::AtomicUsize, time::Instant};

    #[test]
    fn cpu_repaints_when_vulkan_is_unavailable_or_over_budget() {
        let upload = Upload::default();
        let stop = AtomicBool::new(false);
        let pending = AtomicUsize::new(0);
        let cancel = PaintCancellation::new(&stop, &pending);
        let source = Image::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 100]).unwrap();
        let geometry = PinSliceGeometry {
            surface: SurfaceGeometry {
                logical_width: 512,
                logical_height: 512,
                buffer_width: 512,
                buffer_height: 512,
                buffer_scale: 1,
                margin_left: 0,
                margin_top: 0,
            },
            pin_offset_x: 0.0,
            pin_offset_y: 0.0,
            slice_width: 512.0,
            slice_height: 512.0,
            presentation_width: 512.0,
            presentation_height: 512.0,
        };
        let paint = |frame| {
            let mut output = vec![0; 512 * 512 * 4];
            assert_eq!(
                paint_pin_slice_view(
                    &mut output,
                    512,
                    512,
                    &source,
                    0.7,
                    ReferenceView::new(2, 1),
                    None,
                    None,
                    geometry,
                    &cancel,
                    frame
                )
                .unwrap(),
                PaintOutcome::Completed
            );
            output
        };
        let expected = paint(None);
        let renderer = Renderer::default();
        let budget = ImageMemoryBudget::new(1024);
        assert_eq!(
            expected,
            paint(Some(Frame {
                renderer: &renderer,
                upload: &upload,
                budget: &budget
            }))
        );
        assert!(renderer.device.get().is_none());
        renderer.device.set(Arc::new(OnceLock::from(None))).unwrap();
        budget.try_set_limit(16 << 20).unwrap();
        assert_eq!(
            expected,
            paint(Some(Frame {
                renderer: &renderer,
                upload: &upload,
                budget: &budget
            }))
        );
        assert_eq!(budget.high_water(), 0);
        assert!(upload.0.get().is_none());
    }

    #[test]
    #[ignore = "requires a Vulkan adapter; use ROLLING_PIN_RENDERER=vulkan for software Vulkan"]
    fn vulkan_matches_cpu_and_benchmarks_readback() {
        let renderer = Renderer::default();
        let device = renderer.get(true).expect("Vulkan adapter required");
        let upload = Upload::default();
        let budget = ImageMemoryBudget::new(256 << 20);
        let stop = AtomicBool::new(false);
        let pending = AtomicUsize::new(0);
        let cancel = PaintCancellation::new(&stop, &pending);
        let source =
            Image::from_rgba(800, 600, (0..=250u8).cycle().take(800 * 600 * 4).collect()).unwrap();
        let mut view = ReferenceView::new(800, 600);
        for (w, h) in [(960, 540), (1200, 900), (2880, 1620), (719, 477)] {
            if w == 719 {
                view = view.cropped(11, 17, 713, 536).unwrap();
                view.rotate_clockwise();
                view.flip_horizontal();
            }
            let geometry = PinSliceGeometry {
                surface: SurfaceGeometry {
                    logical_width: w,
                    logical_height: h,
                    buffer_width: w,
                    buffer_height: h,
                    buffer_scale: 1,
                    margin_left: 0,
                    margin_top: 0,
                },
                pin_offset_x: 0.25,
                pin_offset_y: 0.75,
                slice_width: f64::from(w),
                slice_height: f64::from(h),
                presentation_width: f64::from(w) + 1.5,
                presentation_height: f64::from(h) + 2.5,
            };
            let mut cpu = vec![0; (w * h * 4) as usize];
            let mut gpu = cpu.clone();
            let mut times = [vec![], vec![]];
            for _ in 0..if cfg!(debug_assertions) { 1 } else { 15 } {
                for (i, dst) in [&mut cpu, &mut gpu].into_iter().enumerate() {
                    let start = Instant::now();
                    let frame = (i == 1).then_some(Frame {
                        renderer: &renderer,
                        upload: &upload,
                        budget: &budget,
                    });
                    assert_eq!(
                        paint_pin_slice_view(
                            dst, w, h, &source, 0.8, view, None, None, geometry, &cancel, frame
                        )
                        .unwrap(),
                        PaintOutcome::Completed
                    );
                    times[i].push(start.elapsed());
                }
            }
            assert!(upload.0.get().is_some(), "Vulkan upload unavailable");
            assert!(!device.failed.load(Ordering::Acquire));
            assert_eq!(budget.in_use(), 800 * 600 * 4);
            assert!(cpu.iter().zip(&gpu).all(|(a, b)| a.abs_diff(*b) <= 1));
            for t in &mut times {
                t.sort_unstable();
            }
            let mid = times[0].len() / 2;
            eprintln!(
                "{w}x{h} CPU {:?}, Vulkan with readback {:?}",
                times[0][mid], times[1][mid]
            );
        }
        drop(upload);
        assert_eq!(budget.in_use(), 0);
    }
}
