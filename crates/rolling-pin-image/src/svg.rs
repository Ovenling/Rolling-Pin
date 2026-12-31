//! SVG imports are self-contained. Only the system font database is shared
//! between pins. Embedded images and rendering budgets belong to one document.

use super::{Bitmap, MAX_INPUT_BYTES, limits, raster, rgba_len, write_png};
use image::{ImageDecoder, ImageFormat, ImageReader};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{self, roxmltree},
};
use std::{
    io::Cursor,
    sync::{Arc, LazyLock, Mutex},
};

pub(super) const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;
const MAX_EMBEDDED_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 96;

static SYSTEM_FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut database = usvg::fontdb::Database::new();
    database.load_system_fonts();
    // usvg falls back to the generic serif family. Minimal desktops may
    // have no matching alias for fontdb's default family.
    use usvg::fontdb::{Family, Query};
    if database
        .query(&Query {
            families: &[Family::Serif],
            ..Query::default()
        })
        .is_none()
    {
        let fallback = database
            .query(&Query {
                families: &[
                    Family::Name("DejaVu Serif"),
                    Family::Name("DejaVu Sans"),
                    Family::SansSerif,
                ],
                ..Query::default()
            })
            .and_then(|id| database.face(id))
            .or_else(|| database.faces().next())
            .and_then(|face| face.families.first())
            .map(|(name, _)| name.clone());
        if let Some(name) = fallback {
            database.set_serif_family(name);
        }
    }
    Arc::new(database)
});

pub(super) fn decode<D: super::Destination>(
    bytes: &[u8],
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err("SVG input exceeds 8 MiB".to_owned().into());
    }
    let xml = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let document = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            allow_dtd: false,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;
    let mut has_text = false;
    for node in document.root_element().descendants().skip(1) {
        if node.ancestors().nth(MAX_DEPTH).is_some() {
            return Err("SVG nesting limit exceeded".to_owned().into());
        }
        has_text |= node.has_tag_name("text");
    }

    let state = Arc::new(Mutex::new(Embedded {
        pixels_left: max_pixels.min(MAX_EMBEDDED_PIXELS),
        bytes_left: MAX_SVG_BYTES,
        images_left: 128,
        retained: 0,
        error: None,
    }));
    let images = Arc::clone(&state);
    let mut options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            // The default string resolver may open arbitrary local paths.
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(move |mime, bytes, _| {
                let mut budget = images.lock().ok()?;
                if budget.error.is_some() {
                    return None;
                }
                match budget.resolve(mime, &bytes) {
                    Ok(kind) => kind,
                    Err(error) => {
                        budget.error = Some(error);
                        None
                    }
                }
            }),
        },
        ..Default::default()
    };
    if has_text {
        options.fontdb = Arc::clone(&SYSTEM_FONTS);
    }
    let tree = usvg::Tree::from_xmltree(&document, &options).map_err(|e| e.to_string())?;
    drop(options);
    let mut images = state.lock().map_err(|e| e.to_string())?;
    if let Some(error) = images.error.take() {
        return Err(error.into());
    }
    if tree.root().children().is_empty() {
        return Err("SVG has no supported content".to_owned().into());
    }

    let size = tree.size().to_int_size();
    let (width, height) = size.dimensions();
    let canvas = rgba_len(width, height, max_pixels)? as u64;
    let mut available = MAX_INPUT_BYTES
        .checked_sub(canvas + images.retained)
        .ok_or_else(|| "SVG bitmap budget exceeded".to_owned())?;
    check_layers(tree.root(), Transform::identity(), &mut available, 0)?;
    dest.reserve(width, height, MAX_INPUT_BYTES - available)?;
    let mut pixmap =
        Pixmap::new(width, height).ok_or_else(|| "Invalid SVG dimensions".to_owned())?;
    resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
    dest.store(Bitmap {
        width,
        height,
        rgba: pixmap.take_demultiplied(),
    })
}

struct Embedded {
    pixels_left: u64,
    bytes_left: usize,
    images_left: usize,
    retained: u64,
    error: Option<String>,
}

impl Embedded {
    fn resolve(&mut self, mime: &str, bytes: &[u8]) -> Result<Option<usvg::ImageKind>, String> {
        // Repeated <use> elements can resolve the same payload many times.
        self.images_left = self
            .images_left
            .checked_sub(1)
            .ok_or("Too many SVG images")?;
        self.bytes_left = self
            .bytes_left
            .checked_sub(bytes.len())
            .ok_or("SVG data URI budget exceeded")?;
        let image = if super::avif::recognizes(bytes)
            && matches!(
                mime,
                "image/avif" | "application/octet-stream" | "text/plain"
            ) {
            super::avif::decode(bytes, self.pixels_left, &mut super::Heap)?
        } else if let Some(image) = self.raster_image(mime, bytes)? {
            image
        } else {
            return Ok(None);
        };
        self.pixels_left -= u64::from(image.width) * u64::from(image.height);
        let mut png = Vec::new();
        write_png(&mut png, &image)?;
        self.retained += png.len() as u64;
        Ok(Some(usvg::ImageKind::PNG(Arc::new(png))))
    }

