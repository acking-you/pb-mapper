//! The raw forms of send_file and receive_file. The local caller owns
//! the path. HTTP and the device pull blocks on demand, with no whole
//! file buffer, detached copy task or action receipt per block.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::stream::try_unfold;
use http_body_util::StreamBody;
use hyper::body::Frame;
use pb_mapper_computer_mcp::{Caller, exchange_failure, send_stream};
use std::io;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::io::StreamReader;

const EXCHANGE: &str = "pb-mapper-exchange-session";
const ACTION: &str = "pb-mapper-action-id";

struct Transfer {
    shared: Arc<Shared>,
    token: Arc<str>,
    id: String,
    caller: Caller,
    _turn: OwnedSemaphorePermit,
}

impl Transfer {
    fn active(&self) -> bool {
        self.shared.holds(&self.token)
            && self.shared.caller(Api::Rest, &self.id) == Some(self.caller)
    }
}

fn header<'a>(request: &'a Request<Incoming>, key: &str) -> Result<Option<&'a str>, Failure> {
    let mut all = request.headers().get_all(key).iter();
    match (all.next(), all.next()) {
        (None, _) => Ok(None),
        (Some(value), None) if let Ok(text) = value.to_str() => Ok(Some(text)),
        _ => Err(Failure::invalid(format!("invalid {key} header"))),
    }
}

pub(super) async fn transfer(
    shared: &Arc<Shared>,
    token: Arc<str>,
    request: Request<Incoming>,
    computer: &str,
    item: &str,
) -> Response<Body> {
    let Ok(turn) = Arc::clone(&shared.calls).acquire_owned().await else {
        return refusal(StatusCode::SERVICE_UNAVAILABLE, "busy", "gateway stopped");
    };
    if !shared.holds(&token) {
        return unauthorized();
    }
    let id = match header(&request, SESSION) {
        Err(_) => return no_session(),
        Ok(Some(id)) => id.to_owned(),
        Ok(None) => match shared.open_session(Api::Rest) {
            Ok(id) => id,
            Err(_) => {
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "busy",
                    "could not open a session",
                );
            }
        },
    };
    let Some(caller) = shared.caller(Api::Rest, &id) else {
        return no_session();
    };
    let transfer = Transfer {
        shared: Arc::clone(shared),
        token,
        id: id.clone(),
        caller,
        _turn: turn,
    };
    let result = handle(transfer, request, computer, item).await;
    session_response(&id, result.unwrap_or_else(|e| failed(&e)))
}

async fn handle(
    transfer: Transfer,
    request: Request<Incoming>,
    computer: &str,
    item: &str,
) -> Result<Response<Body>, Failure> {
    let driver = transfer
        .shared
        .fleet
        .driver(computer)?
        .for_caller(transfer.caller);
    let session = header(&request, EXCHANGE)?.map(str::to_owned);
    if request.method() == Method::PUT {
        // A streaming HTTP client may switch to chunked transfer even
        // when it knows the file size. Either way the quota is fixed
        // before reserving an action or consuming any bytes.
        let length = header(&request, CONTENT_LENGTH.as_str())?;
        let declared = header(&request, "pb-mapper-file-size")?;
        if let (Some(length), Some(declared)) = (length, declared)
            && length != declared
        {
            return Err(Failure::invalid("conflicting file sizes"));
        }
        let size = length
            .or(declared)
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| Failure::invalid("supply Content-Length or Pb-Mapper-File-Size"))?;
        if size > pb_mapper_exchange::MAX_TOTAL {
            return Ok(refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request",
                "file exceeds the exchange quota",
            ));
        }
        let action = header(&request, ACTION)?.map(str::to_owned);
        let frames = try_unfold(request.into_body(), |mut body| {
            let transfer = &transfer;
            async move {
                let next = tokio::time::timeout(BODY_WAIT, body.frame())
                    .await
                    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
                if !transfer.active() {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                match next {
                    Some(frame) => {
                        let data = frame
                            .map_err(io::Error::other)?
                            .into_data()
                            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
                        Ok(Some((data, body)))
                    }
                    None => Ok(None),
                }
            }
        });
        tokio::pin!(frames);
        let reader = StreamReader::new(frames);
        return Ok(tool_response(
            send_stream(
                &driver,
                action.as_deref(),
                session.as_deref(),
                reader,
                item,
                size,
            )
            .await,
        ));
    }
    let endpoint = driver.exchange()?;
    let endpoint = match session {
        None => endpoint,
        Some(id) => endpoint.in_session(&id).map_err(exchange_failure)?,
    };
    let event = driver.record_tool("receive_file");
    let mut download = match endpoint.download(item).await {
        Ok(download) => download,
        Err(error) => {
            let failure = exchange_failure(error);
            event.finish(Some(failure.kind), None);
            return Err(failure);
        }
    };
    let size = download.file().size;
    let metadata = serde_json::to_vec(download.file())
        .map_err(|_| Failure::failed("invalid file metadata"))?;
    let metadata = HeaderValue::from_str(&STANDARD.encode(metadata))
        .map_err(|_| Failure::failed("invalid file metadata"))?;
    let sha = HeaderValue::from_str(&download.file().sha256)
        .map_err(|_| Failure::failed("invalid file digest"))?;
    let mut first = download.next_chunk().await.map_err(exchange_failure)?;
    let body = if size == 0 {
        event.finish(None, None);
        Body::Left(Full::new(Bytes::new()))
    } else {
        let stream = try_unfold(Some((download, event, transfer)), move |state| {
            let data = first.take();
            async move {
                let Some((mut source, event, transfer)) = state else {
                    return Ok(None);
                };
                let next = match data {
                    Some(block) => block,
                    None => match source.next_chunk().await {
                        Ok(Some(block)) => block,
                        Ok(None) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                        Err(error) => {
                            event.finish(Some(exchange_failure(error).kind), None);
                            return Err(io::Error::other("file transfer interrupted"));
                        }
                    },
                };
                if !transfer.active() {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                let state = if source.complete() {
                    event.finish(None, None);
                    None
                } else {
                    Some((source, event, transfer))
                };
                Ok(Some((Frame::data(next), state)))
            }
        });
        Body::Right(StreamBody::new(stream).boxed_unsync())
    };
    let mut reply = Response::new(body);
    let headers = reply.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "content-disposition",
        HeaderValue::from_static("attachment"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("pb-mapper-sha256", sha);
    headers.insert("pb-mapper-file", metadata);
    Ok(reply)
}
