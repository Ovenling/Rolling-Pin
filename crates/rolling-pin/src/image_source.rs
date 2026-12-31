//! Original-image recovery for browser native messaging and clipboard imports.
use std::{
    borrow::Cow,
    io::{self, Write},
    sync::Arc,
    time::{Duration, Instant},
};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};
use url::Url;

pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const NO_SOURCE: &str = "The browser did not supply a usable original image source.";

/// Stage the encoded source of a standalone image copied from a browser.
///
/// # Errors
/// Returns an error when the markup has no usable source or the image cannot
/// be read within the deadline and size limit.
pub fn stage_html_image(
    html: &[u8],
    destination: &mut impl Write,
    limit: u64,
    deadline: Instant,
) -> Result<(), &'static str> {
    let html = clipboard_html(html).ok_or(NO_SOURCE)?;
    let source = image_src(&html).ok_or(NO_SOURCE)?;
    let limit = limit.min(MAX_DOWNLOAD_BYTES);
    if let Ok(data) = data_url::DataUrl::process(&source) {
        if data.mime_type().type_ != "image" {
            return Err(NO_SOURCE);
        }
        let mut remaining = limit;
        data.decode(|part| {
            remaining = remaining
                .checked_sub(part.len() as u64)
                .ok_or("The image exceeds the configured byte limit.")?;
            destination
                .write_all(part)
                .map_err(|_| "Could not stage the image.")
        })
        .map_err(|error| match error {
            data_url::forgiving_base64::DecodeError::WriteError(error) => error,
            data_url::forgiving_base64::DecodeError::InvalidBase64(_) => NO_SOURCE,
        })?;
        if remaining == limit {
            return Err(NO_SOURCE);
        }
        return Ok(());
    }
    download_http_image(&source, destination, limit, deadline)
}

fn clipboard_html(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let utf16 = match bytes {
        [0xff, 0xfe, rest @ ..] => Some((rest, true)),
        [0xfe, 0xff, rest @ ..] => Some((rest, false)),
        [first, 0, ..] if first.is_ascii() => Some((bytes, true)),
        _ => None,
    };
    if let Some((bytes, little_endian)) = utf16 {
        let (chunks, tail) = bytes.as_chunks::<2>();
        if !tail.is_empty() {
            return None;
        }
        let read_unit: fn([u8; 2]) -> u16 = if little_endian {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let units: Vec<_> = chunks.iter().copied().map(read_unit).collect();
        return String::from_utf16(&units).ok().map(Cow::Owned);
    }
    std::str::from_utf8(bytes)
        .ok()
        .map(|text| Cow::Borrowed(text.trim_start_matches('\u{feff}')))
}

fn image_src(html: &str) -> Option<String> {
    let mut fragment = html.trim_matches(|ch: char| ch.is_whitespace() || ch == '\0');
    // GTK prefixes Firefox's fragment with a charset declaration.
    if fragment.starts_with("<meta ") {
        fragment = fragment.split_once('>')?.1.trim_start();
    }
    let tag = fragment.strip_suffix('>')?;
    let fragment = if tag.ends_with('/') {
        Cow::Borrowed(fragment)
    } else {
        Cow::Owned(format!("{tag}/>"))
    };
    // The browsers emit one quoted image element. Reject rich selections and
    // responsive images when there isn't one unambiguous source.
    let document = roxmltree::Document::parse(&fragment).ok()?;
    let image = document.root_element();
    if !image.tag_name().name().eq_ignore_ascii_case("img")
        || image.tag_name().namespace().is_some()
        || image.has_children()
        || image.attributes().any(|attr| {
            attr.name().eq_ignore_ascii_case("srcset") && !attr.value().trim().is_empty()
        })
    {
        return None;
    }
    let mut sources = image
        .attributes()
        .filter(|attr| attr.namespace().is_none() && attr.name().eq_ignore_ascii_case("src"));
    let source = sources.next()?.value().trim();
    sources.next().is_none().then(|| source.to_owned())
}

const INVALID_URL: &str = "Use a directly accessible HTTP or HTTPS image.";
const FAILED: &str = "Could not download the image. Check that its URL is directly accessible.";
const TOO_LARGE: &str = "The image exceeds the configured byte limit.";
const TIMED_OUT: &str = "The image download timed out.";
const ACCEPT: &str =
    "image/avif,image/jxl,image/webp,image/png,image/jpeg,image/svg+xml,image/*;q=0.8,*/*;q=0.5";
const MAX_REDIRECTS: usize = 5;

fn image_url(input: &str, base: Option<&Url>) -> Result<Url, &'static str> {
    if input.is_empty()
        || input
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control() || byte == b'\\')
    {
        return Err(INVALID_URL);
    }
    // A URL parser may repair a missing slash or remove empty userinfo.
    // Require a full HTTP(S) URL initially, and permit relative redirects.
    let absolute = input.split_once("://").and_then(|(scheme, rest)| {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            .then_some(rest)
    });
    if base.is_none() && absolute.is_none() {
        return Err(INVALID_URL);
    }
    if let Some(rest) = absolute.or_else(|| input.strip_prefix("//")) {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty() || authority.contains('@') {
            return Err(INVALID_URL);
        }
    }
    let mut url = Url::options()
        .base_url(base)
        .parse(input)
        .map_err(|_| INVALID_URL)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(INVALID_URL);
    }
    url.set_fragment(None);
    Ok(url)
}

