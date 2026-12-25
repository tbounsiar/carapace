use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::*;
use crate::config::EnvironmentKind;
use crate::config::model::{RequestBody, RequestDefinition};
use crate::http::{
    BodyView, EnvironmentRef, HttpError, HttpResult, MASK, Redirect, Sent, SentHeader, Sizes,
    ViaRef,
};
use crate::secrets::MemoryBackend;

const R1: &str = "11111111-1111-4111-8111-111111111111";
const R2: &str = "22222222-2222-4222-8222-222222222222";
const PASSWORD: &str = "literal-pa55word";
const COOKIE: &str = "sid=cookie-value-91c2";
const URL: &str = "https://api.example.test/users/42";
const BODY: &str = "response-body-7d1e";

struct World {
    dir: tempfile::TempDir,
    keychain: Arc<MemoryBackend>,
    secrets: SecretStore,
    history: Arc<History>,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, keychain) = MemoryBackend::store();
    let history = Arc::new(History::new(dir.path(), secrets.clone()));
    World {
        dir,
        keychain,
        secrets,
        history,
    }
}

impl World {
    /// Another run of the app, on the same folder and keychain.
    fn restarted(&self) -> History {
        let mut h = History::new(self.dir.path(), self.secrets.clone());
        h.busy_timeout = Duration::from_millis(50);
        h
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join(FILE_NAME)
    }

    /// Every byte of the history's files.
    fn bytes(&self) -> Vec<u8> {
        SIDE_FILES
            .iter()
            .chain([&FILE_NAME])
            .filter_map(|n| fs::read(self.dir.path().join(n)).ok())
            .flatten()
            .collect()
    }

    fn sql(&self, sql: &str) {
        Connection::open(self.file())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn key_account(&self) -> String {
        let accounts = self.keychain.accounts();
        assert_eq!(accounts.len(), 1, "{accounts:?}");
        accounts[0].clone()
    }
}

fn sent() -> Sent {
    Sent {
        method: "POST".into(),
        url: URL.into(),
        headers: vec![SentHeader {
            name: "Authorization".into(),
            value: format!("Bearer {MASK}"),
            automatic: false,
        }],
        body_preview: Some(format!("{{\"password\":\"{PASSWORD}\"}}")),
        secrets: Vec::new(),
    }
}

fn definition() -> RequestDefinition {
    RequestDefinition {
        url: URL.into(),
        body: RequestBody::Json {
            text: format!("{{\"password\":\"{PASSWORD}\"}}"),
        },
        ..RequestDefinition::default()
    }
}

fn response(body: BodyView) -> HttpResult {
    HttpResult {
        response_id: "x".into(),
        status: 200,
        reason: "OK".into(),
        http_version: "HTTP/1.1".into(),
        duration_ms: 12,
        sizes: Sizes {
            headers: 10,
            body: 5,
            received: 5,
        },
        headers: vec![
            ("set-cookie".into(), COOKIE.into()),
            ("location".into(), format!("{URL}?code=one-time&page=2")),
            ("content-type".into(), "application/json".into()),
        ],
        body,
        redacted_names: vec!["tok".into()],
        sent: sent(),
        redirects: vec![Redirect {
            status: 302,
            url: format!("{URL}?token=in-redirect"),
        }],
        dropped_auth_hosts: Vec::new(),
        redirect_held: None,
        environment: None,
        via: None,
    }
}

fn text_body(text: String, content_type: &str) -> BodyView {
    let len = text.len() as u64;
    BodyView::Text {
        text,
        content_type: Some(content_type.into()),
        shown_bytes: len,
        total_bytes: len,
        truncated: false,
        stopped_at_cap: false,
    }
}

fn entry_of(
    request: &str,
    at: i64,
    result: Result<HttpResult, HttpError>,
    with_body: bool,
) -> NewEntry {
    let attempt = Attempt {
        at,
        duration_ms: 12,
        sent: sent(),
        result,
    };
    let environment = EnvironmentRef {
        id: "e".into(),
        name: "Prod".into(),
        kind: EnvironmentKind::Production,
    };
    let via = ViaRef {
        id: "h".into(),
        name: "web-1".into(),
    };
    NewEntry::new(
        request,
        &definition(),
        &attempt,
        Some(&environment),
        Some(&via),
        with_body,
    )
}

fn entry(request: &str, at: i64) -> NewEntry {
    let body = text_body(BODY.into(), "application/json");
    entry_of(request, at, Ok(response(body)), true)
}

fn times(h: &History, request: &str) -> Vec<i64> {
    h.list(request).unwrap().iter().map(|r| r.at).collect()
}

#[test]
fn an_entry_is_read_back_after_a_restart() {
    let w = world();
    assert_eq!(w.history.list(R1), Ok(vec![]));
    assert_eq!(w.history.usage(), Ok(Usage::default()));
    assert!(!w.file().exists(), "reading creates nothing");
    let new = entry(R1, 7);
    w.history.record(&new).unwrap();
    let h = w.restarted();
    let rows = h.list(R1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].at, 7);
    assert_eq!(rows[0].summary.as_ref(), Some(&new.summary));
    let detail = h.detail(&rows[0].id).unwrap();
    assert_eq!(detail, new.detail);
    assert_eq!(detail.definition, definition());
    assert_eq!(h.usage().unwrap().entries, 1);
}

