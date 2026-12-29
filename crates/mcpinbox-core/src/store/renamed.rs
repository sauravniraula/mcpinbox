//! The app was called Missovo in version 0.1.0 and Opentelex up to 0.1.4. The
//! mailbox moves over on the first start, so nothing has to be downloaded again.

use std::fs;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};

use super::{default_path, storage};
use crate::{Error, Result};

/// The latest first: it already took over what the one before it had. The files
/// inside the folder have the same name in lower case.
const OLD: [&str; 2] = ["Opentelex", "Missovo"];

/// How long to wait for the old app to let go of its mailbox.
const PATIENCE: Duration = Duration::from_secs(3);

/// Call before anything uses the data folder. Returns the old name if a mailbox
/// was moved. On an error the old one is still there and complete.
pub fn adopt_renamed() -> Result<Option<&'static str>> {
    // A folder chosen for this run has nothing to do with an installed copy.
    if std::env::var_os("MCPINBOX_DATA_DIR").is_some_and(|dir| !dir.is_empty()) {
        return Ok(None);
    }
    let path = default_path();
    let Some(folder) = path.parent() else {
        return Ok(None);
    };
    adopt_latest(folder)
}

fn adopt_latest(new: &Path) -> Result<Option<&'static str>> {
    for name in OLD {
        if adopt(name, &new.with_file_name(name), new)? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Every step can be repeated. Moving the folder is the last one, so a crash
/// before it leaves the rest for the next start.
fn adopt(name: &str, old: &Path, new: &Path) -> Result<bool> {
    let stem = name.to_lowercase();
    let before = old.join(format!("{stem}.db"));
    let after = old.join("mcpinbox.db");
    if new.join("mcpinbox.db").exists() || !(before.exists() || after.exists()) {
        return Ok(false);
    }
    if before.exists() {
        close(name, &before, old, new)?;
        for part in ["attachments", "senders"] {
            let from = old.join(format!("{stem}-{part}"));
            if from.exists() {
                fs::rename(from, old.join(format!("mcpinbox-{part}"))).map_err(storage)?;
            }
        }
        fs::rename(before, after).map_err(storage)?;
    }
    fs::rename(old, new).map_err(storage)?;
    Ok(true)
}

/// Writes everything into the database file itself, whose side files are tied
/// to its name. SQLite refuses while another program has it open.
fn close(name: &str, database: &Path, old: &Path, new: &Path) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(database, flags)?;
    conn.busy_timeout(PATIENCE)?;
    match conn.query_row("PRAGMA journal_mode = DELETE", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(mode) if mode == "delete" => follow(&mut conn, old, new),
        _ => Err(Error::Invalid(format!(
            "{name} is now called MCPInbox and still has your mailbox open. Quit {name}, then open MCPInbox again."
        ))),
    }
}

