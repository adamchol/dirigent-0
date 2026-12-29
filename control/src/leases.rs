//! The control plane's state, in Postgres (`db/postgres`): the sessions, and who may use each
//! (`session_access`, which chlive grants from): its owner, its viewers, and the one player
//! holding its lease; and what users keep with control, sealed (`seal`): their ChatGPT links,
//! API keys and secrets.
//! A lease row's `expires_at` is null while its player is connected; once it isn't, the player
//! may come back for it until then, and past it the row is deleted ([`Store::sweep`]). A session
//! with a lease is active; one without, idle. Control starts a player by reserving the lease for
//! it ([`Store::reserve`]), which the player then takes as its own.

use std::time::{Duration, Instant};

use anyhow::Context;
use dirigent_protocol::control::lease::{self, Decision};
use dirigent_protocol::control::{Holder, Resources, Role, SessionInfo, SessionSpec, Settings};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};
use tokio_postgres::{Client, NoTls, Row};
use tracing::{error, info, warn};
use uuid::Uuid;

pub struct Store {
    config: tokio_postgres::Config,
    /// Where it is, for errors: `host:port`, without the credentials.
    at: String,
    /// One connection, in turns: transactions need it to themselves. Made again when it's lost,
    /// on the next use.
    db: Mutex<Conn>,
    /// How long a dropped player keeps its lease, in seconds.
    grace: f64,
}

#[derive(Default)]
struct Conn {
    client: Option<Client>,
    /// Since the last failure to connect: no attempt before `retry`, with why.
    down: Option<(Instant, Duration, String)>,
}

/// Postgres can't be reached (or the connection dropped): what callers get, as a 503.
#[derive(Debug)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Postgres is unavailable: {}", self.0)
    }
}

impl std::error::Error for Unavailable {}

/// Whether `e` is Postgres being unavailable: control couldn't connect, or the connection
/// dropped under a query.
pub fn unavailable(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.is::<Unavailable>()
            || c.downcast_ref::<tokio_postgres::Error>()
                .is_some_and(tokio_postgres::Error::is_closed)
    })
}

/// How long connecting may take, and the most between attempts while it's down.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// What putting a session did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    Made,
    /// It was there, with the same spec.
    Exists,
    /// It was there, with another spec: nothing changed.
    Conflict,
    /// It was there, another's: nothing changed.
    NotOwner,
}

/// What a player asking for a session gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acquire {
    /// It holds it, as the `epoch`th player, and runs the spec, for its owner.
    Acquired(i64, SessionSpec, String),
    /// Another player does.
    Held,
    /// There's no such session.
    Unknown,
    /// The lease it resumes is gone.
    Lost,
    /// The session is archived.
    Archived,
}

/// What reserving a session's lease for a player control starts did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserve {
    /// For the `epoch`th player.
    Reserved(i64),
    /// A player holds it already.
    Held,
    Unknown,
    Archived,
    /// Its conversation is being imported.
    Importing,
}

/// What letting an importer write a session's conversation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Import {
    Importing,
    Unknown,
    NotOwner,
    /// A player has held it: its log is a session's of its own.
    Played,
}

/// What deleting a session did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delete {
    /// It's marked: control removes what it left.
    Marked,
    /// It's archived first.
    NotArchived,
    Unknown,
}

/// What archiving a session (or unarchiving it) did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    Done,
    /// A player holds it, which must stop first.
    Active,
    Unknown,
}

impl Store {
    /// Connected to `url`. A connection lost later is made again on the next use; meanwhile
    /// (and while it can't be) every use fails with [`Unavailable`].
    pub async fn connect(url: &str, grace: Duration) -> anyhow::Result<Self> {
        let mut config: tokio_postgres::Config =
            url.parse().context("the Postgres URL doesn't parse")?;
        config.connect_timeout(CONNECT_TIMEOUT);
        let host = match config.get_hosts().first() {
            Some(tokio_postgres::config::Host::Tcp(h)) => h.clone(),
            #[cfg(unix)]
            Some(tokio_postgres::config::Host::Unix(p)) => p.display().to_string(),
            None => "localhost".into(),
        };
        let port = config.get_ports().first().copied().unwrap_or(5432);
        let store = Store {
            config,
            at: format!("{host}:{port}"),
            db: Default::default(),
            grace: grace.as_secs_f64(),
        };
        drop(store.db().await?);
        Ok(store)
    }