#[test]
fn nothing_readable_reaches_the_disk() {
    let w = world();
    for at in 0..3 {
        w.history.record(&entry(R1, at)).unwrap();
    }
    let failed = HttpError::Timeout(30);
    w.history
        .record(&entry_of(R2, 9, Err(failed), true))
        .unwrap();
    let id = w.history.list(R1).unwrap()[0].id.clone();
    w.history.delete(&id).unwrap();
    let key = w.keychain.raw(&w.key_account()).unwrap();
    let raw_key = data_encoding::BASE64.decode(key.as_bytes()).unwrap();
    let bytes = w.bytes();
    assert!(bytes.windows(R1.len()).any(|b| b == R1.as_bytes()));
    for needle in [
        PASSWORD.as_bytes(),
        COOKIE.as_bytes(),
        b"cookie-value",
        URL.as_bytes(),
        b"api.example.test",
        BODY.as_bytes(),
        b"Prod",
        b"web-1",
        key.as_bytes(),
        &raw_key,
    ] {
        assert!(
            !bytes.windows(needle.len()).any(|b| b == needle),
            "{}",
            String::from_utf8_lossy(needle)
        );
    }
}

#[test]
fn deleted_contents_are_overwritten() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    w.history.record(&entry(R2, 2)).unwrap();
    let blob: Vec<u8> = Connection::open(w.file())
        .unwrap()
        .query_row(
            "SELECT summary FROM entry WHERE request_id = ?1",
            [R1],
            |r| r.get(0),
        )
        .unwrap();
    let has = |w: &World| w.bytes().windows(40).any(|b| b == &blob[..40]);
    assert!(has(&w));
    w.history.forget(&[R1.to_owned()]).unwrap();
    assert!(!has(&w));
    assert_eq!(times(&w.history, R2), [2]);
}

#[test]
fn only_what_the_setting_allows_is_kept_of_a_response() {
    let kept = |body, with_body| {
        entry_of(R1, 1, Ok(response(body)), with_body)
            .detail
            .response
            .unwrap()
    };
    let text = || text_body(BODY.into(), "application/json");
    assert_eq!(kept(text(), false).body, StoredBody::Off);
    let r = kept(text(), true);
    assert!(matches!(&r.body, StoredBody::Text { text, cut: false, .. } if text == BODY));
    assert!(r.headers_masked);
    assert_eq!(r.headers[0].1, MASK);
    assert_eq!(r.headers[1].1, format!("{URL}?code={MASK}&page=2"));
    assert_eq!(r.headers[2].1, "application/json");
    assert_eq!(r.redirects[0].url, format!("{URL}?token={MASK}"));

    let long = "é".repeat(2 * 1024 * 1024);
    let StoredBody::Text {
        text,
        stored_bytes,
        total_bytes,
        cut,
        ..
    } = kept(text_body(format!("a{long}"), "application/json"), true).body
    else {
        panic!("no text");
    };
    assert_eq!(text.len(), MAX_STORED_BODY - 1, "cut between characters");
    assert_eq!(
        (stored_bytes, total_bytes, cut),
        (text.len() as u64, 4 * 1024 * 1024 + 1, true)
    );

    let binary = BodyView::Binary {
        content_type: Some("image/png".into()),
        total_bytes: 9,
        stopped_at_cap: false,
    };
    assert!(matches!(
        kept(binary, true).body,
        StoredBody::Binary { total_bytes: 9, .. }
    ));
    assert_eq!(kept(BodyView::Empty, false).body, StoredBody::Empty);
}

