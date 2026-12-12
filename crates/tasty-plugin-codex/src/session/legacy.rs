//! Find claims that predate per-thread ownership, including conversations no longer
//! selected by a legacy TUI. A partial server listing never proves absence.
use super::{claims, registry};
use crate::{ids, rpc, store};
use std::{io, path::Path};

fn legacy_sessions(root: &Path) -> io::Result<Vec<registry::Session>> {
    let mut old = Vec::new();
    let entries = match std::fs::read_dir(root.join("sessions")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(old),
        Err(e) => return Err(e),
    };
    for e in entries {
        let e = e?;
        let name = e.file_name();
        let Some(g) = name.to_str().filter(|g| ids::is_generation(g)) else {
            continue;
        };
        if !e.file_type()?.is_dir() {
            continue;
        }
        let path = e.path().join("session.json");
        let Some(raw) = store::read_json::<serde_json::Value>(&path)? else {
            continue;
        };
        // New registrations serialize helper even when its optional value is null.
        if raw.get("helper").is_some() {
            continue;
        }
        let session: registry::Session = serde_json::from_value(raw).map_err(io::Error::other)?;
        if session.generation != g {
            return Err(io::Error::other("session generation mismatch"));
        }
        if !claims::generation_ended(root, g, "", &|_, _| rpc::Presence::Unknown) {
            old.push(session);
        }
    }
    Ok(old)
}

pub(super) fn conflict(root: &Path, thread: &str, requester: &str) -> io::Result<Option<u32>> {
    for session in legacy_sessions(root)? {
        if session.generation == requester {
            continue;
        }
        let presence = registry::ready_endpoint(root, &session)
            .map_or(rpc::Presence::Unknown, |ep| {
                claims::server_presence(&ep, thread)
            });
        match presence {
            rpc::Presence::Absent => continue,
            rpc::Presence::Present => claims::write_claim(root, thread, &session.generation)?,
            rpc::Presence::Unknown => {}
        }
        return Ok(Some(session.surface));
    }
    Ok(None)
}

fn loaded(root: &Path, session: &registry::Session) -> Option<Vec<String>> {
    let endpoint = registry::ready_endpoint(root, session).ok()?;
    let mut client = rpc::Client::connect(&endpoint, claims::PRESENCE_TIMEOUT).ok()?;
    let list = rpc::loaded_threads(&mut client);
    client.close();
    list
}

pub(super) fn recover(root: &Path) -> io::Result<()> {
    for session in legacy_sessions(root)? {
        let Some(threads) = loaded(root, &session) else {
            tracing::warn!(
                surface = session.surface,
                "could not verify legacy Codex server"
            );
            continue;
        };
        for thread in threads {
            if claims::owner(root, &thread)?.is_none() {
                claims::write_claim(root, &thread, &session.generation)?;
            }
        }
    }
    Ok(())
}

#[test]
fn an_unreachable_legacy_server_blocks_admission_until_it_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let old = registry::open_session(root, 1, None, vec![]).unwrap();
    let folder = registry::session_dir(root, &old.generation);
    let mut raw = serde_json::to_value(&old).unwrap();
    raw.as_object_mut().unwrap().remove("helper");
    store::write_json(&folder.join("session.json"), &raw).unwrap();
    let thread = "019f55e7-3dfa-7a00-8000-0000000000ab";
    assert!(matches!(
        registry::open_session_with(root, 2, Some(thread), vec![], Default::default(), &|_| {
            false
        }),
        Err(registry::OpenError::Busy { surface: Some(1) })
    ));
    assert_eq!(registry::current_gen(root, 2).unwrap(), None);
    std::fs::write(folder.join(claims::SERVER_GONE_FILE), b"").unwrap();
    registry::open_session(root, 2, Some(thread), vec![]).unwrap();
}