    /// The connection, made again if it was lost (or never made); failing fast, with the last
    /// reason, while attempts back off (1 s, doubling to 30 s).
    pub(crate) async fn db(&self) -> anyhow::Result<MappedMutexGuard<'_, Client>> {
        let mut link = self.db.lock().await;
        if link.client.as_ref().is_some_and(Client::is_closed) {
            link.client = None;
        }
        if link.client.is_none() {
            let wait = match &link.down {
                Some((retry, _, why)) if Instant::now() < *retry => {
                    return Err(Unavailable(why.clone()).into())
                }
                Some((_, wait, _)) => (*wait * 2).min(RETRY_MAX),
                None => Duration::from_secs(1),
            };
            match self.config.connect(NoTls).await {
                Ok((client, conn)) => {
                    let at = self.at.clone();
                    tokio::spawn(async move {
                        match conn.await {
                            Ok(()) => warn!(at, "the Postgres connection closed"),
                            Err(e) => error!(at, "lost the Postgres connection: {e}"),
                        }
                    });
                    if link.down.take().is_some() {
                        info!(at = self.at, "Postgres is back");
                    }
                    link.client = Some(client);
                }
                Err(e) => {
                    let why = format!("connecting to {}: {:#}", self.at, anyhow::Error::from(e));
                    if link.down.is_none() {
                        error!("Postgres is unavailable: {why}");
                    }
                    link.down = Some((Instant::now() + wait, wait, why.clone()));
                    return Err(Unavailable(why).into());
                }
            }
        }
        Ok(MutexGuard::map(link, |l| {
            l.client.as_mut().expect("connected")
        }))
    }

    /// The session `id`, made with `spec` and `owner` (a subject) if there's none, with
    /// `viewers` besides those it has. One that's there keeps its spec and owner: given another,
    /// nothing changes.
    pub async fn put_session(
        &self,
        id: Uuid,
        spec: &SessionSpec,
        owner: &str,
        viewers: &[String],
        environment: Option<&str>,
        execution: Option<&dirigent_protocol::control::Execution>,
    ) -> anyhow::Result<Put> {
        let execution = execution.map(serde_json::to_value).transpose()?;
        let json = serde_json::to_value(spec)?;
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let made = tx
            .execute(
                "INSERT INTO dirigent.sessions (id, spec, environment, execution) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                &[&id, &json, &environment, &execution],
            )
            .await?;
        let put = if made == 1 {
            tx.execute(
                "INSERT INTO dirigent.session_access (session_id, subject, role) \
                 VALUES ($1, $2, 'owner')",
                &[&id, &owner],
            )
            .await?;
            Put::Made
        } else {
            let row = tx
                .query_one(
                    "SELECT spec, (SELECT subject FROM dirigent.session_access \
                       WHERE session_id = $1 AND role = 'owner'), environment, execution \
                     FROM dirigent.sessions WHERE id = $1 FOR UPDATE",
                    &[&id],
                )
                .await?;
            if row.get::<_, Option<&str>>(1) != Some(owner) {
                return Ok(Put::NotOwner);
            }
            let had: SessionSpec = serde_json::from_value(row.get(0))?;
            if had != *spec
                || row.get::<_, Option<&str>>(2) != environment
                || row.get::<_, Option<serde_json::Value>>(3) != execution
            {
                return Ok(Put::Conflict);
            }
            Put::Exists
        };
        for viewer in viewers.iter().filter(|v| *v != owner) {
            tx.execute(
                "INSERT INTO dirigent.session_access (session_id, subject, role) \
                 VALUES ($1, $2, 'viewer') ON CONFLICT DO NOTHING",
                &[&id, viewer],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(put)
    }

    /// The session `id`, if there's one `caller` (a subject) owns or views.
    pub async fn session(&self, id: Uuid, caller: &str) -> anyhow::Result<Option<SessionInfo>> {
        let rows = self
            .db()
            .await?
            .query(&format!("{SESSIONS} WHERE s.id = $2"), &[&caller, &id])
            .await?;
        rows.iter().map(session_info).next().transpose()
    }

    pub async fn draft(&self, id: Uuid) -> anyhow::Result<String> {
        let row = self
            .db()
            .await?
            .query_one(
                "SELECT coalesce(draft, '') FROM dirigent.sessions WHERE id = $1",
                &[&id],
            )
            .await?;
        Ok(row.get(0))
    }

    // Don't overwrite another tab's edits, including when clearing after a send.
    pub async fn save_draft(&self, id: Uuid, before: &str, text: &str) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "UPDATE dirigent.sessions SET draft = nullif($3, '') WHERE id = $1 \
             AND coalesce(draft, '') IN ($2, $3) AND deleting IS NULL",
                &[&id, &before, &text],
            )
            .await?;
        Ok(n == 1)
    }

    /// The sessions `caller` owns or views.
    pub async fn sessions(&self, caller: &str) -> anyhow::Result<Vec<SessionInfo>> {
        let rows = self
            .db()
            .await?
            .query(&format!("{SESSIONS} ORDER BY s.id"), &[&caller])
            .await?;
        rows.iter().map(session_info).collect()
    }

    /// `caller`'s role in the session `id`, if it has one (or there's no such session).
    pub async fn role(&self, id: Uuid, caller: &str) -> anyhow::Result<Option<Role>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT role FROM dirigent.session_access \
                 WHERE session_id = $1 AND subject = $2 AND role IN ('owner', 'viewer')",
                &[&id, &caller],
            )
            .await?;
        Ok(row.map(|r| role(r.get(0))))
    }

    /// Let `viewer` read the session `id` (unless it has a role there already).
    pub async fn add_viewer(&self, id: Uuid, viewer: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.session_access (session_id, subject, role) \
                 VALUES ($1, $2, 'viewer') ON CONFLICT DO NOTHING",
                &[&id, &viewer],
            )
            .await?;
        Ok(())
    }

    /// `viewer` reads the session `id` no more.
    pub async fn remove_viewer(&self, id: Uuid, viewer: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "DELETE FROM dirigent.session_access \
                 WHERE session_id = $1 AND subject = $2 AND role = 'viewer'",
                &[&id, &viewer],
            )
            .await?;
        Ok(())
    }

    /// `subject` (a player) asks to hold `session`, or to resume the lease it held, `resume`.
    /// Its own lease, connected or not, is its own again; another's that hasn't expired keeps
    /// the session; otherwise it's taken, with the session's next epoch.
    pub async fn acquire(
        &self,
        session: Uuid,
        subject: &str,
        resume: Option<i64>,
        reserved: bool,
    ) -> anyhow::Result<Acquire> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let Some(row) = tx
            .query_opt(
                "SELECT epoch, spec, archived IS NOT NULL, execution IS NOT NULL FROM dirigent.sessions \
                 WHERE id = $1 FOR UPDATE",
                &[&session],
            )
            .await?
        else {
            return Ok(match resume {
                Some(_) => Acquire::Lost,
                None => Acquire::Unknown,
            });
        };
        // Even a development control accepting unreserved local players must
        // not bypass worker placement or let a stale worker take a new lease.
        if row.get::<_, bool>(3) && !reserved {
            return Ok(Acquire::Lost);
        }
        // an archived session has no lease to resume
        if row.get::<_, bool>(2) {
            return Ok(Acquire::Archived);
        }
        // its importer holds it, as a player would
        if importing(&tx, session).await? {
            return Ok(Acquire::Held);
        }
        let epoch: i64 = row.get(0);
        let spec: SessionSpec = serde_json::from_value(row.get(1))?;
        let owner: String = tx
            .query_opt(
                "SELECT subject FROM dirigent.session_access \
                 WHERE session_id = $1 AND role = 'owner'",
                &[&session],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or_default();
        let holder = tx
            .query_opt(
                "SELECT subject, expires_at IS NULL OR expires_at > now() \
                 FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                &[&session],
            )
            .await?;
        let current = holder.as_ref().map(|h| (h.get::<_, &str>(0), h.get(1)));
        let got = match lease::acquire(current, subject, resume.is_some()) {
            Decision::Resume => {
                tx.execute(
                    "UPDATE dirigent.session_access SET expires_at = NULL \
                     WHERE session_id = $1 AND role = 'player'",
                    &[&session],
                )
                .await?;
                Acquire::Acquired(epoch, spec, owner)
            }
            Decision::Lost => Acquire::Lost,
            Decision::Held => Acquire::Held,
            Decision::New => {
                tx.execute(
                    "DELETE FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                    &[&session],
                )
                .await?;
                let epoch: i64 = tx
                    .query_one(
                        "UPDATE dirigent.sessions SET epoch = epoch + 1 WHERE id = $1 \
                         RETURNING epoch",
                        &[&session],
                    )
                    .await?
                    .get(0);
                tx.execute(
                    "INSERT INTO dirigent.session_access (session_id, subject, role) \
                     VALUES ($1, $2, 'player')",
                    &[&session, &subject],
                )
                .await?;
                Acquire::Acquired(epoch, spec, owner)
            }
        };
        tx.commit().await?;
        Ok(got)
    }

    /// Let `importer` write the conversation of the session `id`, `owner`'s, which no player has
    /// held yet (so no player takes it until [`Store::imported`]).
    pub async fn import(&self, id: Uuid, owner: &str, importer: &str) -> anyhow::Result<Import> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let Some(row) = tx
            .query_opt(
                "SELECT s.epoch, o.subject FROM dirigent.sessions s \
                 LEFT JOIN dirigent.session_access o ON o.session_id = s.id AND o.role = 'owner' \
                 WHERE s.id = $1 FOR UPDATE OF s",
                &[&id],
            )
            .await?
        else {
            return Ok(Import::Unknown);
        };
        if row.get::<_, Option<&str>>(1) != Some(owner) {
            return Ok(Import::NotOwner);
        }
        if row.get::<_, i64>(0) > 0 {
            return Ok(Import::Played);
        }
        tx.execute(
            "INSERT INTO dirigent.session_access (session_id, subject, role) \
             VALUES ($1, $2, 'importer') ON CONFLICT DO NOTHING",
            &[&id, &importer],
        )
        .await?;
        tx.commit().await?;
        Ok(Import::Importing)
    }

    pub async fn placement(&self, id: Uuid) -> anyhow::Result<Option<crate::dispatch::Placement>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT o.subject, s.environment, s.execution, s.resume_worker, EXISTS(SELECT FROM dirigent.session_access a WHERE a.session_id=s.id AND a.role='player' AND (a.expires_at IS NULL OR a.expires_at>now())), s.epoch FROM dirigent.sessions s \
                 JOIN dirigent.session_access o ON o.session_id = s.id AND o.role = 'owner' \
                 WHERE s.id = $1",
                &[&id],
            )
            .await?;
        row.map(|r| {
            Ok(crate::dispatch::Placement {
                owner: r.get(0),
                pin: r.get(1),
                execution: r
                    .get::<_, Option<serde_json::Value>>(2)
                    .map(serde_json::from_value)
                    .transpose()?,
                resume: r.get(3),
                active: r.get(4),
                epoch: r.get(5),
            })
        })
        .transpose()
    }

    /// The session `id`'s spec has `fields` (an object: its model, effort and provider, or its
    /// machine) from now on. Whether there was such a session.
    pub async fn amend(&self, id: Uuid, fields: impl serde::Serialize) -> anyhow::Result<bool> {
        let json = serde_json::to_value(fields)?;
        let n = self
            .db()
            .await?
            .execute(
                "UPDATE dirigent.sessions SET spec = spec || $2 WHERE id = $1",
                &[&id, &json],
            )
            .await?;
        Ok(n == 1)
    }

    /// The session `id`'s model, effort and provider, if there's such a session.
    pub async fn settings_of(&self, id: Uuid) -> anyhow::Result<Option<Settings>> {
        let row = self
            .db()
            .await?
            .query_opt("SELECT spec FROM dirigent.sessions WHERE id = $1", &[&id])
            .await?;
        let Some(row) = row else { return Ok(None) };
        let spec: SessionSpec = serde_json::from_value(row.get(0))?;
        Ok(Some(spec.settings()))
    }

    pub async fn place(
        &self,
        id: Uuid,
        host: Option<&str>,
        execution: Option<&dirigent_protocol::control::Execution>,
    ) -> anyhow::Result<bool> {
        let requested = execution.map(serde_json::to_value).transpose()?;
        Ok(self.db().await?.execute(
            "UPDATE dirigent.sessions SET environment=$2, execution=$3, resume_worker=false, \
             spec=CASE WHEN $3::jsonb->>'runtime'='native' THEN spec-'resources' ELSE spec END \
             WHERE id=$1 AND NOT EXISTS (SELECT FROM dirigent.session_access WHERE session_id=$1 AND role='player')",
            &[&id,&host,&requested]).await? == 1)
    }

    /// The session `id`'s importer is done: players may take it.
    pub async fn imported(&self, id: Uuid) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "DELETE FROM dirigent.session_access WHERE session_id = $1 AND role = 'importer'",
                &[&id],
            )
            .await?;
        Ok(())
    }

    /// `subject` gives its lease on `session` back.
    pub async fn release(&self, session: Uuid, subject: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "WITH released AS (DELETE FROM dirigent.session_access \
                 WHERE session_id = $1 AND subject = $2 AND role = 'player' RETURNING session_id) \
                 UPDATE dirigent.sessions SET resume_worker=false WHERE id IN (SELECT session_id FROM released)",
                &[&session, &subject],
            )
            .await?;
        Ok(())
    }

    /// `subject` dropped: its lease on `session` expires after the grace period.
    pub async fn detach(&self, session: Uuid, subject: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "UPDATE dirigent.session_access SET expires_at = now() + make_interval(secs => $3) \
                 WHERE session_id = $1 AND subject = $2 AND role = 'player' AND expires_at IS NULL",
                &[&session, &subject, &self.grace],
            )
            .await?;
        Ok(())
    }

    /// At start: the players connected to the previous run get the grace period to reconnect;
    /// how many there were.
    pub async fn detach_all(&self) -> anyhow::Result<u64> {
        Ok(self
            .db()
            .await?
            .execute(
                "UPDATE dirigent.session_access SET expires_at = now() + make_interval(secs => $1) \
                 WHERE role = 'player' AND expires_at IS NULL",
                &[&self.grace],
            )
            .await?)
    }

    /// Delete the leases that expired (chlive's grants go with them), of players started by
    /// `runner` or a host (hosts connect to the one control there is), or not by control at all:
    /// each one's session, and whether control had started its player. (Those of other runners
    /// are their controls' to sweep.)
    pub async fn sweep(&self, runner: &str) -> anyhow::Result<Vec<(Uuid, bool)>> {
        let rows = self
            .db()
            .await?
            .query(
                "DELETE FROM dirigent.session_access WHERE role = 'player' AND expires_at < now() \
                 AND (spawned_by IS NULL OR spawned_by = $1 OR spawned_by LIKE 'worker:%') \
                 RETURNING session_id, coalesce(spawned_by = $1,false)",
                &[&runner],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// The lease on `session` for `subject`, a player control is about to start with `runner`,
    /// unless one holds it (an expired lease doesn't): the player has `startup` to take it.
    pub async fn reserve(
        &self,
        session: Uuid,
        subject: &str,
        runner: &str,
        startup: Duration,
    ) -> anyhow::Result<Reserve> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let found = tx
            .query_opt(
                "SELECT archived IS NOT NULL, execution IS NOT NULL OR environment IS NOT NULL FROM dirigent.sessions WHERE id = $1 FOR UPDATE",
                &[&session],
            )
            .await?;
        if let Some(row) = &found {
            anyhow::ensure!(
                row.get::<_, bool>(1) == runner.starts_with("worker:"),
                "placement changed; retry start"
            );
        }
        match found.map(|r| r.get::<_, bool>(0)) {
            None => return Ok(Reserve::Unknown),
            Some(true) => return Ok(Reserve::Archived),
            Some(false) => {}
        }
        if importing(&tx, session).await? {
            return Ok(Reserve::Importing);
        }
        let held = tx
            .query_opt(
                "SELECT expires_at IS NULL OR expires_at > now() \
                 FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                &[&session],
            )
            .await?;
        match held.map(|r| r.get::<_, bool>(0)) {
            Some(true) => return Ok(Reserve::Held),
            Some(false) => {
                tx.execute(
                    "DELETE FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                    &[&session],
                )
                .await?;
            }
            None => {}
        }
        let epoch: i64 = tx
            .query_one(
                "UPDATE dirigent.sessions SET epoch = epoch + 1, resume_worker=$2 WHERE id = $1 RETURNING epoch",
                &[&session, &runner.starts_with("worker:")],
            )
            .await?
            .get(0);
        tx.execute(
            "INSERT INTO dirigent.session_access \
             (session_id, subject, role, spawned_by, expires_at) \
             VALUES ($1, $2, 'player', $3, now() + make_interval(secs => $4))",
            &[&session, &subject, &runner, &startup.as_secs_f64()],
        )
        .await?;
        tx.commit().await?;
        Ok(Reserve::Reserved(epoch))
    }

    /// The machine `session`'s spec asks for, if it asks for one (and the session exists).
    pub async fn machine(&self, session: Uuid) -> anyhow::Result<Option<Resources>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT spec -> 'resources' FROM dirigent.sessions WHERE id = $1",
                &[&session],
            )
            .await?;
        match row.and_then(|r| r.get::<_, Option<serde_json::Value>>(0)) {
            Some(v) => Ok(Some(serde_json::from_value(v)?)),
            None => Ok(None),
        }
    }

    /// The settings (as kept, if any) of each user who made a session within `within`.
    pub async fn active_owners(
        &self,
        within: Duration,
    ) -> anyhow::Result<Vec<Option<serde_json::Value>>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT DISTINCT a.subject, u.settings FROM dirigent.session_access a \
                 JOIN dirigent.sessions s ON s.id = a.session_id \
                 LEFT JOIN dirigent.user_settings u ON u.subject = a.subject \
                 WHERE a.role = 'owner' AND s.created > now() - make_interval(secs => $1)",
                &[&within.as_secs_f64()],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(1)).collect())
    }

    /// The players holding leases (or away, within the grace period) that `runner` started.
    pub async fn players(&self, runner: &str) -> anyhow::Result<Vec<String>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT subject FROM dirigent.session_access \
                 WHERE role = 'player' AND spawned_by = $1",
                &[&runner],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    /// Delete the lease on `session`, whoever holds it; whether there was one.
    pub async fn drop_lease(&self, session: Uuid) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "DELETE FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                &[&session],
            )
            .await?;
        Ok(n == 1)
    }

    /// Archive the session `id` (`on`), unless a player holds it, or unarchive it. An archived
    /// one keeps when it was archived, and has no lease: an expired one goes with archiving.
    pub async fn archive(&self, id: Uuid, on: bool) -> anyhow::Result<Archive> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let found = tx
            .query_opt(
                "SELECT 1 FROM dirigent.sessions WHERE id = $1 FOR UPDATE",
                &[&id],
            )
            .await?;
        if found.is_none() {
            return Ok(Archive::Unknown);
        }
        if on {
            let held = tx
                .query_opt(
                    "SELECT expires_at IS NULL OR expires_at > now() \
                     FROM dirigent.session_access WHERE session_id = $1 AND role = 'player'",
                    &[&id],
                )
                .await?;
            match held.map(|r| r.get::<_, bool>(0)) {
                Some(true) => return Ok(Archive::Active),
                Some(false) => {
                    tx.execute(
                        "DELETE FROM dirigent.session_access \
                         WHERE session_id = $1 AND role = 'player'",
                        &[&id],
                    )
                    .await?;
                }
                None => {}
            }
        }
        tx.execute(
            "UPDATE dirigent.sessions \
             SET archived = CASE WHEN $2 THEN coalesce(archived, now()) END, resume_worker=resume_worker AND NOT $2 WHERE id = $1",
            &[&id, &on],
        )
        .await?;
        tx.commit().await?;
        Ok(Archive::Done)
    }

    /// Delete the session `id`, archived: it's marked, and no one has access any more (chlive's
    /// grants go with the rows); [`Store::deleting`] lists it until [`Store::deleted`].
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<Delete> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        let found = tx
            .query_opt(
                "SELECT archived IS NOT NULL FROM dirigent.sessions WHERE id = $1 FOR UPDATE",
                &[&id],
            )
            .await?;
        match found.map(|r| r.get::<_, bool>(0)) {
            None => return Ok(Delete::Unknown),
            Some(false) => return Ok(Delete::NotArchived),
            Some(true) => {}
        }
        tx.execute(
            "UPDATE dirigent.sessions SET deleting = coalesce(deleting, now()) WHERE id = $1",
            &[&id],
        )
        .await?;
        tx.execute(
            "DELETE FROM dirigent.session_access WHERE session_id = $1",
            &[&id],
        )
        .await?;
        tx.commit().await?;
        Ok(Delete::Marked)
    }

    /// The sessions being deleted, the oldest first: each one's id, and whether it was marked
    /// more than `settled` ago.
    pub async fn deleting(&self, settled: Duration) -> anyhow::Result<Vec<(Uuid, bool)>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT id, deleting < now() - make_interval(secs => $1) FROM dirigent.sessions \
                 WHERE deleting IS NOT NULL ORDER BY deleting",
                &[&settled.as_secs_f64()],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// The session `id`, being deleted, is gone: its row goes last (its secrets with it).
    pub async fn deleted(&self, id: Uuid) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "DELETE FROM dirigent.sessions WHERE id = $1 AND deleting IS NOT NULL",
                &[&id],
            )
            .await?;
        Ok(())
    }

    /// A web sign-in for `subject`, until `ttl` from now (and as long again from each use): its
    /// id, with `secret`'s SHA-256 kept for it. Their sign-ins that expired go.
    pub async fn open_web_session(
        &self,
        subject: &str,
        secret: &[u8],
        ttl: Duration,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let db = self.db().await?;
        db.execute(
            "DELETE FROM dirigent.web_sessions WHERE subject = $1 AND expires < now()",
            &[&subject],
        )
        .await?;
        db.execute(
            "INSERT INTO dirigent.web_sessions (id, subject, secret, expires) \
             VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
            &[&id, &subject, &sha256(secret), &ttl.as_secs_f64()],
        )
        .await?;
        Ok(id)
    }

    /// Who the web sign-in `id` is, if `secret` is its own and it hasn't expired: it's good for
    /// `ttl` from now on.
    pub async fn web_session(
        &self,
        id: Uuid,
        secret: &[u8],
        ttl: Duration,
    ) -> anyhow::Result<Option<String>> {
        let row = self
            .db()
            .await?
            // pushed on only once a day of it has gone (half of it, if that's less): the web
            // asks for a token every few minutes per tab, and each row written is WAL (and
            // with a stuck replication slot, WAL kept)
            .query_opt(
                "WITH s AS (SELECT subject FROM dirigent.web_sessions \
                   WHERE id = $1 AND secret = $2 AND expires > now()), \
                 pushed AS (UPDATE dirigent.web_sessions \
                   SET expires = now() + make_interval(secs => $3) \
                   WHERE id = $1 AND secret = $2 AND expires > now() \
                   AND expires < now() + make_interval(secs => $3::double precision - $4::double precision)) \
                 SELECT subject FROM s",
                &[
                    &id,
                    &sha256(secret),
                    &ttl.as_secs_f64(),
                    &(ttl / 2).min(Duration::from_secs(86400)).as_secs_f64(),
                ],
            )
            .await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// The web sign-in `id` is over.
    pub async fn close_web_session(&self, id: Uuid) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute("DELETE FROM dirigent.web_sessions WHERE id = $1", &[&id])
            .await?;
        Ok(())
    }

    /// `subject` may use these GitHub App installations (id, account), besides those they could
    /// already.
    pub async fn link_github(
        &self,
        subject: &str,
        installations: &[(i64, String)],
    ) -> anyhow::Result<()> {
        let db = self.db().await?;
        for (id, account) in installations {
            db.execute(
                "INSERT INTO dirigent.github_installations (subject, installation_id, account) \
                 VALUES ($1, $2, $3) ON CONFLICT (subject, installation_id) \
                 DO UPDATE SET account = excluded.account, linked = now()",
                &[&subject, id, account],
            )
            .await?;
        }
        Ok(())
    }

    /// The GitHub App installations `subject` may use: (id, account), by account.
    pub async fn github_installations(&self, subject: &str) -> anyhow::Result<Vec<(i64, String)>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT installation_id, account FROM dirigent.github_installations \
                 WHERE subject = $1 ORDER BY account",
                &[&subject],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// `subject` uses no GitHub App installations any more; whether they did.
    pub async fn unlink_github(&self, subject: &str) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "DELETE FROM dirigent.github_installations WHERE subject = $1",
                &[&subject],
            )
            .await?;
        Ok(n > 0)
    }

    /// `subject`'s secret `name` for all their sessions, sealed, if they gave one.
    pub async fn user_secret(&self, subject: &str, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT value FROM dirigent.user_secrets WHERE subject = $1 AND name = $2",
                &[&subject, &name],
            )
            .await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// `subject`'s settings as kept, if they saved any.
    pub async fn settings(&self, subject: &str) -> anyhow::Result<Option<serde_json::Value>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT settings FROM dirigent.user_settings WHERE subject = $1",
                &[&subject],
            )
            .await?;
        Ok(row.map(|r| r.get(0)))
    }

    /// `subject`'s settings are these now.
    pub async fn put_settings(
        &self,
        subject: &str,
        settings: &serde_json::Value,
    ) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.user_settings (subject, settings) VALUES ($1, $2) \
                 ON CONFLICT (subject) DO UPDATE SET settings = excluded.settings, updated = now()",
                &[&subject, settings],
            )
            .await?;
        Ok(())
    }

    /// Postgres's version (`server_version`).
    pub async fn version(&self) -> anyhow::Result<String> {
        let row = self
            .db()
            .await?
            .query_one("SHOW server_version", &[])
            .await?;
        Ok(row.get(0))
    }

    /// The players' system built (or being built) for `hash`, if one was.
    pub async fn player_system(&self, hash: &str) -> anyhow::Result<Option<PlayerSystem>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT state, build_id, store_path, error FROM dirigent.player_systems \
                 WHERE hash = $1",
                &[&hash],
            )
            .await?;
        Ok(row.map(|r| PlayerSystem {
            state: r.get(0),
            build: r.get(1),
            store_path: r.get(2),
            error: r.get(3),
        }))
    }

    /// `hash`'s system is being built, as `build`, which reports with the token whose sha256 is
    /// `token` (what was there for it before is replaced).
    pub async fn build_system(&self, hash: &str, build: Uuid, token: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.player_systems (hash, state, build_id, token) \
                 VALUES ($1, 'building', $2, $3) ON CONFLICT (hash) DO UPDATE SET \
                 state = 'building', build_id = $2, token = $3, store_path = NULL, error = NULL, \
                 started = now(), updated = now()",
                &[&hash, &build, &token],
            )
            .await?;
        Ok(())
    }

    /// The build `build` is done, as told with the token whose sha256 is `token`: its system's
    /// store path, or why it failed. Whether it was a build under way, with that token (each is
    /// done once).
    pub async fn system_built(
        &self,
        build: Uuid,
        token: &str,
        result: Result<&str, &str>,
    ) -> anyhow::Result<bool> {
        let (state, path, error) = match result {
            Ok(path) => ("ready", Some(path), None),
            Err(error) => ("failed", None, Some(error)),
        };
        let n = self
            .db()
            .await?
            .execute(
                "UPDATE dirigent.player_systems SET state = $3, store_path = $4, error = $5, \
                 updated = now() WHERE build_id = $1 AND token = $2 AND state = 'building'",
                &[&build, &token, &state, &path, &error],
            )
            .await?;
        Ok(n == 1)
    }

    /// The build `build` failed without telling (it timed out, or it couldn't be started):
    /// unless it's done already. Whether it was under way.
    pub async fn system_failed(&self, build: Uuid, why: &str) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "UPDATE dirigent.player_systems SET state = 'failed', error = $2, \
                 updated = now() WHERE build_id = $1 AND state = 'building'",
                &[&build, &why],
            )
            .await?;
        Ok(n == 1)
    }

    /// `hash`'s system is broken: a session's VM didn't come up with it.
    pub async fn system_broken(&self, hash: &str, why: &str) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "UPDATE dirigent.player_systems SET state = 'broken', error = $2, \
                 updated = now() WHERE hash = $1 AND state = 'ready'",
                &[&hash, &why],
            )
            .await?;
        Ok(())
    }

    /// Store paths players' VMs added to the shared Nix store, and whether upstream signed each.
    pub async fn nix_added(&self, paths: &[(String, bool)]) -> anyhow::Result<()> {
        let (names, signed): (Vec<&str>, Vec<bool>) =
            paths.iter().map(|(p, s)| (p.as_str(), *s)).unzip();
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.nix_paths (path, signed) \
                 SELECT * FROM unnest($1::text[], $2::bool[]) ON CONFLICT (path) DO UPDATE \
                 SET uses = nix_paths.uses + 1, signed = nix_paths.signed OR excluded.signed",
                &[&names, &signed],
            )
            .await?;
        Ok(())
    }

    /// The paths no generation has yet: those upstream signed, or (`all`) every one, that
    /// writers missed fewer than 3 times; the most used first, 20000 at most.
    pub async fn unpromoted(&self, all: bool) -> anyhow::Result<Vec<(String, bool)>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT path, signed FROM dirigent.nix_paths \
                 WHERE promoted_in IS NULL AND (signed OR $1) AND missed < 3 \
                 ORDER BY uses DESC LIMIT 20000",
                &[&all],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// `paths` are in the shared store's generation `generation`.
    pub async fn promoted(&self, paths: &[String], generation: i64) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "UPDATE dirigent.nix_paths SET promoted_in = $2 WHERE path = ANY($1)",
                &[&paths, &generation],
            )
            .await?;
        Ok(())
    }

    /// A generation's writer couldn't get `paths`.
    pub async fn missed(&self, paths: &[String]) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "UPDATE dirigent.nix_paths SET missed = missed + 1 WHERE path = ANY($1)",
                &[&paths],
            )
            .await?;
        Ok(())
    }

    /// `subject`'s ChatGPT link, if they linked one.
    pub async fn link(&self, subject: &str) -> anyhow::Result<Option<Link>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT account, email, client_id, id_token, refresh_token, broken \
                 FROM dirigent.chatgpt_links WHERE subject = $1",
                &[&subject],
            )
            .await?;
        Ok(row.map(|r| Link {
            account: r.get(0),
            email: r.get(1),
            client_id: r.get(2),
            id_token: r.get(3),
            refresh_token: r.get(4),
            broken: r.get(5),
        }))
    }

    /// `subject`'s link is this one now, whatever it was.
    pub async fn put_link(&self, subject: &str, link: &Link) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.chatgpt_links \
                 (subject, account, email, client_id, id_token, refresh_token, broken) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (subject) DO UPDATE SET account = $2, email = $3, client_id = $4, \
                 id_token = $5, refresh_token = $6, broken = $7, updated = now()",
                &[
                    &subject,
                    &link.account,
                    &link.email,
                    &link.client_id,
                    &link.id_token,
                    &link.refresh_token,
                    &link.broken,
                ],
            )
            .await?;
        Ok(())
    }

    /// The link's refresh token was replaced (`old` by `new`), or it's `broken`: unless it was
    /// linked anew meanwhile (its refresh token isn't `old`); whether it was.
    pub async fn renewed_link(
        &self,
        subject: &str,
        old: &[u8],
        new: Result<&[u8], &str>,
    ) -> anyhow::Result<bool> {
        let db = self.db().await?;
        let n = match new {
            Ok(new) => {
                db.execute(
                    "UPDATE dirigent.chatgpt_links SET refresh_token = $3, updated = now() \
                     WHERE subject = $1 AND refresh_token = $2",
                    &[&subject, &old, &new],
                )
                .await?
            }
            Err(broken) => {
                db.execute(
                    "UPDATE dirigent.chatgpt_links SET broken = $3, updated = now() \
                     WHERE subject = $1 AND refresh_token = $2",
                    &[&subject, &old, &broken],
                )
                .await?
            }
        };
        Ok(n == 1)
    }

    /// Whether there was a link.
    pub async fn delete_link(&self, subject: &str) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "DELETE FROM dirigent.chatgpt_links WHERE subject = $1",
                &[&subject],
            )
            .await?;
        Ok(n == 1)
    }

    /// `subject`'s API key for `provider`, as it's stored (sealed), and its hint.
    pub async fn api_key(
        &self,
        subject: &str,
        provider: &str,
    ) -> anyhow::Result<Option<(Vec<u8>, String)>> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT key, hint FROM dirigent.api_keys WHERE subject = $1 AND provider = $2",
                &[&subject, &provider],
            )
            .await?;
        Ok(row.map(|r| (r.get(0), r.get(1))))
    }

    /// `subject`'s API key for `provider` is this one (sealed) now, whatever it was.
    pub async fn put_api_key(
        &self,
        subject: &str,
        provider: &str,
        sealed: &[u8],
        hint: &str,
    ) -> anyhow::Result<()> {
        self.db()
            .await?
            .execute(
                "INSERT INTO dirigent.api_keys (subject, provider, key, hint) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (subject, provider) DO UPDATE SET key = $3, hint = $4, updated = now()",
                &[&subject, &provider, &sealed, &hint],
            )
            .await?;
        Ok(())
    }

    /// Whether there was a key.
    pub async fn delete_api_key(&self, subject: &str, provider: &str) -> anyhow::Result<bool> {
        let n = self
            .db()
            .await?
            .execute(
                "DELETE FROM dirigent.api_keys WHERE subject = $1 AND provider = $2",
                &[&subject, &provider],
            )
            .await?;
        Ok(n == 1)
    }

    /// The secret `name` of `scope` is this one (sealed) now, whatever it was.
    pub async fn put_secret(
        &self,
        scope: Scope<'_>,
        name: &str,
        sealed: &[u8],
    ) -> anyhow::Result<()> {
        let db = self.db().await?;
        match scope {
            Scope::User(subject) => {
                db.execute(
                    "INSERT INTO dirigent.user_secrets (subject, name, value) VALUES ($1, $2, $3) \
                     ON CONFLICT (subject, name) DO UPDATE SET value = $3, updated = now()",
                    &[&subject, &name, &sealed],
                )
                .await?
            }
            Scope::Session(session) => {
                db.execute(
                    "INSERT INTO dirigent.session_secrets (session_id, name, value) \
                     VALUES ($1, $2, $3) \
                     ON CONFLICT (session_id, name) DO UPDATE SET value = $3, updated = now()",
                    &[&session, &name, &sealed],
                )
                .await?
            }
        };
        Ok(())
    }

    /// Whether there was such a secret.
    pub async fn delete_secret(&self, scope: Scope<'_>, name: &str) -> anyhow::Result<bool> {
        let db = self.db().await?;
        let n = match scope {
            Scope::User(subject) => {
                db.execute(
                    "DELETE FROM dirigent.user_secrets WHERE subject = $1 AND name = $2",
                    &[&subject, &name],
                )
                .await?
            }
            Scope::Session(session) => {
                db.execute(
                    "DELETE FROM dirigent.session_secrets WHERE session_id = $1 AND name = $2",
                    &[&session, &name],
                )
                .await?
            }
        };
        Ok(n == 1)
    }

    /// The names of `scope`'s secrets, sorted.
    pub async fn secret_names(&self, scope: Scope<'_>) -> anyhow::Result<Vec<String>> {
        let db = self.db().await?;
        let rows = match scope {
            Scope::User(subject) => {
                db.query(
                    "SELECT name FROM dirigent.user_secrets WHERE subject = $1 ORDER BY name",
                    &[&subject],
                )
                .await?
            }
            Scope::Session(session) => {
                db.query(
                    "SELECT name FROM dirigent.session_secrets WHERE session_id = $1 ORDER BY name",
                    &[&session],
                )
                .await?
            }
        };
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    /// The secrets a session's tools get, sealed, by name: its owner's for all their sessions,
    /// and its own, which win.
    pub async fn session_secrets(&self, session: Uuid) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT name, value, 0 AS own FROM dirigent.user_secrets WHERE subject = \
                   (SELECT subject FROM dirigent.session_access \
                    WHERE session_id = $1 AND role = 'owner') \
                 UNION ALL \
                 SELECT name, value, 1 FROM dirigent.session_secrets WHERE session_id = $1 \
                 ORDER BY own",
                &[&session],
            )
            .await?;
        let mut secrets: Vec<(String, Vec<u8>)> = Vec::new();
        for row in rows {
            let name: String = row.get(0);
            secrets.retain(|(n, _)| *n != name);
            secrets.push((name, row.get(1)));
        }
        Ok(secrets)
    }
}