#[test]
fn the_oldest_go_first_within_each_limit() {
    let w = world();
    let mut h = w.restarted();
    h.limits.per_request = 3;
    h.limits.entries = 5;
    for at in 1..=4 {
        h.record(&entry(R1, at)).unwrap();
    }
    assert_eq!(times(&h, R1), [4, 3, 2]);
    for at in 5..=7 {
        h.record(&entry(R2, at)).unwrap();
    }
    assert_eq!(times(&h, R2), [7, 6, 5]);
    assert_eq!(times(&h, R1), [4, 3], "2,000 in all");
    let one = h.usage().unwrap().bytes / 5;
    h.limits.bytes = one * 3 + one / 2;
    h.record(&entry(R2, 8)).unwrap();
    assert_eq!(times(&h, R2), [8, 7, 6]);
    assert_eq!(times(&h, R1), Vec::<i64>::new(), "100 MB in all");
    assert!(h.usage().unwrap().bytes <= h.limits.bytes);
}

#[test]
fn the_real_limits_are_those_of_the_docs() {
    let w = world();
    for at in 0..=50 {
        w.history.record(&entry(R1, at)).unwrap();
    }
    let kept = times(&w.history, R1);
    assert_eq!((kept.len(), kept[0], kept[49]), (50, 50, 1));
    assert_eq!((MAX_ENTRIES, MAX_BYTES), (2_000, 104_857_600));
}

#[test]
fn deletes_remove_what_they_say_and_nothing_else() {
    let w = world();
    let h = &w.history;
    for at in 1..=3 {
        h.record(&entry(R1, at)).unwrap();
        h.record(&entry(R2, at)).unwrap();
    }
    assert_eq!(h.count(&[R1.into(), R2.into()]), Ok(6));
    let second = h.list(R1).unwrap()[1].id.clone();
    h.delete(&second).unwrap();
    assert_eq!(times(h, R1), [3, 1]);
    assert_eq!(h.detail(&second), Err(HistoryError::NotFound));
    h.forget(&[R1.to_owned()]).unwrap();
    assert_eq!(
        (h.count(&[R1.into()]), times(h, R2)),
        (Ok(0), vec![3, 2, 1])
    );
    let before = fs::metadata(w.file()).unwrap().len();
    h.clear_all().unwrap();
    assert_eq!(h.usage().unwrap().entries, 0);
    assert!(fs::metadata(w.file()).unwrap().len() < before);
    h.record(&entry(R1, 9)).unwrap();
    assert_eq!(times(&w.restarted(), R1), [9]);
}

#[test]
fn a_read_during_the_first_recording_is_not_a_damaged_file() {
    for _ in 0..60 {
        let w = world();
        let reader = w.history.clone();
        std::thread::scope(|s| {
            let reading = s.spawn(move || while reader.list(R1).unwrap().is_empty() {});
            w.history.record(&entry(R1, 1)).unwrap();
            reading.join().unwrap();
        });
    }
}

#[test]
fn the_requests_are_known_only_from_a_data_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::config::ConfigStore::new(dir.path().to_path_buf());
    assert_eq!(store.request_ids().unwrap(), None);
    store.create_project("Shop").unwrap();
    assert_eq!(store.request_ids().unwrap(), Some(HashSet::new()));
    fs::write(dir.path().join("data.json"), "{").unwrap();
    assert!(store.request_ids().is_err());
}

