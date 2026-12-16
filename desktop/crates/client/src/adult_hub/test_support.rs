//! Shared mock-server helpers for the wire tests.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

/// Reason phrase for a mock response, shared by both mock servers so a status
/// one of them can send is never unmapped in the other.
fn status_text(status: u16) -> &'static str {
    match status {
        200 => "200 OK",
        202 => "202 Accepted",
        206 => "206 Partial Content",
        301 => "301 Moved Permanently",
        302 => "302 Found",
        304 => "304 Not Modified",
        307 => "307 Temporary Redirect",
        308 => "308 Permanent Redirect",
        400 => "400 Bad Request",
        401 => "401 Unauthorized",
        403 => "403 Forbidden",
        404 => "404 Not Found",
        409 => "409 Conflict",
        416 => "416 Range Not Satisfiable",
        429 => "429 Too Many Requests",
        500 => "500 Internal Server Error",
        502 => "502 Bad Gateway",
        503 => "503 Service Unavailable",
        other => panic!("unmapped mock status code: {other}"),
    }
}

pub(super) fn spawn_mock_server<F>(handler: F) -> (String, thread::JoinHandle<()>)
where
    F: FnOnce(&str, &str, &str) -> (u16, Vec<(&'static str, &'static str)>, String)
        + Send
        + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://127.0.0.1:{}", addr.port());

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept connection");
        let mut raw_data = Vec::new();
        let mut buf = [0u8; 4096];
        let header_sep = b"\r\n\r\n";
        let mut body_start = None;
        let mut content_length = None;

        loop {
            let n = stream.read(&mut buf).expect("read request");
            if n == 0 {
                break;
            }
            raw_data.extend_from_slice(&buf[..n]);

            if body_start.is_none() {
                if let Some(pos) = raw_data.windows(4).position(|w| w == header_sep) {
                    body_start = Some(pos + 4);
                    let headers_str = String::from_utf8_lossy(&raw_data[..pos]);
                    for line in headers_str.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                if let Ok(len) = v.trim().parse::<usize>() {
                                    content_length = Some(len);
                                }
                            }
                        }
                    }
                }
            }

            if let Some(start) = body_start {
                let needed_body = content_length.unwrap_or(0);
                if raw_data.len() >= start + needed_body {
                    break;
                }
            }
        }

        let (headers_part, body) = if let Some(start) = body_start {
            let h = String::from_utf8_lossy(&raw_data[..start - 4]).to_string();
            let b = String::from_utf8_lossy(&raw_data[start..]).to_string();
            (h, b)
        } else {
            (
                String::from_utf8_lossy(&raw_data).to_string(),
                String::new(),
            )
        };
        let first_line = headers_part.lines().next().unwrap_or("").to_string();

        let (status, headers, response_body) = handler(&first_line, &headers_part, &body);
        let status_text = status_text(status);

        let has_content_length = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        let mut resp = format!("HTTP/1.1 {status_text}\r\nConnection: close\r\n");
        if !has_content_length {
            resp.push_str(&format!("Content-Length: {}\r\n", response_body.len()));
        }
        for (k, v) in headers {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str("\r\n");
        resp.push_str(&response_body);

        stream.write_all(resp.as_bytes()).expect("write response");
        stream.flush().expect("flush response");
    });

    (url, handle)
}

pub(super) fn spawn_mock_server_n<F>(
    count: usize,
    mut handler: F,
) -> (String, thread::JoinHandle<()>)
where
    F: FnMut(usize, &str, &str, &str) -> (u16, Vec<(&'static str, &'static str)>, String)
        + Send
        + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://127.0.0.1:{}", addr.port());

    let handle = thread::spawn(move || {
        for attempt in 0..count {
            let (mut stream, _) = listener.accept().expect("accept connection");
            let mut raw_data = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).expect("read request");
                if n == 0 {
                    break;
                }
                raw_data.extend_from_slice(&buf[..n]);
                if raw_data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let first_line = String::from_utf8_lossy(&raw_data)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let (status, headers, response_body) = handler(attempt, &first_line, "", "");
            let status_text = status_text(status);
            let mut resp = format!(
                "HTTP/1.1 {status_text}\r\nConnection: close\r\nContent-Length: {}\r\n",
                response_body.len()
            );
            for (k, v) in headers {
                resp.push_str(&format!("{k}: {v}\r\n"));
            }
            resp.push_str("\r\n");
            resp.push_str(&response_body);
            stream.write_all(resp.as_bytes()).expect("write response");
            stream.flush().expect("flush response");
        }
    });

    (url, handle)
}