/// Whose secrets: a user's, for all their sessions, or one session's.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    User(&'a str),
    Session(Uuid),
}

/// The players' system for a configuration (`dirigent.player_systems`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSystem {
    /// `building`, `ready`, `failed` or `broken`.
    pub state: String,
    pub build: Uuid,
    pub store_path: Option<String>,
    pub error: Option<String>,
}

/// A user's ChatGPT link (`dirigent.chatgpt_links`), its refresh token as it's stored:
/// encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub account: String,
    pub email: String,
    pub client_id: String,
    pub id_token: String,
    pub refresh_token: Vec<u8>,
    pub broken: Option<String>,
}

/// The sessions the caller (`$1`) owns or views, with their lease holders, owners, viewers and
/// secrets' names, for [`session_info`].
const SESSIONS: &str = "SELECT s.id, s.spec, s.epoch, p.subject, p.expires_at IS NULL, \
     coalesce(o.subject, ''), \
     ARRAY(SELECT v.subject FROM dirigent.session_access v \
           WHERE v.session_id = s.id AND v.role = 'viewer' ORDER BY v.subject), \
     me.role, (extract(epoch FROM s.created) * 1000)::bigint, \
     ARRAY(SELECT name FROM (SELECT name FROM dirigent.session_secrets ss \
             WHERE ss.session_id = s.id \
           UNION SELECT name FROM dirigent.user_secrets us WHERE us.subject = o.subject) n \
           ORDER BY name), \
     (extract(epoch FROM s.archived) * 1000)::bigint, s.environment, s.execution, p.spawned_by, s.resume_worker AND p.subject IS NULL \
     FROM dirigent.sessions s \
     JOIN dirigent.session_access me \
       ON me.session_id = s.id AND me.subject = $1 AND me.role IN ('owner', 'viewer') \
     LEFT JOIN dirigent.session_access p ON p.session_id = s.id AND p.role = 'player' \
     LEFT JOIN dirigent.session_access o ON o.session_id = s.id AND o.role = 'owner'";

