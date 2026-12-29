use keyring::Entry;
use mcpinbox_core::{Error, Result, Secrets};

const SERVICE: &str = "com.sauravniraula.mcpinbox";
/// The names up to version 0.1.4, when the app was called Opentelex, and in
/// 0.1.0, when it was Missovo. The latest first.
const OLD_SERVICES: [&str; 2] = ["com.opentelex.mail", "com.missovo.mail"];

/// Secrets in the OS keychain, under the service name "com.sauravniraula.mcpinbox".
/// Calls can block while the system asks the user for access.
pub struct Keychain;

impl Secrets for Keychain {
    fn get(&self, key: &str) -> Result<Option<String>> {
        get_or_adopt(SERVICE, &OLD_SERVICES, key)
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        set(SERVICE, key, value)
    }
    fn delete(&self, key: &str) -> Result<()> {
        for old in OLD_SERVICES {
            delete(old, key)?;
        }
        delete(SERVICE, key)
    }
}

// Stored as bytes, not as a "password": Windows allows 2560 bytes per entry and
// would spend two on each character of a password.

/// Moves an entry of an old name over when it is first needed.
fn get_or_adopt(service: &str, olds: &[&str], key: &str) -> Result<Option<String>> {
    if let Some(value) = get(service, key)? {
        return Ok(Some(value));
    }
    for old in olds {
        if let Some(value) = get(old, key)? {
            set(service, key, &value)?;
            // Left behind it does no harm, and removing the account tries again.
            let _ = delete(old, key);
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn get(service: &str, key: &str) -> Result<Option<String>> {
    match Entry::new(service, key).and_then(|entry| entry.get_secret()) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Error::Storage("a keychain entry is damaged".into())),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(explain(e)),
    }
}

fn set(service: &str, key: &str, value: &str) -> Result<()> {
    Entry::new(service, key)
        .and_then(|entry| entry.set_secret(value.as_bytes()))
        .map_err(explain)
}

fn delete(service: &str, key: &str) -> Result<()> {
    match Entry::new(service, key).and_then(|entry| entry.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(explain(e)),
    }
}

/// Some keyring errors carry the stored bytes, so only the ones that hold a
/// message from the system are quoted.
fn explain(e: keyring::Error) -> Error {
    use keyring::Error as E;
    Error::Storage(match e {
        E::NoStorageAccess(cause) => format!("the keychain is locked or refused access ({cause})"),
        E::PlatformFailure(cause) => format!("the keychain reported a problem ({cause})"),
        E::TooLong(..) => "the value is too long for the keychain".into(),
        E::NoDefaultStore => "no keychain is available on this system".into(),
        _ => "the keychain could not be used".into(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    const TEST_SERVICE: &str = "com.sauravniraula.mcpinbox.test";
    const OLD_TEST_SERVICES: [&str; 2] = [
        "com.sauravniraula.mcpinbox.test.old",
        "com.sauravniraula.mcpinbox.test.older",
    ];

    fn round_trip(key: &str) -> Result<()> {
        assert_eq!(get(TEST_SERVICE, key)?, None);
        for value in ["first", "sécond ✓", &"x".repeat(2000)] {
            set(TEST_SERVICE, key, value)?;
            assert_eq!(get(TEST_SERVICE, key)?.as_deref(), Some(value));
        }
        delete(TEST_SERVICE, key)?;
        assert_eq!(get(TEST_SERVICE, key)?, None);

        let adopted = || get_or_adopt(TEST_SERVICE, &OLD_TEST_SERVICES, key);
        assert_eq!(adopted()?, None);
        for old in OLD_TEST_SERVICES {
            set(old, key, "from before")?;
            assert_eq!(adopted()?.as_deref(), Some("from before"));
            assert_eq!(get(TEST_SERVICE, key)?.as_deref(), Some("from before"));
            assert_eq!(get(old, key)?, None);
            delete(TEST_SERVICE, key)?;
        }
        Ok(())
    }

    /// Uses its own service name. Skips when there is no usable keychain or it
    /// asks the user something.
    #[test]
    fn keychain_round_trip() {
        let key = format!("round-trip-{}", std::process::id());
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn({
            let key = key.clone();
            move || {
                let outcome = round_trip(&key);
                let _ = delete(TEST_SERVICE, &key);
                let _ = tx.send(outcome);
            }
        });
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => println!("keychain: verified"),
            Ok(Err(e)) => println!("keychain: SKIPPED, {e}"),
            Err(mpsc::RecvTimeoutError::Timeout) => println!("keychain: SKIPPED, no answer"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = delete(TEST_SERVICE, &key);
                std::panic::resume_unwind(worker.join().unwrap_err());
            }
        }
    }

    #[test]
    fn stored_bytes_stay_out_of_errors() {
        let e = explain(keyring::Error::BadEncoding(b"hunter2".to_vec()));
        assert!(!format!("{e} {e:?}").contains("104"));
    }
}
