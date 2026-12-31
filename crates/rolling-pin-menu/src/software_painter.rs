//! CPU renderer shared with Pantry. Rasterizes egui into premultiplied BGRA.
//!
//! The window host presents these bytes through shared memory, with no GPU
//! readback or second window/event loop.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::collections::HashMap;

use egui::{
    ColorImage, TextureId, TextureOptions,
    epaint::{ClippedPrimitive, ImageData, Primitive, Vertex, textures::TexturesDelta},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PaintError {
    #[error("invalid egui canvas")]
    InvalidCanvas,
    #[error("invalid egui texture update")]
    InvalidTexture,
    #[error("unsupported egui paint primitive")]
    UnsupportedPrimitive,
}

#[derive(Default, Debug)]
pub struct SoftwarePainter {
    textures: HashMap<TextureId, (ColorImage, TextureOptions)>,
}

impl SoftwarePainter {
    /// Apply uploads before painting, and frees afterwards, as required by egui.
    ///
    /// # Errors
    /// Rejects invalid canvas or texture data and unsupported primitives.
    pub fn paint(
        &mut self,
        canvas: &mut [u8],
        size: [usize; 2],
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        mut delta: TexturesDelta,
    ) -> Result<(), PaintError> {
        let result = self.paint_viewport(
            canvas,
            size,
            pixels_per_point,
            primitives,
            &delta,
            egui::Vec2::ZERO,
        );
        delta.clear();
        result
    }

    /// Translate in physical pixels after scaling so adjacent outputs share
    /// identical tessellation coordinates, including at scale 3.
    ///
    /// # Errors
    /// Rejects invalid canvas or texture data and unsupported primitives.
    pub fn paint_viewport(
        &mut self,
        canvas: &mut [u8],
        size: [usize; 2],
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        delta: &TexturesDelta,
        origin: egui::Vec2,
    ) -> Result<(), PaintError> {
        let result = self.paint_inner(canvas, size, pixels_per_point, primitives, delta, origin);
        for id in &delta.free {
            self.textures.remove(id);
        }
        result
    }

    #[cfg(any(windows, test))]
    ///
    /// # Errors
    /// Rejects invalid canvas or texture data and unsupported primitives.
    pub fn remember(&mut self, mut delta: TexturesDelta) -> Result<(), PaintError> {
        let result = self.upload(&delta);
        for id in &delta.free {
            self.textures.remove(id);
        }
        delta.clear();
        result
    }

    fn upload(&mut self, delta: &TexturesDelta) -> Result<(), PaintError> {
        for (id, updates) in &delta.set {
            for update in updates {
                let ImageData::Color(image) = &update.image;
                if image.size.contains(&0)
                    || image.size[0].checked_mul(image.size[1]) != Some(image.pixels.len())
                {
                    return Err(PaintError::InvalidTexture);
                }
                if let Some([x, y]) = update.pos {
                    let (texture, options) = self
                        .textures
                        .get_mut(id)
                        .ok_or(PaintError::InvalidTexture)?;
                    if x.checked_add(image.width())
                        .is_none_or(|r| r > texture.width())
                        || y.checked_add(image.height())
                            .is_none_or(|b| b > texture.height())
                    {
                        return Err(PaintError::InvalidTexture);
                    }
                    let stride = texture.width();
                    for row in 0..image.height() {
                        let start = (y + row) * stride + x;
                        texture.pixels[start..start + image.width()].copy_from_slice(
                            &image.pixels[row * image.width()..(row + 1) * image.width()],
                        );
                    }
                    *options = update.options;
                } else {
                    self.textures
                        .insert(*id, ((**image).clone(), update.options));
                }
            }
        }
        Ok(())
    }

    fn paint_inner(
        &mut self,
        canvas: &mut [u8],
        size: [usize; 2],
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        delta: &TexturesDelta,
        origin: egui::Vec2,
    ) -> Result<(), PaintError> {
        if size.contains(&0)
            || size[0].checked_mul(size[1]).and_then(|n| n.checked_mul(4)) != Some(canvas.len())
            || !pixels_per_point.is_finite()
            || pixels_per_point <= 0.0
            || !origin.is_finite()
        {
            return Err(PaintError::InvalidCanvas);
        }
        self.upload(delta)?;
        for primitive in primitives {
            let Primitive::Mesh(mesh) = &primitive.primitive else {
                return Err(PaintError::UnsupportedPrimitive);
            };
            if !mesh.is_valid() {
                return Err(PaintError::UnsupportedPrimitive);
            }
            let texture = self
                .textures
                .get(&mesh.texture_id)
                .ok_or(PaintError::InvalidTexture)?;
            let offset = origin * pixels_per_point;
            let clip = primitive.clip_rect * pixels_per_point;
            // Rect::translate reconstructs from size; an unbounded clip would
            // produce infinity + -infinity. Translate the endpoints directly.
            let clip = egui::Rect::from_min_max(clip.min - offset, clip.max - offset);
            // Pixel-center clipping agrees with triangle coverage, including
            // negative/fractional clip coordinates at output edges.
            let clip = [
                (clip.min.x - 0.5).ceil().clamp(0.0, size[0] as f32) as usize,
                (clip.min.y - 0.5).ceil().clamp(0.0, size[1] as f32) as usize,
                (clip.max.x - 0.5).ceil().clamp(0.0, size[0] as f32) as usize,
                (clip.max.y - 0.5).ceil().clamp(0.0, size[1] as f32) as usize,
            ];
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            let mut indices = mesh.indices.chunks_exact(3);
            while let Some(triangle) = indices.next() {
                if let Some(next) = indices.clone().next()
                    && rasterize_quad(
                        canvas,
                        size[0],
                        clip,
                        &mesh.vertices,
                        triangle,
                        next,
                        texture,
                        pixels_per_point,
                        offset,
                    )
                {
                    indices.next();
                    continue;
                }
                let vertices = std::array::from_fn(|i| {
                    let mut vertex = mesh.vertices[triangle[i] as usize];
                    vertex.pos = (vertex.pos.to_vec2() * pixels_per_point - offset).to_pos2();
                    vertex
                });
                rasterize(canvas, size[0], clip, vertices, texture);
            }
        }
        Ok(())
    }
}

/// Egui emits filled rectangles, images, and glyphs as paired triangles.
/// Their axis-aligned coverage and UVs can be painted in one pass, without
/// evaluating triangle edges and barycentric weights for every pixel.
// A quad is the exact pairing of two triangles. Any UV or vertex mismatch
// must fall through to the general rasterizer rather than fill a near match.
#[allow(
    clippy::too_many_arguments,
    clippy::float_cmp,
    clippy::many_single_char_names
)]
fn rasterize_quad(
    canvas: &mut [u8],
    stride: usize,
    clip: [usize; 4],
    vertices: &[Vertex],
    first: &[u32],
    second: &[u32],
    texture: &(ColorImage, TextureOptions),
    pixels_per_point: f32,
    offset: egui::Vec2,
) -> bool {
    if first[2] != second[0] || first[1] != second[1] {
        return false;
    }
    let [a, b, c, d] = [
        vertices[first[0] as usize],
        vertices[first[1] as usize],
        vertices[first[2] as usize],
        vertices[second[2] as usize],
    ];
    if !(a.pos.y == b.pos.y
        && c.pos.y == d.pos.y
        && a.pos.x == c.pos.x
        && b.pos.x == d.pos.x
        && a.pos.x < b.pos.x
        && a.pos.y < c.pos.y
        && a.uv.y == b.uv.y
        && c.uv.y == d.uv.y
        && a.uv.x == c.uv.x
        && b.uv.x == d.uv.x
        && a.color == b.color
        && a.color == c.color
        && a.color == d.color)
    {
        return false;
    }
    let physical_left = a.pos.x * pixels_per_point - offset.x;
    let physical_right = b.pos.x * pixels_per_point - offset.x;
    let physical_top = a.pos.y * pixels_per_point - offset.y;
    let physical_bottom = c.pos.y * pixels_per_point - offset.y;
    let left = (physical_left - 0.5)
        .ceil()
        .clamp(clip[0] as f32, clip[2] as f32) as usize;
    let right = (physical_right - 0.5)
        .ceil()
        .clamp(clip[0] as f32, clip[2] as f32) as usize;
    let top = (physical_top - 0.5)
        .ceil()
        .clamp(clip[1] as f32, clip[3] as f32) as usize;
    let bottom = (physical_bottom - 0.5)
        .ceil()
        .clamp(clip[1] as f32, clip[3] as f32) as usize;
    if left >= right || top >= bottom {
        return true;
    }
    let tint = a.color.to_array();
    if a.uv == b.uv && a.uv == c.uv {
        let texel = sample(&texture.0, a.uv.to_vec2(), texture.1);
        let source = std::array::from_fn::<_, 4, _>(|channel| {
            (texel[channel] * f32::from(tint[channel]) / 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        });
        let bgra = [source[2], source[1], source[0], source[3]];
        for y in top..bottom {
            let row = &mut canvas[(y * stride + left) * 4..(y * stride + right) * 4];
            if source[3] == 255 {
                for pixel in row.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&bgra);
                }
            } else {
                for pixel in row.chunks_exact_mut(4) {
                    blend_bgra(pixel, bgra);
                }
            }
        }
    } else {
        let inv_width = 1.0 / (physical_right - physical_left);
        let inv_height = 1.0 / (physical_bottom - physical_top);
        for y in top..bottom {
            let v = a.uv.y + (y as f32 + 0.5 - physical_top) * inv_height * (c.uv.y - a.uv.y);
            let row = &mut canvas[(y * stride + left) * 4..(y * stride + right) * 4];
            for (index, pixel) in row.chunks_exact_mut(4).enumerate() {
                let u = a.uv.x
                    + ((left + index) as f32 + 0.5 - physical_left) * inv_width * (b.uv.x - a.uv.x);
                let texel = sample(&texture.0, egui::vec2(u, v), texture.1);
                let source = std::array::from_fn::<_, 4, _>(|channel| {
                    (texel[channel] * f32::from(tint[channel]) / 255.0)
                        .round()
                        .clamp(0.0, 255.0) as u8
                });
                let bgra = [source[2], source[1], source[0], source[3]];
                if source[3] == 255 {
                    pixel.copy_from_slice(&bgra);
                    continue;
                }
                if source[3] == 0 {
                    continue;
                }
                blend_bgra(pixel, bgra);
            }
        }
    }
    true
}