fn session_info(row: &Row) -> anyhow::Result<SessionInfo> {
    let id: Uuid = row.get(0);
    let subject: Option<String> = row.get(3);
    Ok(SessionInfo {
        id: id.to_string(),
        spec: serde_json::from_value(row.get(1))?,
        epoch: row.get(2),
        player: subject.map(|subject| Holder {
            subject,
            attached: row.get(4),
        }),
        owner: row.get(5),
        viewers: row.get(6),
        role: role(row.get(7)),
        created: row.get(8),
        secrets: row.get(9),
        archived: row.get(10),
        startup: None,
        environment: row.get(11),
        execution: row
            .get::<_, Option<serde_json::Value>>(12)
            .map(serde_json::from_value)
            .transpose()?,
        worker: row
            .get::<_, Option<&str>>(13)
            .and_then(|s| s.strip_prefix("worker:"))
            .map(str::to_owned),
        recovering: row.get(14),
    })
}

/// Whether an importer writes `session`'s conversation.
async fn importing(tx: &tokio_postgres::Transaction<'_>, session: Uuid) -> anyhow::Result<bool> {
    let row = tx
        .query_one(
            "SELECT EXISTS (SELECT FROM dirigent.session_access \
             WHERE session_id = $1 AND role = 'importer')",
            &[&session],
        )
        .await?;
    Ok(row.get(0))
}

fn role(r: &str) -> Role {
    match r {
        "owner" => Role::Owner,
        _ => Role::Viewer,
    }
}

/// What a web sign-in's secret is kept as.
fn sha256(secret: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    sha2::Sha256::digest(secret).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn postgres_unreachable_is_said_so_and_is_unavailable() {
        // a port nothing listens on
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("postgres://u:secret@127.0.0.1:{port}/dirigent");
        let Err(e) = Store::connect(&url, Duration::from_secs(1)).await else {
            panic!("connected to nothing");
        };
        assert!(unavailable(&e));
        let said = format!("{e:#}");
        assert!(
            said.starts_with(&format!(
                "Postgres is unavailable: connecting to 127.0.0.1:{port}: "
            )) && said.contains("refused"),
            "{said}"
        );
        assert!(!said.contains("secret"), "{said}");
    }
}
