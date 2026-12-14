//! When a save falls back to the file, [`LayeredStore`] removes the keychain's
//! item only if this run read or wrote it and the file reads back the new
//! login. A later start that can read a kept item moves the login back into
//! the keychain.

use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex, Once};

use droppen_desktop_core::credentials::{Credential, FileStore, Found, KeyStore, LayeredStore, StoreError};

/// The keychain's item, and what the keychain lets the app do with it.
#[derive(Default)]
struct Item {
    value: Option<Credential>,
    /// Reads and writes fail, as on a locked keychain or one that refuses access.
    locked: bool,
    /// Writes fail; reads go through.
    refuses_writes: bool,
    /// Removing fails, and the item stays.
    refuses_deletes: bool,
    /// How often the app asked to remove the item.
    deletes: usize,
}

/// A keychain the test keeps a handle on. Removing works even when it is
/// locked, unless it `refuses_deletes`: the worst case, where an item the app
/// could not read is gone once it asks.
#[derive(Clone, Default)]
struct Keychain(Arc<Mutex<Item>>);

impl Keychain {
    fn holding(value: Option<Credential>) -> Self {
        let keychain = Self::default();
        keychain.change(|item| item.value = value);
        keychain
    }

    fn change(&self, change: impl FnOnce(&mut Item)) {
        change(&mut self.0.lock().expect("lock"));
    }

    fn value(&self) -> Option<Credential> {
        self.0.lock().expect("lock").value.clone()
    }

    fn deletes(&self) -> usize {
        self.0.lock().expect("lock").deletes
    }
}

impl KeyStore for Keychain {
    fn kind(&self) -> &'static str {
        "keychain"
    }

    fn load(&self) -> Result<Option<Credential>, StoreError> {
        let item = self.0.lock().expect("lock");
        if item.locked {
            return Err(StoreError("the keychain is locked".into()));
        }
        Ok(item.value.clone())
    }

    fn save(&self, credential: &Credential) -> Result<(), StoreError> {
        let mut item = self.0.lock().expect("lock");
        if item.locked || item.refuses_writes {
            return Err(StoreError("the keychain refused the write".into()));
        }
        item.value = Some(credential.clone());
        Ok(())
    }

    fn delete(&self) -> Result<(), StoreError> {
        let mut item = self.0.lock().expect("lock");
        item.deletes += 1;
        if item.refuses_deletes {
            return Err(StoreError("the keychain refused the removal".into()));
        }
        item.value = None;
        Ok(())
    }
}

/// What the file reads back after a save, when something else got at it.
enum ReadBack {
    /// Another login.
    Another,
    /// Nothing: the file is gone.
    Missing,
    /// An error.
    Error,
}

/// The real file, read back as [`ReadBack`] says.
struct Tampered {
    file: FileStore,
    read_back: ReadBack,
}

impl KeyStore for Tampered {
    fn kind(&self) -> &'static str {
        "file"
    }

    fn load(&self) -> Result<Option<Credential>, StoreError> {
        match self.read_back {
            ReadBack::Another => Ok(Some(login("someone-elses-password"))),
            ReadBack::Missing => Ok(None),
            ReadBack::Error => Err(StoreError("unreadable".into())),
        }
    }

    fn save(&self, credential: &Credential) -> Result<(), StoreError> {
        self.file.save(credential)
    }

    fn delete(&self) -> Result<(), StoreError> {
        self.file.delete()
    }
}

fn login(password: &str) -> Credential {
    Credential {
        username: "droppen-app".into(),
        password: password.into(),
    }
}

fn layered(keychain: &Keychain, file: &Path) -> LayeredStore {
    LayeredStore::new(Some(Box::new(keychain.clone())), Box::new(FileStore::new(file)))
}

thread_local! {
    static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Keeps each test thread's log lines apart.
struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        LINES.with(|lines| lines.borrow_mut().push(format!("{} {}", record.level(), record.args())));
    }

    fn flush(&self) {}
}

static CAPTURE: Capture = Capture;

/// What `run` logged on this thread.
fn logged(run: impl FnOnce()) -> Vec<String> {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&CAPTURE).expect("the only logger");
        log::set_max_level(log::LevelFilter::Trace);
    });
    LINES.with(|lines| lines.borrow_mut().clear());
    run();
    LINES.with(|lines| lines.take())
}

/// No line has a password in it, and none says a removal failed.
fn assert_quiet(lines: &[String], passwords: &[&str]) {
    for line in lines {
        for password in passwords {
            assert!(!line.contains(password), "a password in the log: {lines:?}");
        }
        assert!(!line.contains("could not remove"), "{lines:?}");
    }
}

fn says(lines: &[String], text: &str) -> bool {
    lines.iter().any(|line| line.contains(text))
}

#[test]
fn an_item_read_in_this_run_goes_once_the_file_holds_the_new_login() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let store = layered(&keychain, &file);
    let lines = logged(|| {
        assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    });
    assert_eq!((keychain.value(), keychain.deletes()), (None, 1), "removed, once");
    assert_eq!(FileStore::new(&file).load().expect("file"), Some(login("new-password")));
    assert_eq!(store.load(), (Some(login("new-password")), Found::Fallback));
    assert!(!says(&lines, "left"), "{lines:?}");
    assert_quiet(&lines, &["old-password", "new-password"]);
}