pub fn is_http_image_url(url: &str) -> bool {
    image_url(url, None).is_ok()
}

// Keep the provider explicit for our small, statically linked MinGW and
// Linux builds. The ring backend does not offer hybrid post-quantum groups.
#[expect(
    deprecated,
    reason = "rustls 0.23.48 flags the ring provider for lack of hybrid key exchange"
)]
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn image_agent(roots: RootCerts) -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(tls_provider())
        .root_certs(roots)
        .build();
    let builder = Agent::config_builder().tls_config(tls);
    #[cfg(test)]
    let builder = builder.proxy(None);
    builder
        // Validate the *next* URL before a redirect can send credentials.
        .max_redirects(0)
        .build()
        .new_agent()
}

// Do not expose signed URLs, query strings or response bodies in diagnostics.
fn transfer_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::Timeout(_) => TIMED_OUT,
        ureq::Error::Io(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            TIMED_OUT
        }
        ureq::Error::BodyExceedsLimit(_) => TOO_LARGE,
        _ => FAILED,
    }
}

fn remaining(deadline: Instant) -> Result<Duration, &'static str> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(TIMED_OUT)
}

/// Stream the original encoded image into private staging storage.
///
/// # Errors
/// On invalid URLs, timeouts, oversized or incomplete downloads, or write
/// failures, the caller must discard any staged bytes before trying a fallback.
pub fn download_http_image(
    url: &str,
    destination: &mut impl Write,
    limit: u64,
    deadline: Instant,
) -> Result<(), &'static str> {
    let agent = image_agent(RootCerts::WebPki);
    download(
        &agent,
        url,
        destination,
        limit.min(MAX_DOWNLOAD_BYTES),
        deadline,
    )
}

fn download(
    agent: &Agent,
    url: &str,
    destination: &mut impl Write,
    limit: u64,
    deadline: Instant,
) -> Result<(), &'static str> {
    let mut url = image_url(url, None)?;
    for hop in 0..=MAX_REDIRECTS {
        let mut response = agent
            .get(url.as_str())
            .config()
            .timeout_global(Some(remaining(deadline)?))
            .build()
            .header("Accept", ACCEPT)
            .call()
            .map_err(transfer_error)?;
        match response.status().as_u16() {
            301 | 302 | 303 | 307 | 308 if hop < MAX_REDIRECTS => {
                let location = response
                    .headers()
                    .get("Location")
                    .and_then(|value| value.to_str().ok())
                    .ok_or(FAILED)?;
                url = image_url(location, Some(&url))?;
                continue;
            }
            200..=299 if response.status().as_u16() != 206 => {}
            _ => return Err(FAILED),
        }
        let expected = response.body().content_length();
        if expected.is_some_and(|size| size > limit) {
            return Err(TOO_LARGE);
        }
        // Bound chunked and close-delimited responses as well as declared sizes.
        let mut reader = response.body_mut().with_config().limit(limit).reader();
        let size =
            io::copy(&mut reader, destination).map_err(|error| transfer_error(error.into()))?;
        remaining(deadline)?;
        if size == 0 || expected.is_some_and(|length| length != size) {
            return Err(FAILED);
        }
        return Ok(());
    }
    Err(FAILED)
}

#[cfg(test)]
mod tests;
