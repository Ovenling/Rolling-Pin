//! A pin owns one immutable texture. All zoom, crop previews, orientation
//! changes and opacity adjustments update only the small mesh.
use super::allocation::allocation;
use crate::{
    app::View,
    gpu::{Frame, Gpu},
};
use egui::{
    Color32, ColorImage, Mesh, Rect, TextureId, TextureOptions, TexturesDelta,
    epaint::{ClippedPrimitive, ImageDelta, Primitive},
    pos2, vec2,
};
use windows_sys::Win32::{
    Foundation::{POINT, RECT, SIZE},
    UI::WindowsAndMessaging::*,
};

const IMAGE: TextureId = TextureId::Managed(1);
const SOLID: TextureId = TextureId::Managed(0);

pub(crate) struct PinGpu {
    gpu: Gpu,
    allocation: Option<[u32; 2]>,
}

impl PinGpu {
    pub fn new(v: &View) -> Option<Self> {
        let gpu = crate::gpu::pin(v.window.0)?;
        (v.image.width.max(v.image.height) <= gpu.limit()).then_some(Self {
            gpu,
            allocation: None,
        })
    }

    pub fn draw(&mut self, v: &View, origin: POINT, size: SIZE, rect: [f64; 4]) -> Option<u64> {
        let (pixels, cost) = allocation(
            [size.cx as u32, size.cy as u32],
            self.allocation,
            self.gpu.limit(),
            v.image.rgba.len() as u64,
            v.surface_limit,
        )?;
        // DirectComposition places the visual at the HWND origin. Keep the HWND,
        // scissor and input bounds exact even when reusing a larger swap chain.
        let mut current = RECT::default();
        // SAFETY: the owning view retains this HWND during composition.
        unsafe {
            if (GetWindowRect(v.window.0, &mut current) == 0
                || [
                    current.left,
                    current.top,
                    current.right - current.left,
                    current.bottom - current.top,
                ] != [origin.x, origin.y, size.cx, size.cy])
                && SetWindowPos(
                    v.window.0,
                    std::ptr::null_mut(),
                    origin.x,
                    origin.y,
                    size.cx,
                    size.cy,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                ) == 0
            {
                return None;
            }
        }
        let mut delta = TexturesDelta::default();
        if self.allocation.is_none() {
            let image = ColorImage::from_rgba_unmultiplied(
                [v.image.width as usize, v.image.height as usize],
                &v.image.rgba,
            );
            delta.push(IMAGE, ImageDelta::full(image, TextureOptions::LINEAR));
            delta.push(
                SOLID,
                ImageDelta::full(
                    ColorImage::filled([1, 1], Color32::WHITE),
                    TextureOptions::NEAREST,
                ),
            );
        }
        let [x, y, width, height] = rect;
        let offset = vec2(
            (x - f64::from(origin.x)) as f32,
            (y - f64::from(origin.y)) as f32,
        );
        let clip = Rect::from_min_size(egui::Pos2::ZERO, vec2(size.cx as f32, size.cy as f32));
        let opacity = v.pin.opacity() as f32;
        let mut image = Mesh::with_texture(IMAGE);
        let mut solid = Mesh::with_texture(SOLID);
        // Split at the frame and selection edges. Each pixel is drawn once,
        // so the translucent outline never blends over the image underneath.
        let selection = v
            .crop
            .as_ref()
            .map(|c| c.bounds().unwrap_or((x, y, x + width, y + height)));
        let cuts = |extent: f64, range: Option<(f64, f64)>| {
            let mut cuts = vec![0., 1., extent - 1., extent];
            if let Some((a, b)) = range {
                cuts.extend([a, a + 2., b - 2., b].map(|n| n.ceil().clamp(0., extent)));
            }
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            cuts
        };
        let xs = cuts(width, selection.map(|(l, _, r, _)| (l - x, r - x)));
        let ys = cuts(height, selection.map(|(_, t, _, b)| (t - y, b - y)));
        for xx in xs.windows(2) {
            for yy in ys.windows(2) {
                let (l, t, r, b) = (xx[0], yy[0], xx[1], yy[1]);
                let area = Rect::from_min_max(
                    pos2(l as f32, t as f32) + offset,
                    pos2(r as f32, b as f32) + offset,
                );
                if !area.intersects(clip) {
                    continue;
                }
                let distance = selection
                    .map(|(a, b, c, d)| {
                        (l + x - a)
                            .min(t + y - b)
                            .min(c - x - l - 1.)
                            .min(d - y - t - 1.)
                    })
                    .unwrap_or(3.);
                let dim = distance < 0.;
                let color = if (0.0..2.0).contains(&distance) {
                    Some(Color32::from_rgb(255, 194, 75))
                } else if l == 0. || t == 0. || r == width || b == height {
                    Some(Color32::from_rgba_premultiplied(38, 42, 46, 230))
                } else {
                    None
                };
                let tint = |c: Color32| {
                    let [r, g, b, a] = c.to_array();
                    let k = if dim { 0.5 } else { 1. };
                    Color32::from_rgba_premultiplied(
                        (r as f32 * k * opacity).round() as u8,
                        (g as f32 * k * opacity).round() as u8,
                        (b as f32 * k * opacity).round() as u8,
                        (a as f32 * opacity).round() as u8,
                    )
                };
                if let Some(c) = color {
                    solid.add_rect_with_uv(area, Rect::ZERO, tint(c));
                } else {
                    image.add_rect_with_uv(area, Rect::ZERO, tint(Color32::WHITE));
                }
            }
        }
        // Recover the two oriented axes from the same mapping used for clipboard export.
        let (sw, sh) = v.view.dimensions();
        let (ax, ay) = v.view.source_pixel(0, 0);
        let (bx, by) = v.view.source_pixel(sw - 1, 0);
        let (cx, cy) = v.view.source_pixel(0, sh - 1);
        for vertex in &mut image.vertices {
            let p = vertex.pos - offset;
            let u = p.x / width as f32;
            let f = p.y / height as f32;
            let coord = |a: u32, b: u32, c: u32| {
                let axis = |end: u32, t: f32| {
                    if end > a {
                        t * (end - a + 1) as f32 - 0.5
                    } else if end < a {
                        0.5 - t * (a - end + 1) as f32
                    } else {
                        0.
                    }
                };
                a as f32 + 0.5 + axis(b, u) + axis(c, f)
            };
            vertex.uv = pos2(
                coord(ax, bx, cx) / v.image.width as f32,
                coord(ay, by, cy) / v.image.height as f32,
            );
        }
        let jobs = [image, solid]
            .into_iter()
            .filter(|m| !m.indices.is_empty())
            .map(|mesh| ClippedPrimitive {
                clip_rect: clip,
                primitive: Primitive::Mesh(mesh),
            })
            .collect::<Vec<_>>();
        loop {
            let result = self.gpu.paint(pixels, 1., &jobs, &delta);
            delta.clear();
            match result {
                Frame::Presented => {
                    self.allocation = Some(pixels);
                    return Some(cost);
                }
                Frame::Fallback => return None,
                Frame::Retry => continue,
            }
        }
    }
}
