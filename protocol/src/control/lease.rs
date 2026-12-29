//! Decisions made under the session row lock and the worker admission lock.
use super::{pb, Execution, Resources, Runtime};

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Resume,
    Lost,
    Held,
    New,
}

/// The reservation names a fresh player subject for each dispatch. Its owner
/// can return until the row is swept. A reconnect can never create a new row.
pub fn acquire<T: Eq>(holder: Option<(T, bool)>, subject: T, reconnect: bool) -> Decision {
    match holder {
        Some((id, _)) if id == subject => Decision::Resume,
        _ if reconnect => Decision::Lost,
        Some((_, true)) => Decision::Held,
        _ => Decision::New,
    }
}

pub fn compatible(h: &pb::Hello, e: &Execution) -> bool {
    (match e.runtime {
        Runtime::Native => h.native && (e.directory.is_none() || h.directories),
        Runtime::Container => h.container && e.directory.is_none(),
    }) && e.arch.as_ref().is_none_or(|a| a == &h.arch)
        && e.labels.iter().all(|l| h.labels.contains(l))
}

/// Caller canonicalizes the external directory and each allowed root first.
pub fn directory_allowed(
    path: &std::path::Path,
    allow_all: bool,
    mut roots: impl Iterator<Item = std::path::PathBuf>,
) -> bool {
    allow_all || roots.any(|root| path.starts_with(root))
}

/// An online worker visible to the requesting user, including reservations in use.
pub struct Candidate<'a> {
    pub hello: &'a pb::Hello,
    pub mine: bool,
    pub shared: bool,
    pub draining: bool,
    pub busy: u32,
    pub free: Resources,
}

impl Candidate<'_> {
    pub fn rank(
        &self,
        matches_pin: Option<bool>,
        e: &Execution,
        r: Resources,
        local: bool,
    ) -> Option<(bool, bool, bool, u32)> {
        let h = self.hello;
        if self.draining || self.busy >= h.slots || matches_pin == Some(false) || !compatible(h, e)
        {
            return None;
        }
        match e.runtime {
            Runtime::Native if matches_pin.is_none() || !self.mine || self.shared => return None,
            Runtime::Container if !r.fits(self.free) => return None,
            _ => {}
        }
        Some((local, h.image_cached, !self.shared, h.slots - self.busy))
    }
}