#[cfg(unix)]
#[test]
fn a_data_file_whose_target_is_away_does_not_mean_no_requests() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::config::ConfigStore::new(dir.path().to_path_buf());
    std::os::unix::fs::symlink(dir.path().join("unmounted"), dir.path().join("data.json")).unwrap();
    assert_eq!(store.request_ids().unwrap(), None);
}

#[test]
fn orphans_go_only_when_the_requests_are_known() {
    let w = world();
    let h = &w.history;
    h.record(&entry(R1, 1)).unwrap();
    h.record(&entry(R2, 2)).unwrap();
    h.forget_orphans(|| None).unwrap();
    assert_eq!(h.usage().unwrap().entries, 2);
    h.forget_orphans(|| Some([R2.to_owned()].into())).unwrap();
    assert_eq!((times(h, R1), times(h, R2)), (vec![], vec![2]));
}

#[test]
fn without_a_keychain_nothing_is_written_and_nothing_is_lost() {
    let w = world();
    w.keychain.set_failing(true);
    assert_eq!(w.history.record(&entry(R1, 1)), Err(HistoryError::Locked));
    assert_eq!(w.history.usage().unwrap().entries, 0);
    w.keychain.set_failing(false);
    w.history.record(&entry(R1, 2)).unwrap();
    w.keychain.set_failing(true);
    let h = w.restarted();
    assert_eq!(h.list(R1), Err(HistoryError::Locked));
    assert_eq!(h.record(&entry(R1, 3)), Err(HistoryError::Locked));
    assert_eq!(h.start_new(), Err(HistoryError::Locked));
    w.keychain.set_failing(false);
    assert_eq!(times(&h, R1), [2]);
}

#[test]
fn a_keychain_that_keeps_nothing_records_nothing() {
    struct Forgetful;
    impl crate::secrets::SecretBackend for Forgetful {
        fn get(&self, _: &str) -> Result<Option<secrecy::SecretString>, SecretError> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &secrecy::SecretString) -> Result<(), SecretError> {
            Ok(())
        }
        fn delete(&self, _: &str) -> Result<(), SecretError> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let h = History::new(dir.path(), SecretStore::new(Arc::new(Forgetful)));
    assert_eq!(h.record(&entry(R1, 1)), Err(HistoryError::Locked));
    assert_eq!(h.usage().unwrap().entries, 0);
}

#[test]
fn no_new_key_while_entries_exist() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    let account = w.key_account();
    let key = w.keychain.raw(&account).unwrap();
    let other = Cipher::generate().unwrap().1;
    use secrecy::ExposeSecret as _;
    for (now, what) in [
        (None, "gone"),
        (Some(other.expose_secret()), "another key"),
        (Some("junk"), "not a key"),
    ] {
        match now {
            Some(text) => w.keychain.put_raw(&account, text),
            None => {
                let store_id = account.split('/').nth(1).unwrap();
                let key = HistoryKey::new(store_id).unwrap();
                w.secrets.delete_history_key(&key).unwrap();
            }
        }
        let h = w.restarted();
        let before = fs::read(w.file()).unwrap();
        assert_eq!(h.list(R1), Err(HistoryError::NoKey), "{what}");
        assert_eq!(h.record(&entry(R1, 2)), Err(HistoryError::NoKey), "{what}");
        assert_eq!(fs::read(w.file()).unwrap(), before, "{what}");
        assert!(w.keychain.accounts().len() <= 1, "{what}");
    }
    w.keychain.put_raw(&account, &key);
    assert_eq!(times(&w.restarted(), R1), [1]);

    // The key gone for good: only a new history, which the user asks for, records again.
    w.keychain.put_raw(&account, "junk");
    let h = w.restarted();
    h.start_new().unwrap();
    assert!(!w.file().exists());
    h.record(&entry(R1, 5)).unwrap();
    assert_eq!(times(&h, R1), [5]);
}

