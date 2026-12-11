pub mod ui;

use std::str::FromStr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_EXPOSE_HEADERS, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    LOCATION, ORIGIN, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::Response;
use serde_json::Value;
use url::Url;

use crate::app::{Debrief, PlayResponse, ServiceError};
use crate::config::Token;
use crate::domain::stremio::{
    ContentId, ContentRef, LinkError, Offer, PlayDescriptor, PlayKey, StremioType,
};
use crate::domain::torrent::InfoHash;
use crate::infra::backends::DownloadBackend;
use crate::stdx::encoding::encode_uri_component;

#[derive(Clone, Debug)]
pub struct TokenPath(Token);

#[derive(Clone, Debug)]
pub struct ContentPath(ContentRef);

#[derive(Clone, Debug)]
pub struct PlayPath(PlayDescriptor);

#[derive(Clone, Debug)]
pub struct RangeHeader(Option<String>);

#[derive(Clone, Debug)]
pub struct TorrentPath(InfoHash);

impl TokenPath {
    fn parse(raw: Option<&str>, token: &Token) -> Result<Self, ServiceError> {
        match raw {
            Some(raw) if token.matches(raw) => Ok(Self(token.clone())),
            _ => Err(ServiceError::NotFound),
        }
    }
}

impl ContentPath {
    fn parse(kind: &str, id: &str) -> Option<Self> {
        let kind = StremioType::parse(kind)?;
        let id = ContentId::from_str(id).ok()?;
        Some(Self(ContentRef { kind, id }))
    }
}

impl PlayPath {
    fn parse(link: &str, key: &PlayKey) -> Result<Self, LinkError> {
        PlayDescriptor::decode(link, key).map(Self)
    }
}

impl RangeHeader {
    fn from_headers(headers: &HeaderMap) -> Self {
        let values: Vec<String> = headers
            .get_all(RANGE)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .collect();
        Self((!values.is_empty()).then(|| values.join(", ")))
    }
}

impl TorrentPath {
    fn parse(hash: &str) -> Result<Self, ServiceError> {
        let lowercase_hex = hash.len() == 40
            && hash
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !lowercase_hex {
            return Err(ServiceError::InvalidTorrent);
        }
        hash.parse::<InfoHash>()
            .map(Self)
            .map_err(|_| ServiceError::InvalidTorrent)
    }
}

pub fn router<B: DownloadBackend + 'static>(debrief: Arc<Debrief<B>>) -> Router {
    Router::new()
        .fallback(dispatch::<B>)
        .with_state(debrief)
        .layer(middleware::from_fn(cors))
}

async fn cors(request: Request, next: Next) -> Response {
    if request.method() == Method::OPTIONS {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        add_cors_headers(response.headers_mut());
        return response;
    }
    let mut response = next.run(request).await;
    add_cors_headers(response.headers_mut());
    response
}

fn add_cors_headers(headers: &mut HeaderMap) {
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, OPTIONS"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Range, Content-Type"),
    );
    headers.insert(
        ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges"),
    );
    headers.insert(
        "access-control-allow-private-network",
        HeaderValue::from_static("true"),
    );
}

