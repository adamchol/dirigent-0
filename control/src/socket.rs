//! Binary control streams. Only an explicit Finish releases a lease. An EOF,
//! malformed message, stalled relay or dropped channel leaves it in grace.
use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use dirigent_protocol::control::{
    pb::{control_frame::Body, ControlFrame},
    FRAME_LIMIT, HEARTBEAT, LINK_TIMEOUT,
};
use prost::Message as _;
use tokio::time::{self, Instant};
use tokio_stream::StreamExt;

pub(super) enum Incoming<T> {
    Grpc(Box<Streaming<T>>),
    Web(mpsc::Receiver<Option<T>>),
}

impl<T> Incoming<T> {
    pub async fn message(&mut self) -> Result<Option<T>, Status> {
        match self {
            Self::Grpc(stream) => stream.message().await,
            Self::Web(stream) => stream
                .recv()
                .await
                .ok_or_else(|| Status::unavailable("control socket closed")),
        }
    }
}

pub(super) async fn upgrade(
    State(control): State<&'static Control>,
    ws: WebSocketUpgrade,
) -> impl axum::response::IntoResponse {
    ws.max_message_size(FRAME_LIMIT)
        .max_frame_size(FRAME_LIMIT)
        .on_upgrade(move |mut ws| async move {
            if let Err(status) = open(control, &mut ws).await {
                let _ = send(&mut ws, Body::Status(status.code() as i32)).await;
            }
            let _ = time::timeout(HEARTBEAT, ws.send(Message::Close(None))).await;
        })
}

async fn send(ws: &mut WebSocket, body: Body) -> Result<(), Status> {
    let bytes = ControlFrame::packet(body);
    if bytes.len() > FRAME_LIMIT {
        return Err(Status::resource_exhausted("frame too large"));
    }
    time::timeout(HEARTBEAT, ws.send(Message::Binary(bytes.into())))
        .await
        .map_err(|_| Status::deadline_exceeded("socket write timed out"))?
        .map_err(|_| Status::unavailable("socket closed"))
}

async fn read(ws: &mut WebSocket) -> Result<ControlFrame, Status> {
    loop {
        match ws.recv().await {
            Some(Ok(Message::Binary(bytes))) => {
                return ControlFrame::decode(bytes)
                    .map_err(|_| Status::invalid_argument("invalid frame"))
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Text(_))) => {
                return Err(Status::invalid_argument("expected binary frame"))
            }
            _ => return Err(Status::unavailable("socket closed")),
        }
    }
}

async fn open(control: &'static Control, ws: &mut WebSocket) -> Result<(), Status> {
    let first = time::timeout(ASK_TIMEOUT, read(ws))
        .await
        .map_err(|_| Status::deadline_exceeded("no greeting"))??;
    let Some(Body::Data(bytes)) = first.body else {
        return Err(Status::invalid_argument("missing greeting"));
    };
    if let Some(token) = first.worker_token {
        let (tx, rx) = mpsc::channel(16);
        let hello =
            pb::FromHost::decode(&*bytes).map_err(|_| Status::invalid_argument("invalid Hello"))?;
        tx.send(Some(hello)).await.expect("receiver is here");
        let out = worker_stream(control, token, Incoming::Web(rx)).await?;
        relay(ws, tx, out).await
    } else {
        let (tx, rx) = mpsc::channel(4);
        let acquire = pb::FromPlayer::decode(&*bytes)
            .map_err(|_| Status::invalid_argument("invalid Acquire"))?;
        tx.send(Some(acquire)).await.expect("receiver is here");
        let out = lease_stream(control, Incoming::Web(rx)).await?;
        relay(ws, tx, out).await
    }
}

async fn relay<I: prost::Message + Default, O: prost::Message>(
    ws: &mut WebSocket,
    tx: mpsc::Sender<Option<I>>,
    mut out: ReceiverStream<Result<O, Status>>,
) -> Result<(), Status> {
    send(ws, Body::Ready(true)).await?;
    let mut heartbeat = time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut deadline = Instant::now() + LINK_TIMEOUT;
    let mut finished = false;
    loop {
        tokio::select! {
            _ = time::sleep_until(deadline) => return Err(Status::deadline_exceeded("control heartbeat missed")),
            _ = heartbeat.tick() => send(ws, Body::Ping(true)).await?,
            message = out.next() => match message {
                Some(Ok(m)) => send(ws, Body::Data(m.encode_to_vec())).await?,
                Some(Err(e)) => return Err(e),
                None => return send(ws, Body::Finish(true)).await,
            },
            frame = read(ws) => {
                let frame = frame?;
                if frame.worker_token.is_some() {
                    return Err(Status::invalid_argument("unexpected credential"));
                }
                let message = match frame.body {
                    Some(Body::Pong(true)) => {
                        deadline = Instant::now() + LINK_TIMEOUT;
                        continue;
                    }
                    Some(Body::Data(bytes)) if !finished => Some(I::decode(&*bytes)
                        .map_err(|_| Status::invalid_argument("invalid protobuf"))?),
                    Some(Body::Finish(true)) if !finished => {
                        finished = true;
                        None
                    }
                    _ => return Err(Status::invalid_argument("unexpected control frame")),
                };
                tx.try_send(message).map_err(|_| Status::resource_exhausted("control receiver unavailable"))?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn socket_loss_is_not_a_release() {
        let (tx, rx) = mpsc::channel(1);
        let mut interrupted = Incoming::<pb::FromPlayer>::Web(rx);
        drop(tx);
        assert_eq!(
            interrupted.message().await.unwrap_err().code(),
            tonic::Code::Unavailable
        );
        let (tx, rx) = mpsc::channel(1);
        let mut released = Incoming::<pb::FromPlayer>::Web(rx);
        tx.send(None).await.unwrap();
        assert_eq!(released.message().await.unwrap(), None);
    }
}
