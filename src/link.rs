//! The embedded listener: serves the phone page and talks to it.

use std::{io, net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Bytes,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderName, header},
    response::{IntoResponse, Response},
    routing::get,
};
use tokio::{net::TcpListener, sync::watch, time::Instant};

use crate::{
    download,
    hub::{Hub, Incoming, Phase, Session},
    protocol::{FromPhone, ToPhone},
};

const PREFERRED_PORT: u16 = 8765;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(15);
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
const SWEEP_EVERY: Duration = Duration::from_secs(10);

const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     img-src data:; connect-src 'self' ws:; base-uri 'none'; form-action 'none'; \
     frame-ancestors 'none'";

/// Opens the usual port, or any free one if that is taken.
///
/// # Errors
/// If no port can be opened at all.
pub async fn bind() -> io::Result<TcpListener> {
    match TcpListener::bind((Ipv4Addr::UNSPECIFIED, PREFERRED_PORT)).await {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await,
    }
}

/// Serves phones until the task is dropped.
///
/// # Errors
/// If the listener breaks down.
pub async fn serve(listener: TcpListener, hub: Arc<Hub>) -> io::Result<()> {
    let sweeper = async {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            hub.sweep();
        }
    };
    tokio::select! {
        result = async { axum::serve(listener, router(Arc::clone(&hub))).await } => result,
        () = sweeper => Ok(()),
    }
}

