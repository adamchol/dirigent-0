//! The external control transport. One in-flight stream per socket. Do not equate
//! dropping the client (e.g. on cancellation) with releasing a player's lease.
use anyhow::Context;
use dirigent_protocol::control::{
    pb::{control_frame::Body, ControlFrame},
    FRAME_LIMIT, HEARTBEAT, LINK_TIMEOUT,
};
use futures::{SinkExt, StreamExt};
use prost::Message as Proto;
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{self, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Error, Message},
    MaybeTlsStream, WebSocketStream,
};
use tonic::{Code, Status, Streaming};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub enum Inbound<T> {
    Grpc(Box<Streaming<T>>),
    Web {
        rx: mpsc::Receiver<Result<Option<T>, Status>>,
        finish: Option<oneshot::Sender<()>>,
    },
}

impl<T> Inbound<T> {
    pub async fn message(&mut self) -> Result<Option<T>, Status> {
        match self {
            Self::Grpc(stream) => stream.message().await,
            Self::Web { rx, .. } => rx.recv().await.unwrap_or_else(|| Err(disconnected())),
        }
    }

    /// Mark an intentional half-close before dropping the outbound sender.
    pub fn finish(&mut self) {
        if let Self::Web { finish, .. } = self {
            if let Some(tx) = finish.take() {
                let _ = tx.send(());
            }
        }
    }
}

fn disconnected() -> Status {
    Status::unavailable("control WebSocket disconnected")
}

pub fn is_web(endpoint: &str) -> bool {
    endpoint.starts_with("ws://") || endpoint.starts_with("wss://")
}

fn handshake(e: Error) -> anyhow::Error {
    match e {
        Error::Http(response)=>anyhow::anyhow!("WebSocket upgrade returned HTTP {}; check that the web and control versions support /connect and the proxy forwards WebSocket upgrades",response.status()),
        Error::Tls(e)=>anyhow::anyhow!("WebSocket TLS negotiation failed: {e}"),
        other=>anyhow::Error::new(other).context("opening control WebSocket"),
    }
}

async fn read(ws: &mut Socket) -> Result<Body, Status> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                return ControlFrame::decode(bytes)
                    .ok()
                    .and_then(|frame| frame.body)
                    .ok_or_else(|| Status::internal("invalid control frame"))
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return Err(disconnected()),
        }
    }
}

fn refusal(code: i32) -> Status {
    let code = Code::from_i32(code);
    let reason = match code {
        Code::Unauthenticated => "worker credential expired or revoked",
        Code::PermissionDenied => "control denied this worker or lease",
        Code::Aborted => "lease lost",
        Code::InvalidArgument => "control rejected the opening message",
        _ => "control refused the stream",
    };
    Status::new(code, reason)
}

async fn write(ws: &mut Socket, bytes: Vec<u8>) -> Result<(), Status> {
    if bytes.len() > FRAME_LIMIT {
        return Err(Status::resource_exhausted("control frame too large"));
    }
    time::timeout(HEARTBEAT, ws.send(Message::Binary(bytes.into())))
        .await
        .map_err(|_| Status::deadline_exceeded("control socket write timed out"))?
        .map_err(|_| disconnected())
}

pub async fn open<I: Proto + 'static, O: Proto + Default + 'static>(
    url: &str,
    worker_token: Option<String>,
    mut outbound: mpsc::Receiver<I>,
) -> anyhow::Result<Inbound<O>> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(FRAME_LIMIT))
        .max_frame_size(Some(FRAME_LIMIT));
    let (mut ws, _) = time::timeout(
        LINK_TIMEOUT,
        connect_async_with_config(url, Some(config), true),
    )
    .await
    .context("WebSocket upgrade timed out")?
    .map_err(handshake)?;
    let greeting = outbound.recv().await.context("missing control greeting")?;
    write(
        &mut ws,
        ControlFrame {
            worker_token,
            body: Some(Body::Data(greeting.encode_to_vec())),
        }
        .encode_to_vec(),
    )
    .await?;
    match time::timeout(LINK_TIMEOUT, read(&mut ws))
        .await
        .context("control did not acknowledge the WebSocket")??
    {
        Body::Ready(true) => {}
        Body::Status(code) => return Err(refusal(code).into()),
        _ => anyhow::bail!("unexpected control response to greeting"),
    }
    let (tx, rx) = mpsc::channel(16);
    let (finish, mut intent) = oneshot::channel();
    tokio::spawn(async move {
        let mut deadline = Instant::now() + LINK_TIMEOUT;
        let mut finished = false;
        let result = async {
            loop {
                tokio::select! {
                    _ = tx.closed() => return Ok(()),
                    _ = time::sleep_until(deadline) => return Err(Status::deadline_exceeded("control heartbeat missed")),
                    next = outbound.recv(), if !finished => {
                        let body = match next {
                            Some(m) => Body::Data(m.encode_to_vec()),
                            None if intent.try_recv().is_ok() => {
                                finished = true;
                                Body::Finish(true)
                            }
                            None => return Ok(()),
                        };
                        write(&mut ws, ControlFrame::packet(body)).await?;
                    }
                    frame = read(&mut ws) => match frame? {
                        Body::Ping(true) => {
                            deadline = Instant::now() + LINK_TIMEOUT;
                            write(&mut ws, ControlFrame::packet(Body::Pong(true))).await?;
                        }
                        Body::Data(bytes) => {
                            let message = O::decode(&*bytes)
                                .map_err(|_| Status::internal("invalid protobuf from control"))?;
                            tx.try_send(Ok(Some(message)))
                                .map_err(|_| Status::resource_exhausted("control receiver unavailable"))?;
                        }
                        Body::Finish(true) => return Ok(()),
                        Body::Status(code) => return Err(refusal(code)),
                        _ => return Err(Status::internal("unexpected control frame")),
                    }
                }
            }
        }.await;
        let _ = tx.try_send(result.map(|()| None));
        let _ = time::timeout(HEARTBEAT, ws.close(None)).await;
    });
    Ok(Inbound::Web {
        rx,
        finish: Some(finish),
    })
}
