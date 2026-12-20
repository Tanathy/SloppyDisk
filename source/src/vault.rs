//! The one encrypted vault (`config/secrets.vault`) of every extension's secrets.
//! Only the app reads and writes the file: each extension library gets a handle
//! bound to its own id (`sc_api::vault()`), and through it no other's section.
//! Encryption: DPAPI, or the master password set in Preferences (`sc_vault`).

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

enum Content {
    Unread,
    /// Master password not given yet.
    Locked,
    Open(BTreeMap<String, String>),
}

struct Store {
    content: Content,
    master: Option<String>,
    /// An extension met the lock: the app shows its prompt.
    ask: bool,
    /// The prompt was cancelled: no new one until an extension asks for it.
    dismissed: bool,
}

static STORE: Mutex<Store> = Mutex::new(Store { content: Content::Unread, master: None, ask: false, dismissed: false });

/// Vaults of their own the extensions kept before this one: moved in, then removed.
const OLD: [(&str, &str); 2] = [("remote", "remote.vault"), ("apitest", "apitest.vault")];

fn path() -> PathBuf {
    crate::util::config_file("secrets.vault")
}

fn lock() -> std::sync::MutexGuard<'static, Store> {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(s.content, Content::Unread) {
        s.content = match sc_vault::read(&path()) {
            // Not made yet, but an old one is behind a master password: that opens both.
            Ok(sc_vault::Opened::Missing) if old_locked().next().is_some() => Content::Locked,
            Ok(sc_vault::Opened::Missing) => Content::Open(BTreeMap::new()),
            Ok(sc_vault::Opened::Plain(t)) => Content::Open(parse(&t)),
            Ok(sc_vault::Opened::Locked) => Content::Locked,
            // Unreadable: kept as it is (never overwritten with an empty vault).
            Err(_) => Content::Locked,
        };
        s.adopt_old();
    }
    s
}

fn old_locked() -> impl Iterator<Item = PathBuf> {
    OLD.iter().map(|(_, f)| crate::util::config_file(f)).filter(|f| matches!(sc_vault::read(f), Ok(sc_vault::Opened::Locked)))
}

fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (id, hex) = l.split_once(' ')?;
            Some((id.to_string(), String::from_utf8(sc_vault::unhex(hex)?).ok()?))
        })
        .collect()
}

fn serialize(m: &BTreeMap<String, String>) -> String {
    m.iter().map(|(id, t)| format!("{id} {}\n", sc_vault::hex(t.as_bytes()))).collect()
}

impl Store {
    fn save(&self) -> io::Result<()> {
        let Content::Open(m) = &self.content else {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, crate::i18n::tr("vault_locked")));
        };
        sc_vault::write(&path(), &serialize(m), self.master.as_deref())
    }

    /// Moves the old per-extension vaults in; a master-password one needs the same password.
    fn adopt_old(&mut self) {
        let Content::Open(m) = &mut self.content else { return };
        let mut moved = Vec::new();
        for (id, file) in OLD {
            let old = crate::util::config_file(file);
            let text = match sc_vault::read(&old) {
                Ok(sc_vault::Opened::Plain(t)) => t,
                Ok(sc_vault::Opened::Locked) => match self.master.as_deref().map(|pw| sc_vault::unlock(&old, pw)) {
                    Some(Ok(t)) => t,
                    _ => continue,
                },
                _ => continue,
            };
            if !m.contains_key(id) {
                m.insert(id.to_string(), text);
            }
            moved.push(old);
        }
        if !moved.is_empty() && self.save().is_ok() {
            for f in moved {
                let _ = std::fs::remove_file(f);
            }
        }
    }
}

/// (locked, master password in use).
pub fn state() -> (bool, bool) {
    let s = lock();
    (matches!(s.content, Content::Locked), s.master.is_some())
}

/// Opens a master-password vault; Err: the translated reason.
pub fn unlock(pw: &str) -> Result<(), String> {
    let mut s = lock();
    let text = if path().exists() {
        sc_vault::unlock(&path(), pw).map_err(|e| reason(&e))?
    } else {
        for f in old_locked() {
            sc_vault::unlock(&f, pw).map_err(|e| reason(&e))?;
        }
        String::new()
    };
    s.content = Content::Open(parse(&text));
    s.master = Some(pw.to_string());
    s.dismissed = false;
    s.adopt_old();
    // Re-keyed at once: a fresh salt and nonce after every use.
    s.save().map_err(|e| reason(&e))?;
    crate::plugin::notify();
    Ok(())
}

/// A master password (Some) or DPAPI (None) from now on; written at once.
pub fn set_master(pw: Option<String>) -> Result<(), String> {
    let mut s = lock();
    let old = std::mem::replace(&mut s.master, pw);
    let r = s.save();
    if r.is_err() {
        s.master = old;
    }
    r.map_err(|e| reason(&e))
}

/// An extension waits for the password: the app shows its prompt once.
pub fn take_ask() -> bool {
    // Tests run apps side by side: only the one testing the vault takes the prompt.
    #[cfg(test)]
    if !PROMPTS.with(|p| p.get()) {
        return false;
    }
    std::mem::take(&mut lock().ask)
}

#[cfg(test)]
thread_local! {
    pub static PROMPTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The prompt again (Preferences → Unlock).
pub fn ask() {
    let mut s = lock();
    s.dismissed = false;
    s.ask = true;
}

pub fn dismiss() {
    lock().dismissed = true;
}

fn reason(e: &io::Error) -> String {
    use crate::i18n::tr;
    match sc_vault::fail_of(e) {
        Some(sc_vault::Fail::WrongPassword) => tr("vault_wrong_password").into(),
        Some(sc_vault::Fail::NeedMaster) => tr("vault_need_master").into(),
        Some(sc_vault::Fail::Damaged) => tr("vault_damaged").into(),
        None => e.to_string(),
    }
}

/// One extension's handle: its id is fixed when the library is loaded.
pub struct Scoped(pub String);

impl sc_api::Vault for Scoped {
    fn read(&self) -> Result<Option<String>, sc_api::VaultLocked> {
        let mut s = lock();
        match &s.content {
            Content::Open(m) => Ok(m.get(&self.0).cloned()),
            _ => {
                if !s.dismissed && !s.ask {
                    s.ask = true;
                    crate::plugin::notify();
                }
                Err(sc_api::VaultLocked)
            }
        }
    }

    fn write(&self, text: &str) -> io::Result<()> {
        let mut s = lock();
        let Content::Open(m) = &mut s.content else {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, crate::i18n::tr("vault_locked")));
        };
        if text.is_empty() {
            m.remove(&self.0);
        } else {
            m.insert(self.0.clone(), text.to_string());
        }
        s.save()
    }

    fn ask_unlock(&self) {
        ask();
        crate::plugin::notify();
    }
}

/// Forgets what was read, as at a new start.
#[cfg(test)]
pub fn reset() {
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = Store { content: Content::Unread, master: None, ask: false, dismissed: false };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_round_trip() {
        let mut m = BTreeMap::new();
        m.insert("remote".to_string(), "a b\nc".to_string());
        m.insert("apitest".to_string(), "{\"x\":1}".to_string());
        assert_eq!(parse(&serialize(&m)), m);
    }
}
