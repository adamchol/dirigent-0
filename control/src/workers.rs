//! A worker authenticates only to Players.Host. A signed-in user can approve a proof
//! but cannot use it to claim the machine: only the original random secret does that.
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
fn admin(caller: &str) -> bool {
    std::env::var("DIRIGENT_WORKER_ADMINS")
        .unwrap_or_default()
        .split(',')
        .any(|s| s.trim() == caller)
}
fn db_error(e: impl Into<anyhow::Error>) -> Failed {
    failed("managing workers", e.into())
}

#[derive(Deserialize)]
pub struct Grant {
    proof: Option<String>,
    #[serde(default)]
    shared: bool,
}

pub async fn grant(
    State(c): State<&'static Control>,
    Caller(owner): Caller,
    Json(body): Json<Grant>,
) -> Result<Json<Value>, Failed> {
    // A pairing code asks for personal access. Sharing requires the explicitly
    // provisioned grant file, not just possession of a displayed code.
    if body.shared && body.proof.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "use an enrollment file for shared workers".into(),
        ));
    }
    if body.shared && !admin(&owner) {
        return Err((
            StatusCode::FORBIDDEN,
            "only a worker administrator can enroll shared machines".into(),
        ));
    }
    let ticket = body.proof.is_none().then(secret);
    let proof = body
        .proof
        .unwrap_or_else(|| digest(ticket.as_ref().unwrap()));
    if proof.len() != 64 || !proof.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err((StatusCode::BAD_REQUEST, "invalid pairing code".into()));
    }
    let db = c.store.db().await.map_err(db_error)?;
    db.execute(
        "DELETE FROM dirigent.worker_grants WHERE expires <= now()",
        &[],
    )
    .await
    .map_err(db_error)?;
    let n = db
        .execute(
            "INSERT INTO dirigent.worker_grants (proof, owner, shared, expires) \
         VALUES ($1, $2, $3, now() + interval '10 minutes') ON CONFLICT DO NOTHING",
            &[&proof, &owner, &body.shared],
        )
        .await
        .map_err(db_error)?;
    if n == 0 {
        return Err((StatusCode::CONFLICT, "code already approved".into()));
    }
    Ok(Json(json!({"ticket":ticket})))
}

#[derive(Deserialize)]
pub struct Enrollment {
    ticket: String,
    name: String,
    #[serde(default)]
    temporary: bool,
}

pub async fn enroll(
    State(c): State<&'static Control>,
    Json(body): Json<Enrollment>,
) -> Result<Json<Value>, Failed> {
    let name = body.name.trim();
    if name.is_empty()
        || name.len() > 128
        || name.chars().any(char::is_control)
        || body.ticket.len() != 64
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid name or enrollment ticket".into(),
        ));
    }
    let token = secret();
    let id = Uuid::new_v4();
    let row = c.store.db().await.map_err(db_error)?.query_opt(
        "WITH grant_used AS (DELETE FROM dirigent.worker_grants WHERE proof=$1 AND expires > now() RETURNING owner, shared) \
         INSERT INTO dirigent.workers (id,name,credential,owner,shared,expires) \
         SELECT $2,$3,$4,owner,shared,CASE WHEN $5 THEN now()+interval '10 minutes' END FROM grant_used RETURNING owner,shared",
        &[&digest(&body.ticket),&id,&name,&digest(&token),&body.temporary]).await.map_err(db_error)?
        .ok_or((StatusCode::NOT_FOUND, "no pending approval".into()))?;
    Ok(Json(
        json!({"id":id,"token":token,"owner":row.get::<_,String>(0),"shared":row.get::<_,bool>(1)}),
    ))
}

#[derive(Deserialize)]
pub struct Policy {
    draining: bool,
}