struct Edge {
    start: egui::Pos2,
    delta: egui::Vec2,
    sign: f32,
    inclusive: bool,
}

impl Edge {
    fn new(a: egui::Pos2, b: egui::Pos2) -> Self {
        let inclusive = top_left(a, b);
        let (start, end, sign) = if inclusive { (a, b, 1.0) } else { (b, a, -1.0) };
        Self {
            start,
            delta: end - start,
            sign,
            inclusive,
        }
    }

    fn at(&self, point: egui::Pos2) -> f32 {
        let point = point - self.start;
        // Both owners evaluate a shared edge from the same endpoint. Reversing
        // an edge then negates the exact same result, avoiding rounding cracks
        // or double blending along long diagonals in wide sectors.
        self.sign * self.delta.x.mul_add(point.y, -self.delta.y * point.x)
    }
}

// Adjacent triangles share an edge but must never blend the same pixel twice.
#[allow(clippy::float_cmp)] // Exact shared-edge ownership; epsilon would double-blend seams.
fn top_left(a: egui::Pos2, b: egui::Pos2) -> bool {
    b.y < a.y || (b.y == a.y && b.x > a.x)
}

fn covered(edges: &[Edge; 3], point: egui::Pos2) -> bool {
    edges.iter().all(|edge| {
        let value = edge.at(point);
        value > 0.0 || (value == 0.0 && edge.inclusive)
    })
}