async fn dispatch<B: DownloadBackend>(
    State(debrief): State<Arc<Debrief<B>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let head = method == Method::HEAD;
    let target = uri
        .path_and_query()
        .map(|path| path.as_str())
        .unwrap_or("/");
    let url = match normalize_target(debrief.config().base_url().as_str(), target) {
        Ok(url) => url,
        Err(_) => return fault_message(StatusCode::BAD_GATEWAY, "Invalid URL", head),
    };
    let mut segments = url.path().split('/').filter(|segment| !segment.is_empty());
    let Some(raw_token) = segments.next() else {
        return fault(StatusCode::NOT_FOUND, "notFound", head);
    };
    let token = match TokenPath::parse(Some(raw_token), debrief.config().token()) {
        Ok(token) => token,
        Err(error) => return error_response(error, head),
    };
    let rest: Vec<&str> = segments.collect();
    if rest.len() == 3 && rest[0] == "torrents" && matches!(rest[2], "pause" | "resume" | "evict") {
        if method != Method::POST {
            return fault(StatusCode::METHOD_NOT_ALLOWED, "invalidMethod", head);
        }
        if !origin_allowed(&headers, debrief.config().base_url().as_str()) {
            return fault(StatusCode::FORBIDDEN, "invalidSource", head);
        }
        let hash = match TorrentPath::parse(rest[1]) {
            Ok(hash) => hash,
            Err(error) => return error_response(error, head),
        };
        return control(&debrief, hash.0, rest[2], &token).await;
    }
    if method != Method::GET && method != Method::HEAD {
        return fault(StatusCode::METHOD_NOT_ALLOWED, "invalidMethod", head);
    }
    let addon_base = addon_base(&debrief, &token);
    match rest.as_slice() {
        [] | ["configure", ..] => {
            dashboard(&debrief, &addon_base, None, StatusCode::OK, head).await
        }
        ["guide", ..] => guide(&addon_base, head),
        ["manifest.json"] => manifest(&debrief, &addon_base, head).await,
        ["downloads.json", ..] => downloads(&debrief, head).await,
        ["sources.json", ..] => sources(&debrief, head).await,
        ["stream", kind, id] if id.ends_with(".json") => {
            streams(&debrief, kind, id, &token, head).await
        }
        ["assets", name] if matches!(*name, "logo.png" | "icon.svg" | "style.css") => {
            asset(name, head)
        }
        ["play", link, ..] => {
            play(
                &debrief,
                link,
                RangeHeader::from_headers(&headers),
                method,
                head,
            )
            .await
        }
        _ => fault(StatusCode::NOT_FOUND, "notFound", head),
    }
}

fn addon_base<B: DownloadBackend>(debrief: &Debrief<B>, token: &TokenPath) -> String {
    format!(
        "{}/{}",
        debrief.config().base_url().as_str(),
        token.0.as_str()
    )
}

fn normalize_target(base: &str, target: &str) -> Result<Url, url::ParseError> {
    Url::parse(base)?.join(target)
}

fn origin_allowed(headers: &HeaderMap, base: &str) -> bool {
    let origins: Vec<String> = headers
        .get_all(ORIGIN)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect();
    if origins.is_empty() {
        return true;
    }
    let actual = origins.join(", ");
    if actual.is_empty() {
        return true;
    }
    let expected = Url::parse(base)
        .expect("baseUrl is a valid URL")
        .origin()
        .ascii_serialization();
    actual == expected
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .and_then(|byte| char::from(*byte).to_digit(16))?;
            let low = bytes
                .get(index + 2)
                .and_then(|byte| char::from(*byte).to_digit(16))?;
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn bytes_response(
    status: StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
    head: bool,
) -> Response {
    let length = body.len();
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
    });
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).expect("a length is a valid header value"),
    );
    response
}