pub async fn drain(
    State(c): State<&'static Control>,
    Caller(owner): Caller,
    Path(id): Path<Uuid>,
    Json(p): Json<Policy>,
) -> Result<StatusCode, Failed> {
    let _guard = c.hosts.admission.lock().await;
    let n = c
        .store
        .db()
        .await
        .map_err(db_error)?
        .execute(
            "UPDATE dirigent.workers SET draining=$3 WHERE id=$1 AND owner=$2",
            &[&id, &owner, &p.draining],
        )
        .await
        .map_err(db_error)?;
    if n == 0 {
        return Err(not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke(
    State(c): State<&'static Control>,
    Caller(owner): Caller,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Failed> {
    let _guard = c.hosts.admission.lock().await;
    let attached = c.attached.lock().await;
    let mut db = c.store.db().await.map_err(db_error)?;
    let tx = db.transaction().await.map_err(db_error)?;
    if tx
        .execute(
            "DELETE FROM dirigent.workers WHERE id=$1 AND owner=$2",
            &[&id, &owner],
        )
        .await
        .map_err(db_error)?
        == 0
    {
        return Err(not_found());
    }
    let sessions = tx.query("DELETE FROM dirigent.session_access WHERE role='player' AND spawned_by=$1 RETURNING session_id", &[&format!("worker:{id}")]).await.map_err(db_error)?;
    tx.execute(
        "UPDATE dirigent.sessions SET resume_worker=false WHERE environment=$1",
        &[&id.to_string()],
    )
    .await
    .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    if let Some(h) = c.hosts.get(id) {
        c.hosts.disconnect(&h);
    }
    for row in sessions {
        if let Some(a) = attached.get(&row.get::<_, Uuid>(0)) {
            a.detach.send_replace(Some(Detaching {
                now: true,
                again: false,
            }));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

pub struct Worker {
    pub id: Uuid,
    pub name: String,
    pub mine: bool,
    pub shared: bool,
    pub draining: bool,
    pub temporary: bool,
    pub host: Option<Arc<hosts::Host>>,
    pub busy: u32,
    pub free: Resources,
}

/// Count leases, including pending starts and sleepers in grace, not start acknowledgements.
pub async fn visible(c: &Control, user: &str) -> anyhow::Result<Vec<Worker>> {
    let rows = c.store.db().await?.query(
        "SELECT w.id,w.name,w.owner=$1,w.shared,w.draining,w.expires IS NOT NULL, \
         ARRAY(SELECT CASE WHEN s.execution->>'runtime'='native' THEN NULL ELSE coalesce(s.spec->'resources','{}') END \
           FROM dirigent.session_access a JOIN dirigent.sessions s ON s.id=a.session_id WHERE a.role='player' AND a.spawned_by='worker:'||w.id::text) \
         FROM dirigent.workers w WHERE (w.owner=$1 OR w.shared) AND (w.expires IS NULL OR w.expires>now()) ORDER BY w.name,w.id", &[&user]).await?;
    let mut workers = vec![];
    for row in rows {
        let id = row.get(0);
        let host = c.hosts.get(id);
        let mut free = host
            .as_ref()
            .map(|h| Resources {
                cpu: h.hello.cpus,
                memory: h.hello.memory,
                disk: h.hello.disk,
            })
            .unwrap_or(Resources {
                cpu: 0,
                memory: 0,
                disk: 0,
            });
        let leases: Vec<Option<Value>> = row.get(6);
        for r in leases.iter().flatten() {
            free = free.remaining(serde_json::from_value(r.clone()).unwrap_or(c.machines.defaults));
        }
        workers.push(Worker {
            id,
            name: row.get(1),
            mine: row.get(2),
            shared: row.get(3),
            draining: row.get(4),
            temporary: row.get(5),
            host,
            busy: leases.len() as u32,
            free,
        });
    }
    Ok(workers)
}

pub async fn list(
    State(c): State<&'static Control>,
    Caller(user): Caller,
) -> Result<Json<Value>, Failed> {
    let mut workers = vec![];
    for w in visible(c, &user).await.map_err(db_error)? {
        let mut v = json!({
            "id": w.id, "name": w.name, "mine": w.mine, "shared": w.shared,
            "draining": w.draining, "temporary": w.temporary, "online": w.host.is_some(), "busy": w.busy,
        });
        if let Some(host) = w.host {
            let h = &host.hello;
            let mut capabilities = json!({
                "os": h.os, "arch": h.arch, "cpus": h.cpus, "memory": h.memory, "disk": h.disk,
                "free": w.free, "slots": h.slots, "labels": h.labels, "version": h.version,
                "native": h.native, "container": h.container, "directories": h.directories,
                "once": h.once, "checkpoints": h.checkpoints,
            });
            v.as_object_mut()
                .unwrap()
                .append(capabilities.as_object_mut().unwrap());
        }
        workers.push(v);
    }
    Ok(Json(
        json!({"cluster":c.runner.map(|_| &c.machines),"workers":workers,"admin":admin(&user)}),
    ))
}

pub async fn connect(
    c: &Control,
    token: &str,
    hello: pb::Hello,
    tx: mpsc::Sender<Result<pb::ToHost, Status>>,
) -> Result<(String, bool, Arc<hosts::Host>), Status> {
    let _guard = c.hosts.admission.lock().await;
    let db = c
        .store
        .db()
        .await
        .map_err(|_| Status::unavailable("database unavailable"))?;
    let r = db
        .query_opt(
            "SELECT id, owner, shared, name FROM dirigent.workers \
         WHERE credential=$1 AND (expires IS NULL OR expires>now())",
            &[&digest(token)],
        )
        .await
        .map_err(|_| Status::unavailable("database unavailable"))?
        .ok_or(Status::unauthenticated("worker expired or revoked"))?;
    let shared = r.get(2);
    if hello.name != r.get::<_, String>(3)
        || hello.slots == 0
        || (!hello.native && !hello.container)
        || (shared && hello.native)
    {
        return Err(Status::permission_denied(
            "invalid worker name or capabilities; native is personal only",
        ));
    }
    Ok((r.get(1), shared, c.hosts.connect(r.get(0), hello, tx)))
}

pub async fn renew(c: &Control) -> anyhow::Result<()> {
    let db = c.store.db().await?;
    let ids: Vec<Uuid> = db
        .query(
            "SELECT id FROM dirigent.workers WHERE expires IS NOT NULL",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .filter(|&id| c.hosts.get(id).is_some())
        .collect();
    db.execute(
        // A one-shot worker closes its scheduling stream once it has accepted
        // work. Keep it revocable until the independent player lease is gone.
        "UPDATE dirigent.workers w SET expires=now()+interval '10 minutes' \
         WHERE expires IS NOT NULL AND (id=ANY($1) OR EXISTS (SELECT FROM dirigent.session_access a \
         WHERE a.role='player' AND a.spawned_by='worker:'||w.id::text))",
        &[&ids],
    )
    .await?;
    db.execute(
        "WITH expired AS (DELETE FROM dirigent.workers WHERE expires<=now() RETURNING id) \
         UPDATE dirigent.sessions SET resume_worker=false WHERE resume_worker \
         AND environment IN (SELECT id::text FROM expired)",
        &[],
    )
    .await?;
    Ok(())
}