/// Blend two BGRA channels per integer multiply. The x/255 correction is
/// exactly equal to (x + 127) / 255 for all 8-bit source and destination
/// channels, including the alpha channel.
fn blend_bgra(pixel: &mut [u8], source: [u8; 4]) {
    let inverse = 255 - u32::from(source[3]);
    let destination = u32::from_le_bytes(pixel.try_into().expect("BGRA pixel"));
    let packed = |channels: u32| {
        let value = channels * inverse + 0x0080_0080;
        ((value + ((value >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff
    };
    let blue_red = packed(destination & 0x00ff_00ff);
    let green_alpha = packed((destination >> 8) & 0x00ff_00ff);
    let blue_red = blue_red + u32::from(source[0]) + (u32::from(source[2]) << 16);
    let green_alpha = green_alpha + u32::from(source[1]) + (u32::from(source[3]) << 16);
    pixel.copy_from_slice(&[
        (blue_red & 0xffff).min(255) as u8,
        (green_alpha & 0xffff).min(255) as u8,
        (blue_red >> 16).min(255) as u8,
        (green_alpha >> 16).min(255) as u8,
    ]);
}

fn triangle_span(
    vertices: [Vertex; 3],
    edges: &[Edge; 3],
    cy: f32,
    left: usize,
    right: usize,
) -> Option<(usize, usize)> {
    let mut intersections = [0.0; 2];
    let mut count = 0;
    for (a, b) in [(0, 1), (1, 2), (2, 0)] {
        let p = vertices[a].pos;
        let q = vertices[b].pos;
        if cy >= p.y.min(q.y) && cy < p.y.max(q.y) {
            if count < 2 {
                intersections[count] = p.x + (cy - p.y) * (q.x - p.x) / (q.y - p.y);
            }
            count += 1;
        }
    }
    if count != 2 {
        return None;
    }
    let min_x = intersections[0].min(intersections[1]);
    let max_x = intersections[0].max(intersections[1]);
    // Include one candidate on either side. Exact shared-edge ownership is
    // decided by the original edge equations at those boundaries.
    // A triangle may intersect the viewport overall while this scanline is
    // entirely to its left. Clamp both ends before converting to usize:
    // casting a negative `end` would otherwise wrap into a huge scan loop.
    let left_bound = isize::try_from(left).ok()?;
    let end_bound = isize::try_from(right).ok()?.checked_add(1)?;
    let mut start = ((min_x - 0.5).floor() as isize - 1).clamp(left_bound, end_bound) as usize;
    let mut end = ((max_x - 0.5).ceil() as isize + 2).clamp(left_bound, end_bound) as usize;
    while start < end && !covered(edges, egui::pos2(start as f32 + 0.5, cy)) {
        start += 1;
    }
    while start < end && !covered(edges, egui::pos2(end as f32 - 0.5, cy)) {
        end -= 1;
    }
    (start < end).then_some((start, end))
}

/// A solid triangle has one source color. Its covered pixels form a contiguous
/// span on each row, so only the two span boundaries need edge tests.
#[allow(clippy::too_many_arguments)]
fn rasterize_solid_triangle(
    canvas: &mut [u8],
    stride: usize,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
    vertices: [Vertex; 3],
    edges: &[Edge; 3],
    source: [u8; 4],
) {
    if source[3] == 0 {
        return;
    }
    let bgra = [source[2], source[1], source[0], source[3]];
    for y in top..=bottom {
        let cy = y as f32 + 0.5;
        let Some((start, end)) = triangle_span(vertices, edges, cy, left, right) else {
            continue;
        };
        let row = &mut canvas[(y * stride + start) * 4..(y * stride + end) * 4];
        if source[3] == 255 {
            for pixel in row.chunks_exact_mut(4) {
                pixel.copy_from_slice(&bgra);
            }
        } else {
            for pixel in row.chunks_exact_mut(4) {
                blend_bgra(pixel, bgra);
            }
        }
    }
}

fn rasterize(
    canvas: &mut [u8],
    stride: usize,
    clip: [usize; 4],
    mut vertices: [Vertex; 3],
    texture: &(ColorImage, TextureOptions),
) {
    let mut area = Edge::new(vertices[0].pos, vertices[1].pos).at(vertices[2].pos);
    if !area.is_finite() || area.abs() < f32::EPSILON {
        return;
    }
    if area < 0.0 {
        vertices.swap(1, 2);
        area = -area;
    }
    let [a, b, c] = vertices;
    let left = (a.pos.x.min(b.pos.x).min(c.pos.x) - 0.5)
        .ceil()
        .clamp(clip[0] as f32, clip[2].max(clip[0]) as f32) as usize;
    let right = (a.pos.x.max(b.pos.x).max(c.pos.x) - 0.5)
        .floor()
        .clamp(clip[0] as f32 - 1.0, clip[2] as f32 - 1.0) as isize;
    let top = (a.pos.y.min(b.pos.y).min(c.pos.y) - 0.5)
        .ceil()
        .clamp(clip[1] as f32, clip[3].max(clip[1]) as f32) as usize;
    let bottom = (a.pos.y.max(b.pos.y).max(c.pos.y) - 0.5)
        .floor()
        .clamp(clip[1] as f32 - 1.0, clip[3] as f32 - 1.0) as isize;
    if right < isize::try_from(left).expect("canvas width fits isize")
        || bottom < isize::try_from(top).expect("canvas height fits isize")
    {
        return;
    }
    let edges = [
        Edge::new(b.pos, c.pos),
        Edge::new(c.pos, a.pos),
        Edge::new(a.pos, b.pos),
    ];
    let flat_texel =
        (a.uv == b.uv && a.uv == c.uv).then(|| sample(&texture.0, a.uv.to_vec2(), texture.1));
    let solid_source = if a.color == b.color && a.color == c.color {
        flat_texel.map(|texel| {
            let tint = a.color.to_array();
            std::array::from_fn::<_, 4, _>(|channel| {
                (texel[channel] * f32::from(tint[channel]) / 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8
            })
        })
    } else {
        None
    };
    if let Some(source) = solid_source {
        rasterize_solid_triangle(
            canvas,
            stride,
            left,
            right as usize,
            top,
            bottom as usize,
            vertices,
            &edges,
            source,
        );
        return;
    }
    for y in top..=bottom as usize {
        let Some((start, end)) =
            triangle_span(vertices, &edges, y as f32 + 0.5, left, right as usize)
        else {
            continue;
        };
        for x in start..end {
            let p = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
            let values = edges.each_ref().map(|edge| edge.at(p));
            let weights = values.map(|value| value / area);
            let texel = flat_texel.unwrap_or_else(|| {
                let uv = a.uv.to_vec2() * weights[0]
                    + b.uv.to_vec2() * weights[1]
                    + c.uv.to_vec2() * weights[2];
                sample(&texture.0, uv, texture.1)
            });
            let source: [u8; 4] = std::array::from_fn(|channel| {
                let tint = f32::from(a.color[channel]) * weights[0]
                    + f32::from(b.color[channel]) * weights[1]
                    + f32::from(c.color[channel]) * weights[2];
                (texel[channel] * tint / 255.0).round().clamp(0.0, 255.0) as u8
            });
            let offset = (y * stride + x) * 4;
            if source[3] == 255 {
                canvas[offset..offset + 4]
                    .copy_from_slice(&[source[2], source[1], source[0], source[3]]);
                continue;
            }
            blend_bgra(
                &mut canvas[offset..offset + 4],
                [source[2], source[1], source[0], source[3]],
            );
        }
    }
}

fn sample(image: &ColorImage, uv: egui::Vec2, options: TextureOptions) -> [f32; 4] {
    let width = image.width();
    let height = image.height();
    let x = uv.x * width as f32 - 0.5;
    let y = uv.y * height as f32 - 0.5;
    let max_x = (width - 1) as f32;
    let max_y = (height - 1) as f32;
    if options.magnification == egui::TextureFilter::Nearest {
        let x = (x + 0.5).floor().clamp(0.0, max_x) as usize;
        let y = (y + 0.5).floor().clamp(0.0, max_y) as usize;
        return image.pixels[y * width + x].to_array().map(f32::from);
    }
    let floor_x = x.floor();
    let floor_y = y.floor();
    let tx = x - floor_x;
    let ty = y - floor_y;
    let x0 = floor_x.clamp(0.0, max_x) as usize;
    let y0 = floor_y.clamp(0.0, max_y) as usize;
    let x1 = (floor_x + 1.0).clamp(0.0, max_x) as usize;
    let y1 = (floor_y + 1.0).clamp(0.0, max_y) as usize;
    let upper_left = image.pixels[y0 * width + x0].to_array();
    let upper_right = image.pixels[y0 * width + x1].to_array();
    let lower_left = image.pixels[y1 * width + x0].to_array();
    let lower_right = image.pixels[y1 * width + x1].to_array();
    std::array::from_fn(|i| {
        (f32::from(upper_left[i]) * (1.0 - tx) + f32::from(upper_right[i]) * tx) * (1.0 - ty)
            + (f32::from(lower_left[i]) * (1.0 - tx) + f32::from(lower_right[i]) * tx) * ty
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{
        Color32, Pos2, Rect,
        epaint::{ImageDelta, Mesh},
        pos2,
    };

    fn white_texture() -> TexturesDelta {
        let mut delta = TexturesDelta::default();
        delta.push(
            TextureId::Managed(0),
            ImageDelta::full(
                ColorImage::filled([1, 1], Color32::WHITE),
                TextureOptions::NEAREST,
            ),
        );
        delta
    }

    #[test]
    fn fallback_uses_textures_from_prior_gpu_frames() {
        let mut painter = SoftwarePainter::default();
        painter.remember(white_texture()).unwrap();
        let rect = Rect::from_min_max(Pos2::ZERO, pos2(2., 2.));
        let shape = rectangle(rect, Color32::WHITE, Rect::EVERYTHING);
        let mut canvas = [0; 16];
        painter
            .paint(&mut canvas, [2, 2], 1., &[shape], TexturesDelta::default())
            .unwrap();
        assert_eq!(canvas, [255; 16]);
        let mut release = TexturesDelta::default();
        release.free.insert(TextureId::Managed(0));
        painter.remember(release).unwrap();
        assert!(painter.textures.is_empty());
    }

    #[test]
    fn packed_blending_matches_channel_formula() {
        for alpha in 0..=255_u16 {
            for destination in 0..=255_u16 {
                let source = [alpha as u8 / 2, alpha as u8, 255, alpha as u8];
                let mut pixel = [destination as u8; 4];
                blend_bgra(&mut pixel, source);
                let expected = source.map(|channel| {
                    (u32::from(channel)
                        + (u32::from(destination) * (255 - u32::from(alpha)) + 127) / 255)
                        .min(255) as u8
                });
                assert_eq!(pixel, expected, "alpha={alpha}, destination={destination}");
            }
        }
    }

    fn rectangle(rect: Rect, color: Color32, clip_rect: Rect) -> ClippedPrimitive {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(rect, color);
        ClippedPrimitive {
            clip_rect,
            primitive: Primitive::Mesh(mesh),
        }
    }

    #[test]
    fn shared_triangle_edges_blend_once_and_preserve_premultiplied_bgra() {
        let primitive = rectangle(
            Rect::from_min_max(Pos2::ZERO, pos2(4.0, 4.0)),
            Color32::from_rgba_premultiplied(64, 32, 16, 128),
            Rect::EVERYTHING,
        );
        let mut canvas = vec![0; 4 * 4 * 4];
        SoftwarePainter::default()
            .paint(&mut canvas, [4, 4], 1.0, &[primitive], white_texture())
            .unwrap();
        assert!(
            canvas.chunks_exact(4).all(|p| p == [16, 32, 64, 128]),
            "diagonal seam or channel-order error: {canvas:?}"
        );
    }

    #[test]
    fn clipped_triangle_scanline_left_of_canvas_returns_without_wrapping() {
        let mesh = Mesh {
            vertices: [pos2(-100.0, -10.0), pos2(-100.0, 10.0), pos2(20.0, 10.0)]
                .map(|pos| Vertex {
                    pos,
                    uv: Pos2::ZERO,
                    color: Color32::WHITE,
                })
                .to_vec(),
            indices: vec![0, 1, 2],
            ..Default::default()
        };
        let primitive = ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::ZERO, pos2(10.0, 10.0)),
            primitive: Primitive::Mesh(mesh),
        };
        let mut canvas = vec![0; 10 * 10 * 4];
        SoftwarePainter::default()
            .paint(&mut canvas, [10, 10], 1.0, &[primitive], white_texture())
            .unwrap();
        assert!(canvas[..5 * 10 * 4].iter().all(|channel| *channel == 0));
        assert!(canvas[8 * 10 * 4..].iter().any(|channel| *channel != 0));
    }

    #[test]
    fn long_fractional_shared_edges_have_neither_cracks_nor_double_blending() {
        let primitive = rectangle(
            Rect::from_min_max(pos2(0.12345, 0.12345), pos2(255.7654, 255.7654)),
            Color32::from_rgba_premultiplied(64, 32, 16, 128),
            Rect::EVERYTHING,
        );
        let mut canvas = vec![0; 256 * 256 * 4];
        SoftwarePainter::default()
            .paint(&mut canvas, [256, 256], 1.0, &[primitive], white_texture())
            .unwrap();
        for y in 1..255 {
            for x in 1..255 {
                let offset = (y * 256 + x) * 4;
                assert_eq!(
                    &canvas[offset..offset + 4],
                    &[16, 32, 64, 128],
                    "shared edge at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn solid_scanlines_match_per_pixel_edge_coverage() {
        let texture = (
            ColorImage::filled([1, 1], Color32::WHITE),
            TextureOptions::NEAREST,
        );
        let color = Color32::from_rgba_premultiplied(64, 32, 16, 128);
        let mut seed = 0x817c_9f23_u32;
        let mut coordinate = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed % 96) as f32 / 8.0 - 2.0
        };
        for case in 0..2_000 {
            let vertices = std::array::from_fn(|_| Vertex {
                pos: pos2(coordinate(), coordinate()),
                uv: Pos2::ZERO,
                color,
            });
            let mut actual = vec![0; 8 * 8 * 4];
            let mut expected = actual.clone();
            rasterize(&mut actual, 8, [0, 0, 8, 8], vertices, &texture);
            let mut normalized = vertices;
            let area = Edge::new(normalized[0].pos, normalized[1].pos).at(normalized[2].pos);
            if area < 0.0 {
                normalized.swap(1, 2);
            }
            if area.abs() >= f32::EPSILON {
                let edges = [
                    Edge::new(normalized[1].pos, normalized[2].pos),
                    Edge::new(normalized[2].pos, normalized[0].pos),
                    Edge::new(normalized[0].pos, normalized[1].pos),
                ];
                for y in 0..8 {
                    for x in 0..8 {
                        if covered(&edges, pos2(x as f32 + 0.5, y as f32 + 0.5)) {
                            let index = (y * 8 + x) * 4;
                            expected[index..index + 4].copy_from_slice(&[16, 32, 64, 128]);
                        }
                    }
                }
            }
            assert_eq!(actual, expected, "triangle {case}: {vertices:?}");
        }
    }

    #[test]
    fn textured_quad_matches_triangle_sampling() {
        let image = ColorImage::new(
            [2, 2],
            vec![
                Color32::RED,
                Color32::GREEN,
                Color32::BLUE,
                Color32::from_rgba_premultiplied(64, 32, 16, 128),
            ],
        );
        let mut mesh = Mesh::default();
        mesh.add_rect_with_uv(
            Rect::from_min_max(pos2(0.25, 0.75), pos2(7.5, 6.5)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        for filter in [TextureOptions::NEAREST, TextureOptions::LINEAR] {
            let texture = (image.clone(), filter);
            let mut fast = vec![0; 8 * 8 * 4];
            let mut scalar = fast.clone();
            assert!(rasterize_quad(
                &mut fast,
                8,
                [0, 0, 8, 8],
                &mesh.vertices,
                &mesh.indices[0..3],
                &mesh.indices[3..6],
                &texture,
                1.0,
                egui::Vec2::ZERO,
            ));
            for triangle in mesh.indices.chunks_exact(3) {
                rasterize(
                    &mut scalar,
                    8,
                    [0, 0, 8, 8],
                    std::array::from_fn(|i| mesh.vertices[triangle[i] as usize]),
                    &texture,
                );
            }
            for (index, (&actual, &expected)) in fast.iter().zip(&scalar).enumerate() {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "filter={filter:?}, byte={index}: {actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn scale_clip_and_reversed_winding_are_respected() {
        let mut primitive = rectangle(
            Rect::from_min_max(pos2(-1.0, -1.0), pos2(3.0, 3.0)),
            Color32::WHITE,
            Rect::from_min_max(pos2(0.5, 0.5), pos2(1.5, 1.5)),
        );
        let Primitive::Mesh(mesh) = &mut primitive.primitive else {
            unreachable!()
        };
        for triangle in mesh.indices.chunks_exact_mut(3) {
            triangle.swap(0, 2);
        }
        let mut canvas = vec![0; 4 * 4 * 4];
        SoftwarePainter::default()
            .paint(&mut canvas, [4, 4], 2.0, &[primitive], white_texture())
            .unwrap();
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(
                    canvas[(y * 4 + x) * 4 + 3],
                    if (1..3).contains(&x) && (1..3).contains(&y) {
                        255
                    } else {
                        0
                    }
                );
            }
        }
    }

    #[test]
    fn texture_updates_and_free_follow_egui_frame_order() {
        let mut painter = SoftwarePainter::default();
        let mut canvas = vec![0; 16];
        let mut mesh = Mesh::default();
        mesh.add_rect_with_uv(
            Rect::from_min_max(Pos2::ZERO, pos2(2.0, 2.0)),
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let primitive = ClippedPrimitive {
            clip_rect: Rect::EVERYTHING,
            primitive: Primitive::Mesh(mesh),
        };
        let mut delta = TexturesDelta::default();
        delta.push(
            TextureId::Managed(0),
            ImageDelta::full(
                ColorImage::filled([2, 2], Color32::RED),
                TextureOptions::NEAREST,
            ),
        );
        painter
            .paint(
                &mut canvas,
                [2, 2],
                1.0,
                std::slice::from_ref(&primitive),
                delta,
            )
            .unwrap();
        let mut patch = TexturesDelta::default();
        patch.push(
            TextureId::Managed(0),
            ImageDelta::partial(
                [1, 0],
                ColorImage::filled([1, 1], Color32::BLUE),
                TextureOptions::NEAREST,
            ),
        );
        patch.free(TextureId::Managed(0));
        painter
            .paint(&mut canvas, [2, 2], 1.0, &[primitive], patch)
            .unwrap();
        assert_eq!(&canvas[4..8], &[255, 0, 0, 255]);
        assert_eq!(&canvas[0..4], &[0, 0, 255, 255]);
        assert!(painter.textures.is_empty());
    }

    #[test]
    #[allow(clippy::float_cmp)] // Binary fractions are exactly representable.
    fn linear_filter_interpolates_premultiplied_texels() {
        let image = ColorImage::new(
            [2, 1],
            vec![
                Color32::TRANSPARENT,
                Color32::from_rgba_premultiplied(128, 0, 0, 128),
            ],
        );
        assert_eq!(
            sample(&image, egui::vec2(0.5, 0.5), TextureOptions::LINEAR),
            [64.0, 0.0, 0.0, 64.0]
        );
    }

    #[test]
    fn invalid_canvas_and_out_of_bounds_texture_patch_fail_closed() {
        let mut painter = SoftwarePainter::default();
        assert!(matches!(
            painter.paint(&mut [0; 3], [1, 1], 1.0, &[], TexturesDelta::default()),
            Err(PaintError::InvalidCanvas)
        ));
        painter
            .paint(&mut [0; 4], [1, 1], 1.0, &[], white_texture())
            .unwrap();
        let mut patch = TexturesDelta::default();
        patch.push(
            TextureId::Managed(0),
            ImageDelta::partial(
                [1, 0],
                ColorImage::filled([1, 1], Color32::WHITE),
                TextureOptions::NEAREST,
            ),
        );
        assert!(matches!(
            painter.paint(&mut [0; 4], [1, 1], 1.0, &[], patch),
            Err(PaintError::InvalidTexture)
        ));
    }
}