#[test]
fn an_empty_history_without_its_key_gets_a_new_one_that_other_apps_notice() {
    let w = world();
    let other_app = w.restarted();
    w.history.record(&entry(R1, 1)).unwrap();
    assert_eq!(times(&other_app, R1), [1]);
    w.history.clear_all().unwrap();
    w.keychain.put_raw(&w.key_account(), "junk");
    let h = w.restarted();
    h.record(&entry(R1, 2)).unwrap();
    // `other_app` still has the first key in memory.
    other_app.record(&entry(R1, 3)).unwrap();
    assert_eq!(times(&w.restarted(), R1), [3, 2]);
    assert!(
        w.restarted()
            .list(R1)
            .unwrap()
            .iter()
            .all(|r| r.summary.is_some())
    );
}

#[test]
fn a_damaged_file_is_kept_until_the_user_starts_a_new_one() {
    let w = world();
    fs::write(w.file(), b"this is not a database, whatever its name says").unwrap();
    let h = &w.history;
    assert_eq!(h.list(R1), Err(HistoryError::Damaged));
    assert_eq!(h.usage(), Err(HistoryError::Damaged));
    assert_eq!(h.record(&entry(R1, 1)), Err(HistoryError::Damaged));
    assert!(fs::read(w.file()).unwrap().starts_with(b"this is not"));
    h.start_new().unwrap();
    h.record(&entry(R1, 2)).unwrap();
    assert_eq!(times(h, R1), [2]);
}

#[test]
fn a_database_that_is_not_a_history_is_left_alone() {
    let w = world();
    w.sql("CREATE TABLE theirs (a)");
    assert_eq!(w.history.list(R1), Err(HistoryError::Damaged));
    assert_eq!(w.history.record(&entry(R1, 1)), Err(HistoryError::Damaged));
}

#[test]
fn a_readable_history_is_never_replaced() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    w.history.start_new().unwrap();
    assert_eq!(times(&w.history, R1), [1]);
    w.sql("PRAGMA user_version = 2");
    for result in [
        w.history.list(R1).map(|_| ()),
        w.history.record(&entry(R1, 2)),
        w.history.start_new(),
        w.history.clear_all(),
        w.history.usage().map(|_| ()),
    ] {
        assert_eq!(result, Err(HistoryError::Newer));
    }
    w.sql("PRAGMA user_version = 1");
    assert_eq!(times(&w.history, R1), [1]);
}

#[test]
fn an_entry_that_does_not_open_leaves_the_others_readable() {
    let w = world();
    for at in 1..=3 {
        w.history.record(&entry(R1, at)).unwrap();
    }
    // The contents of one entry copied over another's.
    w.sql(
        "UPDATE entry SET summary = (SELECT summary FROM entry WHERE at = 1),
                          detail = (SELECT detail FROM entry WHERE at = 1) WHERE at = 2",
    );
    let rows = w.history.list(R1).unwrap();
    let readable: Vec<bool> = rows.iter().map(|r| r.summary.is_some()).collect();
    assert_eq!(readable, [true, false, true]);
    assert_eq!(w.history.detail(&rows[1].id), Err(HistoryError::Unreadable));
    w.history.delete(&rows[1].id).unwrap();
    assert_eq!(times(&w.history, R1), [3, 1]);
}

#[test]
fn a_file_another_app_holds_is_busy_then_free() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    let h = w.restarted();
    let holder = Connection::open(w.file()).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert_eq!(h.list(R1), Err(HistoryError::Busy));
    assert_eq!(h.record(&entry(R1, 2)), Err(HistoryError::Busy));
    assert_eq!(h.start_new(), Err(HistoryError::Busy));
    holder.execute_batch("COMMIT").unwrap();
    assert_eq!(times(&h, R1), [1]);
}

