use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use super::Gate;

struct WebSeedState {
    files: HashMap<String, Arc<Vec<u8>>>,
    gate: Gate,
}

pub struct WebSeed {
    url: Url,
    state: Arc<WebSeedState>,
    task: tokio::task::JoinHandle<()>,
}

impl WebSeed {
    pub async fn start(files: Vec<(String, Vec<u8>)>) -> Self {
        let payload: Vec<u8> = files
            .iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect();
        let single = files.len() == 1;
        let mut files: HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .map(|(path, bytes)| (path, Arc::new(bytes)))
            .collect();
        if single {
            files.insert(String::new(), Arc::new(payload));
        }
        let state = Arc::new(WebSeedState {
            files,
            gate: Gate::new(),
        });
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("a free loopback port");
        let address = listener.local_addr().expect("a bound address");
        let accept_state = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = accept_state.clone();
                tokio::spawn(serve(stream, state));
            }
        });
        Self {
            url: Url::parse(&format!("http://127.0.0.1:{}/", address.port()))
                .expect("a valid loopback URL"),
            state,
            task,
        }
    }

    pub fn url(&self) -> Url {
        self.url.clone()
    }

    pub fn gate(&self) -> Gate {
        self.state.gate.clone()
    }
}

impl Drop for WebSeed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn serve(mut stream: TcpStream, state: Arc<WebSeedState>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        match stream.read(&mut chunk).await {
            Ok(0) => return,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(end) = header_end(&buffer) {
                    break end;
                }
                if buffer.len() > 64 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut headers = HeaderMap::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(value.trim()),
        ) {
            headers.insert(name, value);
        }
    }
    let target = if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))
    {
        rest.find('/')
            .map(|slash| &rest[slash..])
            .unwrap_or("/")
            .to_string()
    } else {
        target
    };
    let path = match target.split_once('?') {
        Some((path, _)) => path.to_string(),
        None => target,
    };
    let relative = percent_decode(path.trim_start_matches('/'));
    let file = state
        .files
        .get(&relative)
        .or_else(|| {
            relative
                .split_once('/')
                .and_then(|(_, rest)| state.files.get(rest))
        })
        .or_else(|| {
            (state.files.len() == 1)
                .then(|| state.files.values().next())
                .flatten()
        });
    let Some(file) = file else {
        let _ = write_head(&mut stream, 404, &[], 0).await;
        let _ = stream.shutdown().await;
        return;
    };
    state.gate.wait().await;
    let len = file.len() as u64;
    let range = parse_range(
        headers
            .get(axum::http::header::RANGE)
            .and_then(|value| value.to_str().ok()),
        len,
    );
    let (status, start, end) = match range {
        RequestedRange::Whole => (200, 0, len.saturating_sub(1)),
        RequestedRange::Partial(start, end) => (206, start, end),
        RequestedRange::Unsatisfiable => {
            let _ = write_head(
                &mut stream,
                416,
                &[("Content-Range", format!("bytes */{len}"))],
                0,
            )
            .await;
            let _ = stream.shutdown().await;
            return;
        }
    };
    let body_len = if len == 0 { 0 } else { end - start + 1 };
    let mut extra = vec![("Accept-Ranges", "bytes".to_string())];
    if status == 206 {
        extra.push(("Content-Range", format!("bytes {start}-{end}/{len}")));
    }
    if write_head(&mut stream, status, &extra, body_len)
        .await
        .is_err()
    {
        return;
    }
    if method != "HEAD" && body_len > 0 {
        let mut position = start;
        while position <= end {
            let count = ((end - position + 1) as usize).min(64 * 1024);
            let slice = &file[position as usize..position as usize + count];
            if stream.write_all(slice).await.is_err() {
                return;
            }
            if stream.flush().await.is_err() {
                return;
            }
            position += count as u64;
        }
    }
    let _ = stream.shutdown().await;
}

async fn write_head(
    stream: &mut TcpStream,
    status: u16,
    extra: &[(&str, String)],
    len: u64,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {len}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n"
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await
}

enum RequestedRange {
    Whole,
    Partial(u64, u64),
    Unsatisfiable,
}

fn parse_range(header: Option<&str>, len: u64) -> RequestedRange {
    let Some(header) = header else {
        return RequestedRange::Whole;
    };
    let Some(rest) = header.strip_prefix("bytes=") else {
        return RequestedRange::Whole;
    };
    if rest.contains(',') || len == 0 {
        return RequestedRange::Whole;
    }
    let Some((first, second)) = rest.split_once('-') else {
        return RequestedRange::Whole;
    };
    if first.is_empty() && second.is_empty() {
        return RequestedRange::Whole;
    }
    let (start, end) = if first.is_empty() {
        let Some(suffix) = second.parse::<u64>().ok() else {
            return RequestedRange::Unsatisfiable;
        };
        if suffix == 0 {
            return RequestedRange::Unsatisfiable;
        }
        (len.saturating_sub(suffix), len - 1)
    } else {
        let Ok(start) = first.parse::<u64>() else {
            return RequestedRange::Unsatisfiable;
        };
        let end = if second.is_empty() {
            len - 1
        } else {
            match second.parse::<u64>() {
                Ok(end) => end.min(len - 1),
                Err(_) => return RequestedRange::Unsatisfiable,
            }
        };
        (start, end)
    };
    if start >= len || end < start {
        RequestedRange::Unsatisfiable
    } else {
        RequestedRange::Partial(start, end)
    }
}