    fn raster_image(&self, mime: &str, bytes: &[u8]) -> Result<Option<Bitmap>, String> {
        let Ok(
            format @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP),
        ) = image::guess_format(bytes)
        else {
            return Ok(None);
        };
        if !matches!(mime, "text/plain" | "application/octet-stream")
            && mime != format.to_mime_type()
            && !(format == ImageFormat::Jpeg && mime == "image/jpg")
        {
            return Ok(None);
        }

        // Normalize one validated frame to RGBA PNG. This keeps resvg's
        // second decode on the same dimensions, including animated inputs.
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut policy = limits();
        policy.max_alloc = Some(MAX_EMBEDDED_PIXELS * 4);
        reader.limits(policy);
        let decoder = reader
            .into_decoder()
            .map_err(|e| format!("Embedded SVG image: {e}"))?;
        let (width, height) = decoder.dimensions();
        let pixels = u64::from(width) * u64::from(height);
        if pixels > self.pixels_left || decoder.total_bytes() > MAX_EMBEDDED_PIXELS * 4 {
            return Err("Embedded SVG images exceed the pixel budget".into());
        }
        let image = raster(decoder, self.pixels_left, &mut super::Heap)?;
        Ok(Some(image))
    }
}

// A tiny viewport may still request an enormous pattern tile or filter
// intermediate. Follow resvg's transform order before allocating the canvas.
fn check_layers(
    group: &usvg::Group,
    transform: Transform,
    available: &mut u64,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("SVG rendering depth exceeded".into());
    }
    for node in group.children() {
        let child = match node {
            usvg::Node::Group(child) => child.as_ref(),
            usvg::Node::Text(text) => text.flattened(),
            usvg::Node::Image(_) => continue,
            usvg::Node::Path(path) => {
                for paint in [
                    path.fill().map(|f| f.paint()),
                    path.stroke().map(|s| s.paint()),
                ]
                .into_iter()
                .flatten()
                {
                    if let usvg::Paint::Pattern(pattern) = paint {
                        let (sx, sy) = transform.pre_concat(pattern.transform()).get_scale();
                        let width = (pattern.rect().width() * sx).round() as u32;
                        let height = (pattern.rect().height() * sy).round() as u32;
                        if width == 0 || height == 0 {
                            continue;
                        }
                        let bytes = rgba_len(width, height, u64::MAX)? as u64;
                        *available = available
                            .checked_sub(bytes)
                            .ok_or("SVG pattern budget exceeded")?;
                        check_layers(
                            pattern.root(),
                            Transform::from_scale(sx, sy),
                            available,
                            depth + 1,
                        )?;
                    }
                }
                continue;
            }
        };
        let transform = transform.pre_concat(child.transform());
        if child.should_isolate() {
            let area = child
                .layer_bounding_box()
                .transform(transform)
                .ok_or("Invalid SVG layer bounds")?;
            let width = (area.width().ceil() as u32).saturating_add(4);
            let height = (area.height().ceil() as u32).saturating_add(4);
            let bytes = rgba_len(width, height, u64::MAX)? as u64;
            let charge = |remaining: &mut u64| -> Result<(), String> {
                *remaining = remaining
                    .checked_sub(bytes)
                    .ok_or("SVG layer budget exceeded")?;
                Ok(())
            };
            charge(available)?;
            for primitive in child.filters().iter().flat_map(|f| f.primitives()) {
                charge(available)?;
                if let usvg::filter::Kind::Image(image) = primitive.kind() {
                    // feImage renders its own scene with only the parent scale.
                    let (sx, sy) = transform.get_scale();
                    check_layers(
                        image.root(),
                        Transform::from_scale(sx, sy),
                        available,
                        depth + 1,
                    )?;
                }
            }
            let mut mask = child.mask();
            let mut mask_depth = depth;
            while let Some(current) = mask {
                charge(available)?;
                mask_depth += 1;
                check_layers(current.root(), transform, available, mask_depth)?;
                mask = current.mask();
            }
            let mut clip = child.clip_path();
            let mut clip_depth = depth;
            while let Some(current) = clip {
                charge(available)?;
                clip_depth += 1;
                check_layers(
                    current.root(),
                    transform.pre_concat(current.transform()),
                    available,
                    clip_depth,
                )?;
                clip = current.clip_path();
            }
        }
        check_layers(child, transform, available, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;
    use std::fmt::Write;

    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        let mut result = format!("data:{mime},");
        for byte in bytes {
            write!(result, "%{byte:02X}").unwrap();
        }
        result
    }

    #[test]
    fn text_uses_system_fonts() {
        let xml = br#"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="40">
            <text x="2" y="30" font-size="24" font-family="Arial, DejaVu Sans, sans-serif" fill="blue">Pin</text></svg>"#;
        let bitmap = decode(xml, 128 * 40).unwrap();
        assert!(
            bitmap
                .rgba
                .chunks_exact(4)
                .any(|pixel| pixel[2] > 200 && pixel[3] > 200)
        );
    }

    #[test]
    fn text_renders_without_a_matching_installed_family() {
        for family in ["", "font-family='MissingRollingPinTestFont'"] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="40">
                <text {family} x="2" y="30" font-size="24">Pin</text></svg>"#
            );
            let bitmap = decode(svg.as_bytes(), 128 * 40).unwrap();
            assert!(bitmap.rgba.chunks_exact(4).any(|pixel| pixel[3] > 200));
        }
    }

    #[test]
    fn png_and_jpeg_preserve_placement_and_transparency() {
        let image = Bitmap {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 128, 0, 0, 0, 0],
        };
        let mut png = Vec::new();
        write_png(&mut png, &image).unwrap();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[0, 0, 255], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="1">
            <image href="{}" width="2" height="1"/>
            <image href="{}" x="3" width="1" height="1"/></svg>"#,
            data_uri("image/png", &png),
            data_uri("image/jpeg", &jpeg)
        );
        let image = decode(svg.as_bytes(), 4).unwrap();
        assert_eq!(&image.rgba[..4], &[255, 0, 0, 128]);
        assert_eq!(image.rgba[7], 0);
        assert_eq!(image.rgba[11], 0);
        assert!(image.rgba[14] >= 250 && image.rgba[15] == 255);
    }

    #[test]
    fn embedded_pixels_are_limited_across_references_even_when_scaled_down() {
        // Existing 64x48 red.webp image-format fixture.
        let data =
            "data:image/webp;base64,UklGRiIAAABXRUJQVlA4TBUAAAAvP8ALAAcQ/Y/+B4CE8H+9GNH/1A8A";
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="3">
            <image width="4" height="3" href="{data}"/>
            <image x="4" width="4" height="3" href="{data}"/></svg>"#
        );
        assert!(decode(svg.as_bytes(), 64 * 48 * 2 - 1).is_err());
        let image = decode(svg.as_bytes(), 64 * 48 * 2).unwrap();
        assert_eq!(&image.rgba[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn external_and_nested_images_cannot_replace_visible_content() {
        let xml = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">
            <rect width="2" height="2" fill="red"/>
            <image width="4" height="2" href="file:///C:/test.png"/>
            <image width="4" height="2" href="https://example.invalid/test.png"/>
            <image width="4" height="2" href="data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%3E%3Crect%20width='100'%20height='100'/%3E%3C/svg%3E"/>
        </svg>"#;
        let image = decode(xml, 8).unwrap();
        assert_eq!(&image.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(image.rgba[15], 0);
        assert!(
            decode(
                br#"<svg xmlns="http://www.w3.org/2000/svg"><svg/></svg>"#,
                10000
            )
            .is_err()
        );
    }

    #[test]
    fn inline_viewports_and_embedded_avif_use_the_same_pixel_budget() {
        let bytes =
            include_bytes!("../../rolling-pin/tests/fixtures/image-formats/alpha-10bit.avif");
        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">
            <svg width="64" height="48"><image width="64" height="48" href="{}"/></svg>
            </svg>"#,
            data_uri("image/avif", bytes)
        );
        let image = decode(xml.as_bytes(), 64 * 48).unwrap();
        let left = &image.rgba[4 * 5..][..4];
        assert!(left[2] > 205 && left[3].abs_diff(128) <= 3, "{left:?}");
        let right = &image.rgba[4 * 48..][..4];
        assert!(right[0] > 205 && right[3] >= 250, "{right:?}");
        assert!(decode(xml.as_bytes(), 64 * 48 - 1).is_err());
    }

    #[test]
    fn filter_images_and_chained_masks_share_the_layer_budget() {
        for effect in ["filter", "mask"] {
            let xml = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
                <defs>
                    <pattern id="tile" width="64" height="64" patternUnits="userSpaceOnUse">
                        <rect width="2" height="2" fill="white"/>
                    </pattern>
                    <rect id="paint" width="4" height="4" fill="url(#tile)"/>
                    <filter id="filter"><feImage href="#paint"/></filter>
                    <mask id="inner"><use href="#paint"/></mask>
                    <mask id="mask" mask="url(#inner)"><rect width="4" height="4" fill="white"/></mask>
                </defs>
                <rect width="4" height="4" {effect}="url(#{effect})"/></svg>"##
            );
            let tree = usvg::Tree::from_str(&xml, &usvg::Options::default()).unwrap();
            let check =
                |mut budget| check_layers(tree.root(), Transform::identity(), &mut budget, 0);
            assert_eq!(
                check(4096).unwrap_err(),
                "SVG pattern budget exceeded",
                "{effect}"
            );
            check(32768).unwrap();
        }
    }

    #[test]
    fn tiny_output_does_not_authorize_huge_pattern_tiles() {
        let xml = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
            <defs><pattern id="a" width="50000" height="50000" patternUnits="userSpaceOnUse">
            <rect width="1" height="1"/></pattern></defs>
            <rect width="4" height="4" fill="url(#a)"/></svg>"#;
        assert!(decode(xml, 16).is_err());
    }
}