#[test]
fn an_item_written_in_this_run_goes_when_a_later_write_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(None);
    let store = layered(&keychain, &file);
    let lines = logged(|| {
        assert_eq!(store.load(), (None, Found::Nowhere));
        assert_eq!(store.save(&login("password-1")).expect("save"), "keychain");
        // Later in the same run the keychain refuses the next password (a
        // reset after the server refused the login): the item this run wrote
        // is the stale one now.
        keychain.change(|item| item.refuses_writes = true);
        assert_eq!(store.save(&login("password-2")).expect("save"), "file");
    });
    assert_eq!((keychain.value(), keychain.deletes()), (None, 1), "removed, once");
    assert_eq!(store.load(), (Some(login("password-2")), Found::Fallback));
    let next = layered(&keychain, &file);
    assert_eq!(
        next.load(),
        (Some(login("password-2")), Found::Fallback),
        "the next start reads the new login"
    );
    assert!(!says(&lines, "left"), "{lines:?}");
    assert_quiet(&lines, &["password-1", "password-2"]);
}

#[test]
fn an_item_removed_in_this_run_is_not_removed_again() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let store = layered(&keychain, &file);
    assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
    assert_eq!(store.save(&login("password-2")).expect("save"), "file");
    assert_eq!(keychain.deletes(), 1);
    // Something else puts an item there; this run neither read nor wrote it.
    keychain.change(|item| item.value = Some(login("someone-elses-password")));
    let lines = logged(|| assert_eq!(store.save(&login("password-3")).expect("save"), "file"));
    assert_eq!(
        (keychain.value(), keychain.deletes()),
        (Some(login("someone-elses-password")), 1),
        "not removed a second time"
    );
    assert!(
        says(&lines, "INFO left any keychain credential where it is: this run knows of none there"),
        "{lines:?}"
    );
    assert_quiet(&lines, &["old-password", "password-2", "password-3", "someone-elses-password"]);
}

#[test]
fn an_item_a_later_load_finds_gone_is_not_known_any_more() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let store = layered(&keychain, &file);
    assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
    // The item goes, then something else puts one there.
    keychain.change(|item| item.value = None);
    assert_eq!(store.load(), (None, Found::Nowhere));
    keychain.change(|item| item.value = Some(login("someone-elses-password")));
    assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("someone-elses-password")), 0));
}

#[test]
fn an_item_a_locked_keychain_would_not_give_up_stays() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.locked = true);
    let store = layered(&keychain, &file);
    let lines = logged(|| {
        assert_eq!(store.load(), (None, Found::Nowhere));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
        // A second save in the same run (a password reset) is no different:
        // the keychain was neither read nor written.
        assert_eq!(store.save(&login("newer-password")).expect("save"), "file");
    });
    assert_eq!(keychain.deletes(), 0, "never asked to remove it");
    assert_eq!(
        store.load(),
        (Some(login("newer-password")), Found::Fallback),
        "this run signs in from the file"
    );
    keychain.change(|item| item.locked = false);
    assert_eq!(keychain.value(), Some(login("old-password")), "the item is still there");
    assert!(
        says(&lines, "INFO left any keychain credential where it is: this run knows of none there"),
        "{lines:?}"
    );
    assert_quiet(&lines, &["old-password", "new-password", "newer-password"]);
}

#[test]
fn an_empty_keychain_is_not_asked_to_remove_anything() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(None);
    keychain.change(|item| item.refuses_writes = true);
    let store = layered(&keychain, &file);
    let lines = logged(|| {
        assert_eq!(store.load(), (None, Found::Nowhere));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    });
    assert_eq!(keychain.deletes(), 0);
    assert_eq!(store.load(), (Some(login("new-password")), Found::Fallback));
    assert!(says(&lines, "this run knows of none there"), "{lines:?}");
    assert_quiet(&lines, &["new-password"]);
}

#[test]
fn a_save_before_any_load_leaves_the_item_alone() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let store = layered(&keychain, &file);
    assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("old-password")), 0));
}

#[test]
fn an_item_stays_when_the_file_reads_back_another_login() {
    let root = tempfile::tempdir().expect("tempdir");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let file = Tampered {
        file: FileStore::new(root.path().join("credentials.json")),
        read_back: ReadBack::Another,
    };
    let store = LayeredStore::new(Some(Box::new(keychain.clone())), Box::new(file));
    let lines = logged(|| {
        assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    });
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("old-password")), 0));
    assert!(
        says(
            &lines,
            "WARN left the old keychain credential where it is: the file does not read back as written"
        ),
        "{lines:?}"
    );
    assert_quiet(&lines, &["old-password", "new-password", "someone-elses-password"]);
}