#[test]
fn two_apps_write_at_the_same_time() {
    let w = world();
    let apps: Vec<_> = [R1, R2]
        .into_iter()
        .map(|request| {
            let h = History::new(w.dir.path(), w.secrets.clone());
            std::thread::spawn(move || {
                for at in 0..20 {
                    h.record(&entry(request, at)).unwrap();
                }
            })
        })
        .collect();
    for app in apps {
        app.join().unwrap();
    }
    assert_eq!(w.keychain.accounts().len(), 1, "one key for both");
    let h = w.restarted();
    for request in [R1, R2] {
        let rows = h.list(request).unwrap();
        assert_eq!(rows.len(), 20);
        assert!(rows.iter().all(|r| r.summary.is_some()));
    }
}

#[test]
fn the_files_are_owner_only() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    for name in [FILE_NAME, SIDE_FILES[0]] {
        let file = fs::File::open(w.dir.path().join(name)).unwrap();
        assert!(fsutil::is_owner_only(&file), "{name}");
    }
    let names: Vec<_> = fs::read_dir(w.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(
        fs::metadata(w.dir.path().join(SIDE_FILES[0]))
            .unwrap()
            .len(),
        0
    );
}

#[cfg(windows)]
#[test]
fn a_file_copied_with_a_wide_acl_is_tightened() {
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    let bytes = fs::read(w.file()).unwrap();
    fs::remove_file(w.file()).unwrap();
    let mut wide = fsutil::create_wide_for_tests(&w.file()).unwrap();
    std::io::Write::write_all(&mut wide, &bytes).unwrap();
    drop(wide);
    assert_eq!(times(&w.history, R1), [1]);
    assert!(fsutil::is_owner_only(&fs::File::open(w.file()).unwrap()));
}

#[cfg(unix)]
#[test]
fn a_file_with_a_wide_mode_is_tightened_and_a_link_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let w = world();
    w.history.record(&entry(R1, 1)).unwrap();
    fs::set_permissions(w.file(), fs::Permissions::from_mode(0o644)).unwrap();
    w.history.record(&entry(R1, 2)).unwrap();
    assert_eq!(
        fs::metadata(w.file()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let elsewhere = w.dir.path().join("elsewhere");
    fs::rename(w.file(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, w.file()).unwrap();
    assert_eq!(w.history.record(&entry(R1, 3)), Err(HistoryError::Damaged));
}

#[tokio::test]
async fn a_recording_runs_off_the_send_and_is_refused_for_a_deleted_request() {
    let w = world();
    let done = w.history.submit(entry(R1, 1), |id| Ok(id == R1));
    assert_eq!(done.await.unwrap(), Ok(()));
    let gone = w.history.submit(entry(R1, 2), |_| Ok(false));
    assert_eq!(gone.await.unwrap(), Err(HistoryError::Skipped));
    assert_eq!(times(&w.history, R1), [1]);
}

#[tokio::test]
async fn quitting_waits_for_a_recording_under_way_but_not_for_ever() {
    let w = world();
    let release = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    let slow = w.history.submit(entry(R1, 1), move |_| {
        while !gate.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(true)
    });
    let started = Instant::now();
    w.history.stop(Duration::from_millis(50));
    assert!(started.elapsed() >= Duration::from_millis(50));
    release.store(true, Ordering::SeqCst);
    w.history.stop(Duration::from_secs(10));
    assert_eq!(times(&w.history, R1), [1]);
    assert_eq!(slow.await.unwrap(), Ok(()));
    let late = w.history.submit(entry(R1, 2), |_| Ok(true));
    assert_eq!(late.await.unwrap(), Err(HistoryError::Skipped));
}

#[tokio::test]
async fn recordings_that_pile_up_are_refused() {
    let w = world();
    let release = Arc::new(AtomicBool::new(false));
    let submit = |at| {
        let gate = release.clone();
        w.history.submit(entry(R1, at), move |_| {
            while !gate.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(true)
        })
    };
    let waiting: Vec<_> = (0..MAX_PENDING as i64).map(submit).collect();
    let refused = submit(99);
    assert_eq!(refused.await.unwrap(), Err(HistoryError::Busy));
    release.store(true, Ordering::SeqCst);
    for r in waiting {
        assert_eq!(r.await.unwrap(), Ok(()));
    }
}
