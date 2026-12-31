/// Whether a MIME type (without parameters) names a built-in image format.
/// The decoder still identifies and validates the actual bytes independently.
#[must_use]
pub fn supports_mime(mime: &str) -> bool {
    const TYPES: &[&str] = &[
        "image/png",
        "image/x-png",
        "image/apng",
        "image/vnd.mozilla.apng",
        "image/jpeg",
        "image/jpg",
        "image/pjpeg",
        "image/jxl",
        "image/avif",
        "image/avif-sequence",
        "image/webp",
        "image/svg+xml",
        "image/gif",
        "image/bmp",
        "image/x-bmp",
        "image/x-ms-bmp",
        "image/tiff",
        "image/tif",
        "image/x-tiff",
        "image/tga",
        "image/targa",
        "image/x-tga",
        "image/x-targa",
        "image/x-icb",
        "image/vnd.microsoft.icon",
        "image/ico",
        "image/icon",
        "image/x-ico",
        "image/x-icon",
        "image/x-portable-anymap",
        "image/x-portable-bitmap",
        "image/x-portable-graymap",
        "image/x-portable-pixmap",
        "image/x-portable-arbitrarymap",
        "image/pnm",
        "image/pbm",
        "image/pgm",
        "image/ppm",
        "image/pam",
        "image/qoi",
        "image/x-qoi",
    ];
    TYPES.iter().any(|name| name.eq_ignore_ascii_case(mime))
}

#[cfg(test)]
mod tests {
    use super::supports_mime;

    #[test]
    fn built_in_formats_include_platform_aliases() {
        for mime in [
            "image/png",
            "image/jpeg",
            "IMAGE/JXL",
            "image/avif",
            "image/webp",
            "image/svg+xml",
            "image/gif",
            "image/x-MS-bmp",
            "image/tiff",
            "image/x-targa",
            "image/x-icon",
            "image/vnd.microsoft.icon",
            "image/x-portable-anymap",
            "image/x-portable-bitmap",
            "image/x-portable-graymap",
            "image/x-portable-pixmap",
            "image/pam",
            "image/qoi",
            "image/x-qoi",
        ] {
            assert!(supports_mime(mime), "{mime}");
        }
    }

    #[test]
    fn unsupported_offers_are_not_advertised() {
        for mime in [
            "image/heif",
            "image/heic",
            "image/heic-sequence",
            "image/x-icns",
            "image/x-win-cursor",
            "image/x-xbitmap",
            "image/x-xpixmap",
            "image/x-quicktime",
            "image/svg+xml-compressed",
            "application/octet-stream",
            "text/plain",
            "image/*",
        ] {
            assert!(!supports_mime(mime), "{mime}");
        }
    }
}
