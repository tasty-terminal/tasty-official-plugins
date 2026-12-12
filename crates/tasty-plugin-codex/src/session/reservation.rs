//! Hold a per-thread file lock between forwarding a resume request and its reply.
//! A not-yet-loaded thread must not look abandoned to a competing helper.
use super::{claims, registry};
use crate::rpc::Presence;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(super) struct Owner {
    pub root: PathBuf,
    pub generation: String,
    pub surface: u32,
}

pub(super) struct Reservation {
    _lease: std::fs::File,
    owner: Owner,
    thread: String,
    new: bool,
}

fn lease_path(root: &Path, thread: &str) -> PathBuf {
    claims::claim_file(root, thread).with_extension("opening")
}

pub(super) fn opening(root: &Path, thread: &str) -> bool {
    match std::fs::File::open(lease_path(root, thread)) {
        Ok(file) => file.try_lock_shared().is_err(),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

impl Owner {
    pub fn reserve(&self, thread: &str) -> io::Result<Reservation> {
        if !crate::ids::is_uuid(thread) {
            return Err(io::Error::other("expected a thread UUID"));
        }
        let root = &self.root;
        let lock = claims::lock(root)?;
        if registry::current_session(root, self.surface, &self.generation)?.is_none() {
            return Err(io::Error::other("session was replaced"));
        }
        let new = claims::owner(root, thread)?.as_ref() != Some(&self.generation);
        if let claims::Admit::Busy { .. } = claims::admit_locked(
            &lock,
            root,
            thread,
            &self.generation,
            &claims::ended_with_server(root, thread),
        )? {
            return Err(io::Error::other(
                "conversation is already open in another session",
            ));
        }
        let lease = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lease_path(root, thread))?;
        lease
            .try_lock()
            .map_err(|_| io::Error::other("conversation is being opened"))?;
        Ok(Reservation {
            _lease: lease,
            owner: self.clone(),
            thread: thread.to_ascii_lowercase(),
            new,
        })
    }
}

impl Reservation {
    pub fn rejected(self) {
        let Owner {
            root, generation, ..
        } = &self.owner;
        if !self.new {
            return;
        }
        let Ok(Some(session)) = registry::read_session(root, generation) else {
            return;
        };
        let Ok(endpoint) = registry::ready_endpoint(root, &session) else {
            return;
        };
        if claims::server_presence(&endpoint, &self.thread) == Presence::Absent
            && let Ok(lock) = claims::lock(root)
            && let Err(e) = claims::release_locked(&lock, root, &self.thread, generation)
        {
            tracing::warn!("releasing rejected resume: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_pending_resume_holds_the_thread_even_before_the_server_lists_it() {
        let root = tempfile::tempdir().unwrap();
        let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
        let session = registry::open_session(root.path(), 5, None, vec![]).unwrap();
        let owner = Owner {
            root: root.path().into(),
            surface: 5,
            generation: session.generation.clone(),
        };
        let hold = owner.reserve(thread).unwrap();
        assert!(opening(root.path(), thread));
        assert!(owner.reserve(thread).is_err());
        let other = registry::open_session(root.path(), 6, None, vec![]).unwrap();
        let second = Owner {
            root: root.path().into(),
            surface: 6,
            generation: other.generation,
        };
        assert!(second.reserve(thread).is_err());
        drop(hold);
        assert!(!opening(root.path(), thread));
        assert_eq!(
            claims::owner(root.path(), thread).unwrap(),
            Some(session.generation)
        );
        registry::open_session(root.path(), 5, None, vec![]).unwrap();
        assert!(owner.reserve(thread).is_err());
    }
}