/// Drafts name the files they attach by their full path, also those that are
/// kept in the data folder.
fn follow(conn: &mut Connection, old: &Path, new: &Path) -> Result<()> {
    let tx = conn.transaction()?;
    let drafts: Vec<(i64, String)> = tx
        .prepare("SELECT id, attachments FROM drafts WHERE attachments <> '[]'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, stored) in drafts {
        let paths: Vec<String> = serde_json::from_str(&stored)?;
        let moved: Vec<String> = paths
            .iter()
            .map(|path| match Path::new(path).strip_prefix(old) {
                Ok(rest) => new.join(rest).to_string_lossy().into_owned(),
                Err(_) => path.clone(),
            })
            .collect();
        if moved != paths {
            tx.execute(
                "UPDATE drafts SET attachments = ?2 WHERE id = ?1",
                params![id, serde_json::to_string(&moved)?],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MailAccess;
    use crate::models::{AuthKind, Draft, Endpoint, Security, ServerSettings};
    use crate::store::Store;

    fn old_mailbox(name: &str, folder: &Path) {
        let stem = name.to_lowercase();
        let store = Store::open(&folder.join(format!("{stem}.db"))).unwrap();
        store.set_setting("moved", &name.into()).unwrap();
        fs::write(folder.join(format!("{stem}-attachments/file")), "x").unwrap();
        fs::write(folder.join("window.json"), "{}").unwrap();
    }

    fn check(name: &str, new: &Path) {
        assert!(new.join("mcpinbox-attachments/file").exists());
        assert!(new.join("window.json").exists());
        let store = Store::open(&new.join("mcpinbox.db")).unwrap();
        assert_eq!(store.setting("moved").unwrap(), Some(name.into()));
    }

    #[test]
    fn an_old_mailbox_moves_once() {
        for name in OLD {
            let dir = tempfile::tempdir().unwrap();
            let (old, new) = (dir.path().join(name), dir.path().join("MCPInbox"));
            assert_eq!(adopt_latest(&new).unwrap(), None, "nothing to move");
            old_mailbox(name, &old);
            assert_eq!(adopt_latest(&new).unwrap(), Some(name));
            assert!(!old.exists());
            check(name, &new);

            old_mailbox(name, &old);
            assert_eq!(
                adopt_latest(&new).unwrap(),
                None,
                "never replaces a mailbox"
            );
            assert!(old.join(format!("{}.db", name.to_lowercase())).exists());
        }
    }

    /// Otherwise the files would be missing from the draft, and then be deleted
    /// because nothing refers to them.
    #[test]
    fn drafts_keep_the_files_they_attach() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("Opentelex"), dir.path().join("MCPInbox"));
        old_mailbox("Opentelex", &old);
        let staged = |folder: &Path| folder.join("staged/1/a file.pdf");
        fs::create_dir_all(staged(&old).parent().unwrap()).unwrap();
        fs::write(staged(&old), "x").unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        // Its name only begins like that of the old folder.
        let own = dir.path().join("Opentelex backup/b.pdf");
        {
            let store = Store::open(&old.join("opentelex.db")).unwrap();
            let endpoint = Endpoint {
                host: "127.0.0.1".into(),
                port: 1,
                security: Security::None,
            };
            let server = ServerSettings {
                provider: "imap".into(),
                username: "me".into(),
                imap: endpoint.clone(),
                smtp: endpoint,
                auth: vec![AuthKind::Password],
                hint: None,
                help_url: None,
            };
            let account = store
                .add_account("me@example.org", "Me", AuthKind::Password, &server)
                .unwrap();
            let draft = Draft {
                account_id: account.id,
                attachments: vec![text(&staged(&old)), text(&own)],
                ..Default::default()
            };
            store.save_draft(&draft).unwrap();
        }
        assert_eq!(adopt_latest(&new).unwrap(), Some("Opentelex"));
        let store = Store::open(&new.join("mcpinbox.db")).unwrap();
        let kept = store.drafts().unwrap().remove(0).attachments;
        assert_eq!(kept, [text(&staged(&new)), text(&own)]);
        assert!(Path::new(&kept[0]).exists());
    }

    #[test]
    fn the_latest_of_two_old_mailboxes_counts() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("MCPInbox");
        OLD.iter()
            .for_each(|name| old_mailbox(name, &dir.path().join(name)));
        assert_eq!(adopt_latest(&new).unwrap(), Some("Opentelex"));
        check("Opentelex", &new);
        assert!(dir.path().join("Missovo/missovo.db").exists());
    }

    #[test]
    fn an_open_mailbox_stays_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("Opentelex"), dir.path().join("MCPInbox"));
        old_mailbox("Opentelex", &old);
        let running = Store::open(&old.join("opentelex.db")).unwrap();
        let refused = adopt_latest(&new).unwrap_err().to_string();
        assert!(refused.contains("Quit Opentelex"), "{refused}");
        assert!(old.join("opentelex-attachments/file").exists() && !new.exists());
        drop(running);
        assert_eq!(adopt_latest(&new).unwrap(), Some("Opentelex"));
        check("Opentelex", &new);
    }

    #[test]
    fn an_interrupted_move_is_finished() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("Opentelex"), dir.path().join("MCPInbox"));
        old_mailbox("Opentelex", &old);
        close("Opentelex", &old.join("opentelex.db"), &old, &new).unwrap();
        fs::rename(
            old.join("opentelex-attachments"),
            old.join("mcpinbox-attachments"),
        )
        .unwrap();
        fs::rename(old.join("opentelex.db"), old.join("mcpinbox.db")).unwrap();
        assert_eq!(adopt_latest(&new).unwrap(), Some("Opentelex"));
        check("Opentelex", &new);
    }
}
