//! Sending files from the PC to the phone.
//!
//! Browsers can only save files that they download themselves, so these go
//! over plain links instead of the WebSocket. The random key in a link is what
//! gives access, and only the paired phone is told about it.

use std::{path::Path, sync::Arc};

use axum::{
    body::{Body, HttpBody as _},
    extract::{Path as UrlPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::TryStreamExt as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use tower::ServiceExt as _;
use tower_http::services::ServeFile;

use crate::hub::{Hub, ShareState, TransferId};

const CHUNK_BYTES: usize = 256 * 1024;
/// What RFC 8187 lets through unescaped, or the part of it worth having.
const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_');

/// Pictures that a phone can show. Nothing that can hold a script belongs here.
pub(crate) fn image_type(name: &Path) -> Option<&'static str> {
    let extension = name.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        _ => return None,
    })
}

/// Makes the browser save the file.
pub(crate) async fn save(
    State(hub): State<Arc<Hub>>,
    UrlPath((key, _)): UrlPath<(String, String)>,
    request: Request,
) -> Response {
    let Some((id, path)) = hub.shared_file(&key) else {
        return gone();
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = utf8_percent_encode(&name, ESCAPED);
    let disposition = format!("attachment; filename*=UTF-8''{name}");
    serve(
        hub,
        id,
        &path,
        "application/octet-stream",
        &disposition,
        request,
    )
    .await
}

/// Makes the browser show a picture, from where it can be added to Photos.
pub(crate) async fn view(
    State(hub): State<Arc<Hub>>,
    UrlPath((key, _)): UrlPath<(String, String)>,
    request: Request,
) -> Response {
    let shared = hub.shared_file(&key);
    let Some((id, path)) = shared else {
        return gone();
    };
    match image_type(&path) {
        Some(content_type) => serve(hub, id, &path, content_type, "inline", request).await,
        None => gone(),
    }
}

fn gone() -> Response {
    let message = "This file is no longer available. Go back and ask for it again on the PC.";
    (StatusCode::NOT_FOUND, message).into_response()
}

async fn serve(
    hub: Arc<Hub>,
    id: TransferId,
    path: &Path,
    content_type: &'static str,
    disposition: &str,
    request: Request,
) -> Response {
    let wants_body = request.method() == Method::GET;
    // Also answers range requests, with which phones resume downloads.
    let service = ServeFile::new(path).with_buf_chunk_size(CHUNK_BYTES);
    let Ok(response) = service.oneshot(request).await;
    if response.status() == StatusCode::NOT_FOUND {
        return gone();
    }
    let is_file = response.status().is_success();
    let (mut parts, body) = response.into_parts();
    let headers = &mut parts.headers;
    let fixed = [
        (header::CONTENT_TYPE, content_type),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    for (name, value) in fixed {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if let Ok(value) = HeaderValue::from_str(disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if !wants_body || !is_file {
        return Response::from_parts(parts, Body::new(body));
    }

    let position = range_start(headers);
    let length = body.size_hint().exact().or_else(|| content_length(headers));
    let mut progress = Progress {
        hub,
        id,
        position,
        // A range may stop early, so this is the size of the whole file.
        total: range_total(headers).or(length).unwrap_or(u64::MAX),
    };
    progress.advance(0);
    let stream = Body::new(body)
        .into_data_stream()
        .inspect_ok(move |chunk| progress.advance(chunk.len() as u64));
    Response::from_parts(parts, Body::from_stream(stream))
}

/// Lives as long as the download does.
struct Progress {
    hub: Arc<Hub>,
    id: TransferId,
    position: u64,
    total: u64,
}

impl Progress {
    fn advance(&mut self, bytes: u64) {
        self.position += bytes;
        let state = if self.position >= self.total {
            ShareState::Sent
        } else {
            ShareState::Sending {
                sent: self.position,
            }
        };
        self.hub.set_share_state(self.id, state);
    }
}

/// The phone gave up or lost its connection. It can try again.
impl Drop for Progress {
    fn drop(&mut self) {
        if self.position < self.total {
            self.hub.set_share_state(self.id, ShareState::Waiting);
        }
    }
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get(header::CONTENT_LENGTH)?;
    value.to_str().ok()?.parse().ok()
}

/// Reads `bytes 100-199/1000`.
fn content_range(headers: &HeaderMap) -> Option<(&str, &str)> {
    let value = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    value.strip_prefix("bytes ")?.split_once('/')
}

fn range_start(headers: &HeaderMap) -> u64 {
    content_range(headers)
        .and_then(|(range, _)| range.split_once('-')?.0.parse().ok())
        .unwrap_or(0)
}

fn range_total(headers: &HeaderMap) -> Option<u64> {
    content_range(headers)?.1.parse().ok()
}