fn json_response(status: StatusCode, value: &Value, head: bool) -> Response {
    let mut response = bytes_response(
        status,
        "application/json",
        serde_json::to_vec(value).expect("a JSON value serializes"),
        head,
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn html_response(status: StatusCode, html: String, head: bool) -> Response {
    let mut response = bytes_response(status, "text/html; charset=utf-8", html.into_bytes(), head);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn fault(status: StatusCode, key: &str, head: bool) -> Response {
    fault_message(status, ui::error_message(key), head)
}

fn fault_message(status: StatusCode, message: &str, head: bool) -> Response {
    json_response(status, &serde_json::json!({ "error": message }), head)
}

fn error_parts(error: &ServiceError) -> (StatusCode, String) {
    match error {
        ServiceError::NotFound => (StatusCode::NOT_FOUND, "notFound".into()),
        ServiceError::InvalidSource => (StatusCode::FORBIDDEN, "invalidSource".into()),
        ServiceError::InvalidTorrent => (StatusCode::BAD_REQUEST, "invalidTorrent".into()),
        ServiceError::UnsafePath => (StatusCode::BAD_REQUEST, "unsafePath".into()),
        ServiceError::MissingVideo => (StatusCode::NOT_FOUND, "missingVideo".into()),
        ServiceError::InvalidRange { .. } => {
            (StatusCode::RANGE_NOT_SATISFIABLE, "invalidRange".into())
        }
        ServiceError::Paused => (StatusCode::CONFLICT, "torrentPaused".into()),
        ServiceError::Busy => (StatusCode::CONFLICT, "torrentBusy".into()),
        ServiceError::EvictBusy => (StatusCode::CONFLICT, "evictBusy".into()),
        ServiceError::Stopped => (StatusCode::CONFLICT, "torrentStopped".into()),
        ServiceError::MetadataTimeout => (StatusCode::GATEWAY_TIMEOUT, "metadataTimeout".into()),
        ServiceError::CacheFull => (StatusCode::INSUFFICIENT_STORAGE, "cacheFull".into()),
        ServiceError::NoDisk => (StatusCode::INSUFFICIENT_STORAGE, "noDisk".into()),
        ServiceError::ForeignTorrent => (StatusCode::BAD_GATEWAY, "foreignTorrent".into()),
        ServiceError::Backend(message) | ServiceError::Addon(message) => {
            (StatusCode::BAD_GATEWAY, message.clone())
        }
        ServiceError::Store(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        ServiceError::Io(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

fn error_response(error: ServiceError, head: bool) -> Response {
    let (status, key) = error_parts(&error);
    let mut response = fault_message(status, ui::error_message(&key), head);
    if let ServiceError::InvalidRange { len } = error {
        response.headers_mut().insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes */{len}")).expect("a content range is ASCII"),
        );
    }
    response
}

async fn manifest<B: DownloadBackend>(
    debrief: &Debrief<B>,
    addon_base: &str,
    head: bool,
) -> Response {
    let mut types: Vec<String> = ["movie", "series", "anime", "other"]
        .iter()
        .map(|kind| (*kind).to_string())
        .collect();
    for source in debrief.sources().await {
        for kind in source.types {
            if !types.iter().any(|known| known == kind.as_str()) {
                types.push(kind.as_str().to_string());
            }
        }
    }
    let value = serde_json::json!({
        "id": "stremio.debrief",
        "version": env!("CARGO_PKG_VERSION"),
        "name": ui::MANIFEST_NAME,
        "description": ui::MANIFEST_DESCRIPTION,
        "logo": format!("{addon_base}/assets/logo.png"),
        "resources": ["stream"],
        "types": types,
        "catalogs": [],
        "behaviorHints": { "configurable": true, "p2p": true },
    });
    json_response(StatusCode::OK, &value, head)
}

async fn downloads<B: DownloadBackend>(debrief: &Debrief<B>, head: bool) -> Response {
    let items = debrief.downloads().await;
    let cache_bytes: u64 = items.iter().map(|item| item.bytes).sum();
    let value = serde_json::json!({
        "downloads": items,
        "cacheBytes": cache_bytes,
        "cacheLimitBytes": debrief.config().limits().max_cache().get(),
    });
    json_response(StatusCode::OK, &value, head)
}

async fn sources<B: DownloadBackend>(debrief: &Debrief<B>, head: bool) -> Response {
    let millis = debrief.config().addon_refresh().as_millis() as u64;
    let refresh_seconds = if millis.is_multiple_of(1000) {
        serde_json::json!(millis / 1000)
    } else {
        serde_json::json!(millis as f64 / 1000.0)
    };
    let sources: Vec<Value> = debrief
        .sources()
        .await
        .iter()
        .map(|source| {
            let mut entry = serde_json::Map::new();
            if let Some(id) = &source.id {
                entry.insert("id".into(), Value::String(id.as_str().to_string()));
            }
            entry.insert("name".into(), Value::String(source.name.clone()));
            entry.insert(
                "types".into(),
                Value::Array(
                    source
                        .types
                        .iter()
                        .map(|kind| Value::String(kind.as_str().to_string()))
                        .collect(),
                ),
            );
            Value::Object(entry)
        })
        .collect();
    let value = serde_json::json!({
        "mode": "manual",
        "refreshedAt": null,
        "refreshSeconds": refresh_seconds,
        "sources": sources,
    });
    json_response(StatusCode::OK, &value, head)
}

#[derive(serde::Serialize)]
struct StreamJson {
    name: String,
    description: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitles: Option<Value>,
    #[serde(rename = "behaviorHints")]
    behavior_hints: HintsJson,
}

#[derive(serde::Serialize)]
struct HintsJson {
    #[serde(rename = "notWebReady")]
    not_web_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    #[serde(rename = "videoHash", skip_serializing_if = "Option::is_none")]
    video_hash: Option<String>,
    #[serde(rename = "videoSize", skip_serializing_if = "Option::is_none")]
    video_size: Option<u64>,
    #[serde(rename = "bingeGroup", skip_serializing_if = "Option::is_none")]
    binge_group: Option<String>,
}

fn stream_json<B: DownloadBackend>(
    debrief: &Debrief<B>,
    token: &TokenPath,
    offer: Offer,
) -> StreamJson {
    let filename = offer
        .hints
        .filename
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("video");
    StreamJson {
        name: offer.title,
        description: offer.description,
        url: format!(
            "{}/{}/play/{}/{}",
            debrief.config().base_url().as_str(),
            token.0.as_str(),
            offer.link.encode(debrief.play_key()),
            encode_uri_component(filename)
        ),
        subtitles: offer.subtitles,
        behavior_hints: HintsJson {
            not_web_ready: true,
            filename: offer.hints.filename,
            video_hash: offer.hints.video_hash,
            video_size: offer.hints.video_size,
            binge_group: offer.hints.binge_group,
        },
    }
}

fn streams_value(streams: Vec<StreamJson>) -> Value {
    serde_json::json!({
        "streams": streams,
        "cacheMaxAge": 30,
        "staleRevalidate": 0,
        "staleError": 0,
    })
}

async fn streams<B: DownloadBackend>(
    debrief: &Debrief<B>,
    kind: &str,
    id: &str,
    token: &TokenPath,
    head: bool,
) -> Response {
    let Some(kind) = percent_decode(kind) else {
        return fault_message(StatusCode::BAD_GATEWAY, "URI malformed", head);
    };
    let Some(id) = percent_decode(&id[..id.len() - 5]) else {
        return fault_message(StatusCode::BAD_GATEWAY, "URI malformed", head);
    };
    let Some(content) = ContentPath::parse(&kind, &id) else {
        return json_response(StatusCode::OK, &streams_value(Vec::new()), head);
    };
    match debrief.streams(content.0).await {
        Ok(offers) => {
            let streams = offers
                .into_iter()
                .map(|offer| stream_json(debrief, token, offer))
                .collect();
            json_response(StatusCode::OK, &streams_value(streams), head)
        }
        Err(error) => error_response(error, head),
    }
}

fn asset(name: &str, head: bool) -> Response {
    let (content_type, bytes): (&'static str, &'static [u8]) = match name {
        "logo.png" => ("image/png", include_bytes!("../../assets/logo.png")),
        "icon.svg" => ("image/svg+xml", include_bytes!("../../assets/icon.svg")),
        _ => (
            "text/css; charset=utf-8",
            include_bytes!("../../assets/style.css"),
        ),
    };
    let mut response = bytes_response(StatusCode::OK, content_type, bytes.to_vec(), head);
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    response
}

async fn dashboard<B: DownloadBackend>(
    debrief: &Debrief<B>,
    addon_base: &str,
    error: Option<&str>,
    status: StatusCode,
    head: bool,
) -> Response {
    let items = debrief.downloads().await;
    let sources = debrief.sources().await;
    let cache_bytes: u64 = items.iter().map(|item| item.bytes).sum();
    let html = ui::render_dashboard(
        addon_base,
        &items,
        &sources,
        cache_bytes,
        debrief.config().limits().max_cache().get(),
        error,
    );
    html_response(status, html, head)
}

fn guide(addon_base: &str, head: bool) -> Response {
    html_response(StatusCode::OK, ui::render_guide(addon_base), head)
}

async fn play<B: DownloadBackend>(
    debrief: &Debrief<B>,
    link: &str,
    range: RangeHeader,
    method: Method,
    head: bool,
) -> Response {
    let path = match PlayPath::parse(link, debrief.play_key()) {
        Ok(path) => path,
        Err(LinkError::BadSignature) => {
            return fault(StatusCode::FORBIDDEN, "invalidSource", head);
        }
        Err(LinkError::BadTorrent) => {
            return fault(StatusCode::BAD_REQUEST, "invalidTorrent", head);
        }
        Err(LinkError::Malformed) => {
            return fault(StatusCode::BAD_REQUEST, "invalidSource", head);
        }
    };
    match debrief.open(path.0, range.0.as_deref(), method).await {
        Ok(PlayResponse {
            status,
            headers,
            body,
        }) => {
            let mut response = Response::new(body.into_axum());
            *response.status_mut() = status;
            *response.headers_mut() = headers;
            response
        }
        Err(error) => error_response(error, head),
    }
}

async fn control<B: DownloadBackend>(
    debrief: &Debrief<B>,
    hash: InfoHash,
    action: &str,
    token: &TokenPath,
) -> Response {
    let result = match action {
        "pause" => debrief.pause(hash).await,
        "resume" => debrief.resume(hash).await,
        _ => debrief.evict(hash).await,
    };
    match result {
        Ok(()) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::SEE_OTHER;
            response.headers_mut().insert(
                LOCATION,
                HeaderValue::from_str(&format!("/{}/", token.0.as_str()))
                    .expect("a token is a valid header value"),
            );
            response
        }
        Err(error) => {
            let (status, key) = error_parts(&error);
            let message = ui::error_message(&key);
            dashboard(
                debrief,
                &addon_base(debrief, token),
                Some(message),
                status,
                false,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_responses_disable_caching() {
        let value = serde_json::json!({ "error": "Not found." });
        for response in [
            json_response(StatusCode::OK, &value, false),
            json_response(StatusCode::NOT_FOUND, &value, false),
            fault(StatusCode::METHOD_NOT_ALLOWED, "invalidMethod", false),
            fault_message(StatusCode::BAD_GATEWAY, "URI malformed", false),
        ] {
            assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
            assert_eq!(
                response.headers().get(CONTENT_TYPE).unwrap(),
                "application/json"
            );
        }
        let html = html_response(StatusCode::OK, "<p>x</p>".into(), false);
        assert_eq!(html.headers().get(CACHE_CONTROL).unwrap(), "no-store");
        let asset = asset("style.css", false);
        assert_eq!(
            asset.headers().get(CACHE_CONTROL).unwrap(),
            "private, max-age=3600"
        );
    }

    #[test]
    fn error_status_table() {
        let rows = [
            (ServiceError::NotFound, StatusCode::NOT_FOUND),
            (ServiceError::InvalidSource, StatusCode::FORBIDDEN),
            (ServiceError::InvalidTorrent, StatusCode::BAD_REQUEST),
            (ServiceError::UnsafePath, StatusCode::BAD_REQUEST),
            (ServiceError::MissingVideo, StatusCode::NOT_FOUND),
            (
                ServiceError::InvalidRange { len: 9 },
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (ServiceError::Paused, StatusCode::CONFLICT),
            (ServiceError::Busy, StatusCode::CONFLICT),
            (ServiceError::EvictBusy, StatusCode::CONFLICT),
            (ServiceError::Stopped, StatusCode::CONFLICT),
            (ServiceError::MetadataTimeout, StatusCode::GATEWAY_TIMEOUT),
            (ServiceError::CacheFull, StatusCode::INSUFFICIENT_STORAGE),
            (ServiceError::NoDisk, StatusCode::INSUFFICIENT_STORAGE),
            (ServiceError::ForeignTorrent, StatusCode::BAD_GATEWAY),
            (
                ServiceError::Backend("backend down".into()),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ServiceError::Addon("addon down".into()),
                StatusCode::BAD_GATEWAY,
            ),
        ];
        for (error, status) in rows {
            assert_eq!(error_parts(&error).0, status, "{error}");
        }
        assert_eq!(error_parts(&ServiceError::Backend("boom".into())).1, "boom");
        assert_eq!(error_parts(&ServiceError::NotFound).1, "notFound");
    }

    #[tokio::test]
    async fn invalid_range_response_carries_length() {
        let response = error_response(ServiceError::InvalidRange { len: 1234 }, false);
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            response.headers().get(CONTENT_RANGE).unwrap(),
            "bytes */1234"
        );
        assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "error": "Invalid byte range." }));
    }

    #[test]
    fn request_target_matches_node_url_normalisation() {
        let base = "http://127.0.0.1:7810";
        let rows = [
            ("/token/manifest.json", "/token/manifest.json"),
            ("/token/./manifest.json", "/token/manifest.json"),
            ("/token/x/../manifest.json", "/token/manifest.json"),
            ("/token/%2e/manifest.json", "/token/manifest.json"),
            ("/token/%2e%2e/manifest.json", "/manifest.json"),
            ("/token\\x\\manifest.json", "/token/x/manifest.json"),
            ("/token//manifest.json", "/token//manifest.json"),
            ("/token/manifest.json?x=1", "/token/manifest.json"),
        ];
        for (target, expected) in rows {
            assert_eq!(
                normalize_target(base, target).unwrap().path(),
                expected,
                "{target}"
            );
        }
        let authority = normalize_target(base, "//example.com/token/manifest.json").unwrap();
        assert_eq!(authority.host_str(), Some("example.com"));
        assert_eq!(authority.path(), "/token/manifest.json");
        assert!(normalize_target(base, "//[").is_err());
    }

    #[test]
    fn stream_percent_decoding_table() {
        let rows = [
            ("movie", Some("movie")),
            ("mo%76ie", Some("movie")),
            ("a+b", Some("a+b")),
            ("%2e", Some(".")),
            ("%00", Some("\0")),
            ("%zz", None),
            ("%7", None),
            ("%ff", None),
            ("%e0%a4", None),
        ];
        for (raw, expected) in rows {
            assert_eq!(percent_decode(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn origin_headers_join_table() {
        let base = "http://127.0.0.1:7810";
        let case = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(ORIGIN, HeaderValue::from_str(value).unwrap());
            }
            origin_allowed(&headers, base)
        };
        assert!(case(&[]));
        assert!(case(&[""]));
        assert!(case(&["http://127.0.0.1:7810"]));
        assert!(!case(&["http://evil.example"]));
        assert!(!case(&["http://127.0.0.1:7810", "http://evil.example"]));
        assert!(!case(&["http://127.0.0.1:7810", "http://127.0.0.1:7810"]));
        assert!(!case(&["", ""]));
    }

    #[test]
    fn torrent_path_requires_lowercase_hex() {
        assert!(TorrentPath::parse("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(matches!(
            TorrentPath::parse("0123456789ABCDEF0123456789abcdef01234567"),
            Err(ServiceError::InvalidTorrent)
        ));
        assert!(matches!(
            TorrentPath::parse("0123456789abcdef0123456789abcdef0123456"),
            Err(ServiceError::InvalidTorrent)
        ));
        assert!(matches!(
            TorrentPath::parse("zz23456789abcdef0123456789abcdef01234567"),
            Err(ServiceError::InvalidTorrent)
        ));
    }

    #[test]
    fn range_header_joins_duplicate_values() {
        let mut headers = HeaderMap::new();
        assert_eq!(RangeHeader::from_headers(&headers).0, None);
        headers.append(RANGE, HeaderValue::from_static("bytes=0-1"));
        assert_eq!(
            RangeHeader::from_headers(&headers).0.as_deref(),
            Some("bytes=0-1")
        );
        headers.append(RANGE, HeaderValue::from_static("bytes=2-3"));
        assert_eq!(
            RangeHeader::from_headers(&headers).0.as_deref(),
            Some("bytes=0-1, bytes=2-3")
        );
    }
}