fn router(hub: Arc<Hub>) -> Router {
    const HTML: &str = "text/html; charset=utf-8";
    const JS: &str = "text/javascript; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    Router::new()
        .route(
            "/",
            get(|| async { page(HTML, include_str!("../assets/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async { page(JS, include_str!("../assets/app.js")) }),
        )
        .route(
            "/app.css",
            get(|| async { page(CSS, include_str!("../assets/app.css")) }),
        )
        .route("/link", get(upgrade))
        .route("/get/{key}/{name}", get(download::save))
        .route("/view/{key}/{name}", get(download::view))
        .with_state(hub)
}

fn page(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    let headers: [(HeaderName, &str); 5] = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    (headers, body)
}

async fn upgrade(State(hub): State<Arc<Hub>>, socket: WebSocketUpgrade) -> Response {
    socket
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(|socket| async move {
            if let Err(error) = greet(socket, &hub).await {
                tracing::debug!(%error, "phone disconnected");
            }
        })
}

#[derive(Debug, thiserror::Error)]
enum LinkError {
    #[error(transparent)]
    Socket(#[from] axum::Error),
    #[error("the phone sent something unexpected")]
    Protocol,
    #[error("the phone went quiet")]
    Silent,
}

async fn send(socket: &mut WebSocket, message: &ToPhone<'_>) -> Result<(), LinkError> {
    let text = serde_json::to_string(message).map_err(|_| LinkError::Protocol)?;
    Ok(socket.send(Message::Text(text.into())).await?)
}

/// Recognises the phone, then serves it until it leaves or reconnects.
async fn greet(mut socket: WebSocket, hub: &Arc<Hub>) -> Result<(), LinkError> {
    let hello = tokio::time::timeout(HELLO_TIMEOUT, socket.recv())
        .await
        .map_err(|_| LinkError::Silent)?
        .ok_or(LinkError::Protocol)??;
    let Message::Text(text) = hello else {
        return Err(LinkError::Protocol);
    };
    let Ok(FromPhone::Hello {
        pair,
        session,
        device,
    }) = serde_json::from_str(&text)
    else {
        return Err(LinkError::Protocol);
    };

    let paired = pair.and_then(|code| hub.pair(&code, &device));
    let Some(session) = paired.or_else(|| session.and_then(|key| hub.session(&key))) else {
        return send(&mut socket, &ToPhone::Denied).await;
    };

    let mut replaced = session.take_over();
    tokio::select! {
        result = converse(&mut socket, hub, &session) => result,
        _ = replaced.changed() => Ok(()),
    }
}

/// What this connection knows about the transfer it is busy with.
struct Active {
    phase: watch::Receiver<Phase>,
    /// The file that binary frames belong to.
    current: Option<usize>,
}

async fn converse(
    socket: &mut WebSocket,
    hub: &Arc<Hub>,
    session: &Arc<Session>,
) -> Result<(), LinkError> {
    let mut slot = session.incoming.lock().await;
    let mut active = slot
        .as_ref()
        .and_then(|incoming| hub.watch(incoming.id))
        .map(|phase| Active {
            phase,
            current: None,
        });
    if active.is_none() {
        *slot = None;
    }

    let resume = match (&*slot, &mut active) {
        (Some(incoming), Some(active)) => {
            let accepted = *active.phase.borrow_and_update() == Phase::Receiving;
            Some(incoming.resume(accepted))
        }
        _ => None,
    };
    let welcome = ToPhone::Welcome {
        session: session.key().as_str(),
        pc: hub.pc_name(),
        resume,
    };
    send(socket, &welcome).await?;

    // Marked as changed, so that the first list goes out right away.
    let mut shares = session.shares_changed.subscribe();
    shares.mark_changed();

    let mut ping = tokio::time::interval(PING_EVERY);
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            message = socket.recv() => {
                let Some(message) = message else { return Ok(()) };
                last_heard = Instant::now();
                match message? {
                    Message::Text(text) => {
                        let message = serde_json::from_str(&text).map_err(|_| LinkError::Protocol)?;
                        handle(socket, hub, session, message, &mut slot, &mut active).await?;
                    }
                    Message::Binary(bytes) => {
                        if let (Some(incoming), Some(active)) = (&mut *slot, &active) {
                            receive(socket, hub, incoming, active, bytes).await?;
                        }
                    }
                    Message::Close(_) => return Ok(()),
                    Message::Ping(_) | Message::Pong(_) => {}
                }
            }
            Ok(()) = shares.changed() => {
                let files = hub.shared_with(session);
                send(socket, &ToPhone::Shared { files }).await?;
            }
            phase = next_phase(&mut active) => {
                report(socket, &phase).await?;
                if phase.is_over() {
                    active = None;
                    *slot = None;
                }
            }
            _ = ping.tick() => {
                if last_heard.elapsed() > SILENCE_LIMIT {
                    return Err(LinkError::Silent);
                }
                socket.send(Message::Ping(Bytes::new())).await?;
            }
        }
    }
}

/// Waits for the transfer to move on, whether the PC, the phone or a timeout
/// caused it. Never returns when there is no transfer.
async fn next_phase(active: &mut Option<Active>) -> Phase {
    if let Some(active) = active {
        if active.phase.changed().await.is_ok() {
            return active.phase.borrow_and_update().clone();
        }
        // The window cleared it from the list.
        return Phase::Cancelled;
    }
    std::future::pending().await
}

async fn report(socket: &mut WebSocket, phase: &Phase) -> Result<(), LinkError> {
    let message = match phase {
        Phase::Pending => ToPhone::Waiting,
        Phase::Receiving => ToPhone::Accepted,
        Phase::Completed => ToPhone::Completed,
        Phase::Rejected => ToPhone::Rejected,
        Phase::Cancelled => ToPhone::Cancelled,
        Phase::Failed(reason) => ToPhone::Failed { reason },
    };
    send(socket, &message).await
}

async fn handle(
    socket: &mut WebSocket,
    hub: &Arc<Hub>,
    session: &Arc<Session>,
    message: FromPhone,
    slot: &mut Option<Incoming>,
    active: &mut Option<Active>,
) -> Result<(), LinkError> {
    match message {
        FromPhone::Hello { .. } => return Err(LinkError::Protocol),
        // The page offers one transfer at a time.
        FromPhone::Offer { .. } if active.is_some() => return Err(LinkError::Protocol),
        FromPhone::Offer { files } => match hub.offer(session, &files) {
            Ok((incoming, phase)) => {
                *slot = Some(incoming);
                *active = Some(Active {
                    phase,
                    current: None,
                });
                send(socket, &ToPhone::Waiting).await?;
            }
            Err(error) => {
                let reason = &error.to_string();
                send(socket, &ToPhone::Failed { reason }).await?;
            }
        },
        FromPhone::File { index } => {
            if let (Some(incoming), Some(active)) = (slot, active) {
                if index >= incoming.files.len() {
                    return Err(LinkError::Protocol);
                }
                active.current = Some(index);
                // Saves an empty file, for which no binary frame will come.
                receive(socket, hub, incoming, active, Bytes::new()).await?;
            }
        }
        FromPhone::Cancel => {
            if let Some(incoming) = slot {
                hub.cancel(incoming.id);
            }
        }
    }
    Ok(())
}

async fn receive(
    socket: &mut WebSocket,
    hub: &Arc<Hub>,
    incoming: &mut Incoming,
    active: &Active,
    bytes: Bytes,
) -> Result<(), LinkError> {
    // Frames can still be on their way after a transfer was stopped.
    if *active.phase.borrow() != Phase::Receiving {
        return Ok(());
    }
    let index = active.current.ok_or(LinkError::Protocol)?;
    let file = &mut incoming.files[index];
    if file.is_saved() {
        return Ok(());
    }
    match file.accept(&incoming.folder, &bytes).await {
        Ok(received) => {
            hub.add_received(incoming.id, bytes.len() as u64);
            send(socket, &ToPhone::Progress { index, received }).await?;
            if incoming.files[index].is_saved() {
                send(socket, &ToPhone::Saved { index }).await?;
            }
            if incoming.all_saved() {
                hub.complete(incoming.id);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "could not save a file");
            let reason = match error.kind() {
                io::ErrorKind::StorageFull => "the PC's disk is full".to_owned(),
                io::ErrorKind::PermissionDenied => {
                    "the PC cannot write to its receive folder".to_owned()
                }
                _ => format!("the PC could not save the file ({error})"),
            };
            hub.fail(incoming.id, reason);
        }
    }
    Ok(())
}