#[test]
fn an_item_stays_when_the_file_is_gone_on_reading_back() {
    let root = tempfile::tempdir().expect("tempdir");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let file = Tampered {
        file: FileStore::new(root.path().join("credentials.json")),
        read_back: ReadBack::Missing,
    };
    let store = LayeredStore::new(Some(Box::new(keychain.clone())), Box::new(file));
    let lines = logged(|| {
        assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    });
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("old-password")), 0));
    assert!(
        says(
            &lines,
            "WARN left the old keychain credential where it is: the file does not read back as written"
        ),
        "{lines:?}"
    );
    assert_quiet(&lines, &["old-password", "new-password"]);
}

#[test]
fn an_item_stays_when_the_file_cannot_be_read_back() {
    let root = tempfile::tempdir().expect("tempdir");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| item.refuses_writes = true);
    let file = Tampered {
        file: FileStore::new(root.path().join("credentials.json")),
        read_back: ReadBack::Error,
    };
    let store = LayeredStore::new(Some(Box::new(keychain.clone())), Box::new(file));
    let lines = logged(|| {
        assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
        assert_eq!(store.save(&login("new-password")).expect("save"), "file");
    });
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("old-password")), 0));
    assert!(
        says(
            &lines,
            "WARN left the old keychain credential where it is: cannot read the file back: unreadable"
        ),
        "{lines:?}"
    );
    assert_quiet(&lines, &["old-password", "new-password"]);
}

#[test]
fn a_removal_the_keychain_refuses_is_logged_and_tried_again() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));
    keychain.change(|item| {
        item.refuses_writes = true;
        item.refuses_deletes = true;
    });
    let store = layered(&keychain, &file);
    let lines = logged(|| {
        assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
        assert_eq!(
            store.save(&login("new-password")).expect("save"),
            "file",
            "the login is kept all the same"
        );
    });
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("old-password")), 1));
    assert_eq!(FileStore::new(&file).load().expect("file"), Some(login("new-password")));
    assert!(
        says(
            &lines,
            "WARN could not remove the old keychain credential, which is read first: the keychain refused the removal"
        ),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("old-password") || line.contains("new-password")),
        "{lines:?}"
    );
    // Still the app's item, so the next save that falls back tries again.
    keychain.change(|item| item.refuses_deletes = false);
    assert_eq!(store.save(&login("newer-password")).expect("save"), "file");
    assert_eq!((keychain.value(), keychain.deletes()), (None, 2));
}

#[test]
fn a_keychain_that_takes_the_login_holds_it_alone() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    FileStore::new(&file).save(&login("file-password")).expect("seed the file");
    let keychain = Keychain::holding(Some(login("old-password")));
    let store = layered(&keychain, &file);
    assert_eq!(store.load(), (Some(login("old-password")), Found::Primary));
    assert_eq!(store.save(&login("new-password")).expect("save"), "keychain");
    assert_eq!((keychain.value(), keychain.deletes()), (Some(login("new-password")), 0));
    assert!(!file.exists(), "the file copy is removed");
}

#[test]
fn a_start_with_the_keychain_unlocked_again_moves_the_login_back() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));

    // A start with the keychain locked: no stored login it can read, so the
    // app sets a new password, and only the file takes it.
    keychain.change(|item| item.locked = true);
    let first = layered(&keychain, &file);
    assert_eq!(first.load(), (None, Found::Nowhere));
    assert_eq!(first.save(&login("password-2")).expect("save"), "file");
    assert_eq!(first.load(), (Some(login("password-2")), Found::Fallback), "it signs in from the file");

    // The next start, unlocked: the keychain is read first, and its item is
    // the stale login. The server refuses it; the app restarts the server
    // once, is refused again and sets a new password, which it saves.
    keychain.change(|item| item.locked = false);
    let second = layered(&keychain, &file);
    assert_eq!(second.load(), (Some(login("old-password")), Found::Primary));
    assert_eq!(second.save(&login("password-3")).expect("save"), "keychain");
    assert!(!file.exists(), "no copy left in the file");
    assert_eq!(second.load(), (Some(login("password-3")), Found::Primary));

    let third = layered(&keychain, &file);
    assert_eq!(third.load(), (Some(login("password-3")), Found::Primary));
    assert_eq!(keychain.deletes(), 0);
}

#[test]
fn a_start_whose_keychain_reads_but_will_not_write_drops_the_stale_item() {
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join("credentials.json");
    let keychain = Keychain::holding(Some(login("old-password")));

    keychain.change(|item| item.locked = true);
    let first = layered(&keychain, &file);
    assert_eq!(first.load(), (None, Found::Nowhere));
    assert_eq!(first.save(&login("password-2")).expect("save"), "file");

    // Readable again but still refusing writes: the new password goes to the
    // file, and the stale item, read in this run, is removed.
    keychain.change(|item| {
        item.locked = false;
        item.refuses_writes = true;
    });
    let second = layered(&keychain, &file);
    assert_eq!(second.load(), (Some(login("old-password")), Found::Primary));
    assert_eq!(second.save(&login("password-3")).expect("save"), "file");
    assert_eq!((keychain.value(), keychain.deletes()), (None, 1));

    let third = layered(&keychain, &file);
    assert_eq!(
        third.load(),
        (Some(login("password-3")), Found::Fallback),
        "the new login, not the stale one"
    );
}
