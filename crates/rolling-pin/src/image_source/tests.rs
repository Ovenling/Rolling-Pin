//! Loopback only. No public service, system certificate installation or browser profile.
use super::*;
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use std::{
    io::{BufRead, BufReader, Read},
    net::{TcpListener, TcpStream},
    thread,
};
use ureq::tls::Certificate;

const WAIT: Duration = Duration::from_secs(5);

fn serve(scheme: &str, respond: impl FnOnce(TcpStream) + Send + 'static) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!(
        "{scheme}://{}/picture?token=private",
        listener.local_addr().unwrap()
    );
    thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        respond(socket);
    });
    url
}

fn request(stream: &mut impl Read) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            return Ok(());
        }
    }
}

fn http(reply: &'static [u8]) -> String {
    serve("http", |mut stream| {
        request(&mut stream).unwrap();
        stream.write_all(reply).unwrap();
    })
}

fn https(hostname: &str) -> (String, RootCerts) {
    let identity = rcgen::generate_simple_self_signed(vec![hostname.to_owned()]).unwrap();
    let root = Certificate::from_der(identity.cert.der()).to_owned();
    let key = PrivatePkcs8KeyDer::from(identity.key_pair.serialize_der()).into();
    let config = ServerConfig::builder_with_provider(tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![identity.cert.der().clone()], key)
        .unwrap();
    let url = serve("https", move |stream| {
        let server = ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = StreamOwned::new(server, stream);
        // Clients testing an untrusted or mismatched certificate abort the handshake.
        if request(&mut tls).is_ok() {
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n\xff\x00\x01\x80");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    (url, RootCerts::new_with_certs(&[root]))
}

#[test]
fn https_verifies_chain_and_hostname_and_preserves_binary_bytes() {
    let (url, roots) = https("127.0.0.1");
    let mut bytes = Vec::new();
    download(
        &image_agent(roots),
        &url,
        &mut bytes,
        4,
        Instant::now() + WAIT,
    )
    .unwrap();
    assert_eq!(bytes, [255, 0, 1, 128]);

    let (url, _) = https("127.0.0.1");
    let mut bytes = Vec::new();
    assert_eq!(
        download_http_image(&url, &mut bytes, 4, Instant::now() + WAIT),
        Err(FAILED)
    );
    let (url, roots) = https("wrong.example");
    assert_eq!(
        download(
            &image_agent(roots),
            &url,
            &mut bytes,
            4,
            Instant::now() + WAIT
        ),
        Err(FAILED)
    );
    assert!(bytes.is_empty());
}

#[test]
fn streaming_limits_are_inclusive_and_reject_partial_responses() {
    for (reply, expected) in [
        (&b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n"[..], Ok(())),
        (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n0\r\n\r\n", Err(TOO_LARGE)),
        (b"HTTP/1.0 200 OK\r\n\r\nabcde", Err(TOO_LARGE)),
        (b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", Err(TOO_LARGE)),
        (b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc", Err(FAILED)),
        (b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\n\r\nabcd", Err(FAILED)),
        (b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", Err(FAILED)),
    ] {
        let mut bytes = Vec::new();
        assert_eq!(download_http_image(&http(reply), &mut bytes, 4, Instant::now()+WAIT), expected);
        assert!(bytes.len() <= 4);
        if expected.is_ok() { assert_eq!(bytes, b"abcd"); }
    }
}

#[test]
fn original_deadline_also_bounds_body_reads() {
    let url = serve("http", |mut stream| {
        request(&mut stream).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nabc")
            .unwrap();
        thread::sleep(Duration::from_secs(2));
    });
    let start = Instant::now();
    let result = download_http_image(&url, &mut Vec::new(), 8, start + Duration::from_millis(350));
    assert_eq!(result, Err(TIMED_OUT));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        download_http_image(&url, &mut Vec::new(), 8, start),
        Err(TIMED_OUT)
    );
}

#[test]
fn validates_redirect_destinations_before_sending_another_request() {
    let base = image_url("https://example.org/path/image?token=private", None).unwrap();
    assert_eq!(
        image_url("../second?x=%20+@#ignored", Some(&base))
            .unwrap()
            .as_str(),
        "https://example.org/second?x=%20+@"
    );
    for invalid in [
        "//user:pass@example.org/",
        "//@example.org/",
        "file:///tmp/img",
        "data:image/png,x",
        "ftp://example.org",
        "/path\r\nother",
        "https://example.org\\@other",
    ] {
        assert_eq!(image_url(invalid, Some(&base)), Err(INVALID_URL));
    }
    assert!(!is_http_image_url("https:///example.org"));
    assert!(!is_http_image_url("https://@example.org"));
    assert!(!is_http_image_url("https:example.org/a://b"));
    assert!(!is_http_image_url("https://user@example.org"));
    assert!(is_http_image_url("HTTPS://example.org/my@picture"));
}
