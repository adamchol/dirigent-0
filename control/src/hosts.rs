//! Live worker connections. Identity and drain policy are in Postgres; a connection is
//! replaceable and never owns its players' leases.
use dirigent_protocol::control::pb;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};
use tonic::Status;
use uuid::Uuid;

#[derive(Default)]
pub struct Hosts {
    live: Mutex<HashMap<Uuid, Arc<Host>>>,
    /// Serialize selection through reservation, never through an RPC to a machine.
    pub admission: tokio::sync::Mutex<()>,
}

pub struct Host {
    pub id: Uuid,
    pub hello: pb::Hello,
    workspaces: Mutex<HashSet<String>>,
    tx: mpsc::Sender<Result<pb::ToHost, Status>>,
    starting: Mutex<HashMap<String, oneshot::Sender<Result<(), String>>>>,
    pub close: watch::Sender<bool>,
}

impl Hosts {
    pub fn connect(
        &self,
        id: Uuid,
        mut hello: pb::Hello,
        tx: mpsc::Sender<Result<pb::ToHost, Status>>,
    ) -> Arc<Host> {
        let host = Arc::new(Host {
            id,
            workspaces: Mutex::new(hello.sessions.drain(..).collect()),
            hello,
            tx,
            starting: Default::default(),
            close: watch::channel(false).0,
        });
        if let Some(old) = self.live.lock().unwrap().insert(id, host.clone()) {
            old.end();
        }
        host
    }

    pub fn disconnect(&self, host: &Arc<Host>) {
        let mut live = self.live.lock().unwrap();
        if live.get(&host.id).is_some_and(|h| Arc::ptr_eq(h, host)) {
            live.remove(&host.id);
        }
        host.end();
    }

    pub fn get(&self, id: Uuid) -> Option<Arc<Host>> {
        self.live.lock().unwrap().get(&id).cloned()
    }

    pub async fn forget(&self, session: Uuid) {
        let hosts: Vec<_> = self.live.lock().unwrap().values().cloned().collect();
        for host in hosts {
            if host.has_workspace(session) {
                let _ = host.forget(session).await;
            }
        }
    }
}

impl Host {
    fn end(&self) {
        self.close.send_replace(true);
        self.starting.lock().unwrap().clear();
    }

    pub fn answered(&self, player: &str, outcome: Result<(), String>) {
        if let Some(waiting) = self.starting.lock().unwrap().remove(player) {
            let _ = waiting.send(outcome);
        }
    }

    fn send(&self, msg: pb::to_host::Msg) -> anyhow::Result<()> {
        anyhow::ensure!(!*self.close.borrow(), "worker disconnected");
        self.tx
            .try_send(Ok(pb::ToHost { msg: Some(msg) }))
            .map_err(|_| anyhow::anyhow!("worker unavailable"))
    }

    pub fn cancel_start(&self, session: Uuid, player: String) {
        let _ = self.send(pb::to_host::Msg::CancelStart(pb::CancelStart {
            session: session.to_string(),
            player,
        }));
    }

    pub fn has_workspace(&self, id: Uuid) -> bool {
        self.workspaces.lock().unwrap().contains(&id.to_string())
    }

    pub async fn start(&self, start: pb::Start) -> anyhow::Result<()> {
        let session = start.session.clone();
        let player = start.player.clone();
        let (tx, rx) = oneshot::channel();
        self.starting.lock().unwrap().insert(player.clone(), tx);
        let result = async {
            self.send(pb::to_host::Msg::Start(start))?;
            match tokio::time::timeout(Duration::from_secs(30), rx).await {
                Ok(Ok(Ok(()))) => {
                    self.workspaces.lock().unwrap().insert(session);
                    Ok(())
                }
                Ok(Ok(Err(e))) => anyhow::bail!("{}: {e}", self.hello.name),
                Ok(Err(_)) => anyhow::bail!("worker disconnected"),
                Err(_) => anyhow::bail!("worker didn't respond in time"),
            }
        }
        .await;
        self.starting.lock().unwrap().remove(&player);
        result
    }

    pub async fn forget(&self, session: Uuid) -> anyhow::Result<()> {
        self.workspaces.lock().unwrap().remove(&session.to_string());
        let msg = pb::to_host::Msg::Forget(pb::Forget {
            session: session.to_string(),
        });
        tokio::time::timeout(
            Duration::from_secs(2),
            self.tx.send(Ok(pb::ToHost { msg: Some(msg) })),
        )
        .await?
        .map_err(|_| anyhow::anyhow!("worker disconnected"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn replacing_a_connection_fails_pending_starts_but_not_its_successor() {
        let hosts = Hosts::default();
        let (tx, mut rx) = mpsc::channel(4);
        let id = Uuid::new_v4();
        let first = hosts.connect(id, pb::Hello::default(), tx.clone());
        let old = first.clone();
        let pending = tokio::spawn(async move { old.start(pb::Start::default()).await });
        rx.recv().await.unwrap().unwrap();
        let next = hosts.connect(id, pb::Hello::default(), tx);
        hosts.disconnect(&first);
        assert!(pending.await.unwrap().is_err());
        assert!(Arc::ptr_eq(&hosts.get(id).unwrap(), &next));
        let (answer, _) = tokio::join!(next.start(pb::Start::default()), async {
            rx.recv().await.unwrap().unwrap();
            next.answered("", Err("full".into()));
        });
        assert!(answer.unwrap_err().to_string().contains("full"));
    }
}
