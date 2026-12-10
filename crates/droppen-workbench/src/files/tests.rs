/// The refusal of a path private to this computer, byte for byte.
#[test]
fn a_private_path_is_refused_with_a_code_and_a_message() {
    let refused = super::FsError::Private.into_api("unused");
    assert_eq!(refused.status(), gotcha::axum::http::StatusCode::FORBIDDEN);
    assert_eq!(
        refused.body().to_string(),
        r#"{"error":"not_from_cloud","message":"this device's Droppen data and settings directories are not reachable from another device"}"#
    );
}

use std::time::{Duration, SystemTime};

use super::uploads::{write_sent_marker, SENT_UPLOAD_MARKER};
use super::*;

fn paths() -> Paths {
    Paths::new(PathBuf::from("/home/tester"))
}

fn safe(requested: &str) -> Result<PathBuf, FsError> {
    resolve_safe(&paths(), Some(requested))
}

/// Whether `dir`'s filesystem folds case (APFS and HFS+ as macOS formats
/// them, unlike ext4 on CI): a probe made there answers to its upper-case
/// name as the very same file. The probe is gone again on return.
fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("case-probe");
    std::fs::write(&probe, b"").unwrap();
    let folded = file_id(&dir.join("CASE-PROBE")) == file_id(&probe);
    std::fs::remove_file(&probe).unwrap();
    folded
}

#[test]
fn resolve_collapses_segments_textually() {
    assert_eq!(resolve(Path::new("/a/b/../c")), PathBuf::from("/a/c"));
    assert_eq!(resolve(Path::new("/a/./b//c/")), PathBuf::from("/a/b/c"));
    // `..` above the root is the root.
    assert_eq!(resolve(Path::new("/a/../../..")), PathBuf::from("/"));
}

#[test]
fn resolve_makes_a_relative_path_absolute_against_the_working_directory() {
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(resolve(Path::new("child")), cwd.join("child"));
}

#[test]
fn a_tilde_expands_to_the_home_directory() {
    assert_eq!(safe("~").expect("~"), PathBuf::from("/home/tester"));
    assert_eq!(safe("  ~/docs  ").expect("~/docs"), PathBuf::from("/home/tester/docs"));
    assert_eq!(safe("").expect("empty"), PathBuf::from("/home/tester"));
}

#[test]
fn a_doubled_separator_after_the_tilde_stays_inside_the_home_directory() {
    // `Path::join` would make this `/etc`; concatenated, as a shell reads it,
    // it is `/home/tester//etc`, which collapses back under the home.
    assert_eq!(safe("~//etc").expect("~//etc"), PathBuf::from("/home/tester/etc"));
}

#[test]
fn traversal_and_outside_paths_are_refused() {
    for requested in ["/home/tester/../etc", "/etc/passwd", "~/../etc", "/home/tester2"] {
        match safe(requested) {
            Err(FsError::Access(message)) => assert_eq!(message, OUTSIDE_HOME, "{requested}"),
            other => panic!("{requested} was not refused: {other:?}"),
        }
    }
}

#[test]
fn the_home_directory_itself_is_allowed() {
    assert_eq!(safe("/home/tester").expect("home"), PathBuf::from("/home/tester"));
}

#[test]
fn upload_containment_excludes_the_directory_itself() {
    let paths = paths();
    let roots = FileRoots::of(&paths);
    let uploads = paths.uploads_dir();
    assert!(roots.assert_under_uploads(&uploads.join("abc/x.png")).is_ok());
    assert!(
        roots.assert_under_uploads(&uploads).is_err(),
        "the uploads directory is not itself an attachment"
    );
    assert!(roots.assert_under_uploads(Path::new("/etc/passwd")).is_err());
    assert!(roots.assert_under_uploads(&uploads.join("../../../etc/passwd")).is_err());
}

#[test]
fn a_name_keeps_only_its_last_segment() {
    assert_eq!(sanitize_name("/tmp/report.pdf"), "report.pdf");
    assert_eq!(sanitize_name("a/b/"), "b");
    assert_eq!(sanitize_name(r"C:\Users\me\x.txt"), "C:Usersmex.txt");
    assert_eq!(sanitize_name("/"), "");
    assert_eq!(sanitize_name(".."), "..");
    assert_eq!(sanitize_name(r"..\.."), "....");
}

#[test]
fn an_extension_is_the_tail_after_the_last_dot() {
    assert_eq!(extension("photo.PNG"), "png");
    assert_eq!(extension(".png"), "png");
    // No dot at all: empty, matching `droppen_sessions::util::is_image_name`.
    assert_eq!(extension("file"), "");
}

/// A dotless filename that happens to equal an image extension is not an image.
#[test]
fn a_dotless_filename_is_not_classified_as_an_image() {
    assert!(!droppen_base::text::is_image_ext(&extension("png")));
    assert!(!droppen_base::text::is_image_ext(&extension("JPG")));
    assert!(droppen_base::text::is_image_ext(&extension("shot.PNG")));
    assert!(!droppen_base::text::is_image_ext(&extension("notes")));
}

#[tokio::test]
async fn sweep_uploads_reclaims_only_stale_unsent_uploads_and_keeps_sent_ones() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);

    let unsent_old = roots
        .save_attachment(&UploadedFile {
            name: "abandoned.txt".into(),
            bytes: b"old".to_vec(),
        })
        .await
        .expect("save abandoned");
    let sent_old = roots
        .save_attachment(&UploadedFile {
            name: "sent.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save sent");
    let unsent_fresh = roots
        .save_attachment(&UploadedFile {
            name: "fresh.txt".into(),
            bytes: b"new".to_vec(),
        })
        .await
        .expect("save fresh");

    roots.mark_uploads_sent(&[sent_old.path.clone()]).await;

    let stale = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
    for path in [&unsent_old.path, &sent_old.path] {
        let dir = Path::new(path).parent().expect("uuid dir");
        std::fs::File::open(dir)
            .expect("open dir")
            .set_times(std::fs::FileTimes::new().set_accessed(stale).set_modified(stale))
            .expect("age dir");
    }

    roots.sweep_uploads().await;

    assert!(!Path::new(&unsent_old.path).exists(), "stale unsent upload should be swept");
    assert!(Path::new(&sent_old.path).exists(), "sent upload must survive the sweep even when old");
    assert!(Path::new(&unsent_fresh.path).exists(), "fresh unsent upload must survive the sweep");
}

/// 25 hours ago, past [`super::uploads::UNSENT_UPLOAD_TTL`].
fn stale() -> SystemTime {
    SystemTime::now() - Duration::from_secs(25 * 60 * 60)
}

/// Set the directory `dir`'s times to [`stale`].
fn age_past_ttl(dir: &Path) {
    std::fs::File::open(dir)
        .expect("open dir")
        .set_times(std::fs::FileTimes::new().set_accessed(stale()).set_modified(stale()))
        .expect("age dir");
}

/// Set the symlink `link`'s own times, not its target's, to [`stale`];
/// `std` has no call for that.
fn age_link_past_ttl(link: &Path) {
    let stale = filetime::FileTime::from_system_time(stale());
    filetime::set_symlink_file_times(link, stale, stale).expect("age link");
}

/// A stale unsent upload, which a sweep that ran has removed.
async fn abandoned_upload(roots: &FileRoots) -> PathBuf {
    let upload = roots
        .save_attachment(&UploadedFile {
            name: "abandoned.txt".into(),
            bytes: b"old".to_vec(),
        })
        .await
        .expect("save abandoned");
    let dir = Path::new(&upload.path).parent().expect("uuid dir").to_path_buf();
    age_past_ttl(&dir);
    dir
}

/// An old directory of the user's own in the uploads directory, with a file in it.
fn own_directory(paths: &Paths, name: &str) -> PathBuf {
    let dir = paths.uploads_dir().join(name);
    std::fs::create_dir_all(&dir).expect("own dir");
    std::fs::write(dir.join("draft.md"), b"mine").expect("own file");
    age_past_ttl(&dir);
    dir
}

#[tokio::test]
async fn sweep_uploads_keeps_directories_it_did_not_create() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let abandoned = abandoned_upload(&roots).await;
    let own = ["notes", "my-work"].map(|name| own_directory(&paths, name));

    roots.sweep_uploads().await;

    assert!(!abandoned.exists(), "stale unsent upload should be swept");
    for dir in own {
        assert!(
            dir.join("draft.md").exists(),
            "{} was not made by an upload and must survive",
            dir.display()
        );
    }
}

#[tokio::test]
async fn sweep_uploads_takes_only_the_uuid_spelling_uploads_get() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let abandoned = abandoned_upload(&roots).await;
    let id = uuid::Uuid::new_v4();
    let spellings = [
        id.hyphenated().to_string().to_uppercase(),
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
    ];
    let own = spellings.map(|name| own_directory(&paths, &name));

    roots.sweep_uploads().await;

    assert!(!abandoned.exists(), "stale unsent upload should be swept");
    for dir in own {
        assert!(
            dir.join("draft.md").exists(),
            "{} is not an upload's spelling and must survive",
            dir.display()
        );
    }
}

#[tokio::test]
async fn sweep_uploads_never_follows_a_symlink() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let abandoned = abandoned_upload(&roots).await;
    // A link named like an upload, to an old unmarked directory elsewhere;
    // the link is as old.
    let elsewhere = home.path().join("my-work");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");
    std::fs::write(elsewhere.join("draft.md"), b"mine").expect("own file");
    age_past_ttl(&elsewhere);
    let link = paths.uploads_dir().join(uuid::Uuid::new_v4().to_string());
    std::os::unix::fs::symlink(&elsewhere, &link).expect("link");
    age_link_past_ttl(&link);

    roots.sweep_uploads().await;

    assert!(!abandoned.exists(), "stale unsent upload should be swept");
    let kept = std::fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink());
    assert!(kept, "a symlink in the uploads directory must survive");
    assert!(elsewhere.join("draft.md").exists(), "the symlink's target must survive");
}

#[tokio::test]
async fn sweep_uploads_counts_a_marker_that_is_a_symlink() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let abandoned = abandoned_upload(&roots).await;
    let marked = roots
        .save_attachment(&UploadedFile {
            name: "sent.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save marked");
    let dir = Path::new(&marked.path).parent().expect("uuid dir");
    std::os::unix::fs::symlink(home.path().join("missing"), dir.join(SENT_UPLOAD_MARKER)).expect("marker link");
    age_past_ttl(dir);

    roots.sweep_uploads().await;

    assert!(!abandoned.exists(), "stale unsent upload should be swept");
    assert!(
        Path::new(&marked.path).exists(),
        "a marker is never followed: one that dangles still marks"
    );
}

#[tokio::test]
async fn sweep_uploads_keeps_an_upload_whose_marker_it_cannot_look_up() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let abandoned = abandoned_upload(&roots).await;
    // An old, empty upload directory (removing it needs nothing of its
    // own) with no search permission, so looking up its marker fails
    // without saying the marker is absent. The tests do not run as root,
    // which would be let through.
    let dir = paths.uploads_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).expect("upload dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    age_past_ttl(&dir);
    let lookup = std::fs::symlink_metadata(dir.join(SENT_UPLOAD_MARKER))
        .map(|_| ())
        .map_err(|error| error.kind());
    assert_eq!(lookup, Err(std::io::ErrorKind::PermissionDenied), "the marker lookup must be refused");

    roots.sweep_uploads().await;

    let kept = dir.exists();
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    assert!(!abandoned.exists(), "stale unsent upload should be swept");
    assert!(kept, "a marker lookup that fails keeps the upload");
}

#[tokio::test]
async fn mark_uploads_sent_creates_regular_marker_and_is_idempotent() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let upload = roots
        .save_attachment(&UploadedFile {
            name: "photo.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save upload");
    let dir = Path::new(&upload.path).parent().expect("uuid dir");
    let marker = dir.join(SENT_UPLOAD_MARKER);

    assert!(std::fs::symlink_metadata(&marker).is_err(), "marker must not exist before marking");

    roots.mark_uploads_sent(std::slice::from_ref(&upload.path)).await;
    let first = std::fs::symlink_metadata(&marker).expect("marker created");
    assert!(first.file_type().is_file(), "marker must be a regular file");
    assert_eq!(first.len(), 0);

    // A repeated call is idempotent and does not rewrite or truncate an existing regular marker.
    std::fs::write(&marker, b"already-marked").expect("seed existing marker");
    roots.mark_uploads_sent(std::slice::from_ref(&upload.path)).await;
    let second = std::fs::symlink_metadata(&marker).expect("marker remains");
    assert!(second.file_type().is_file(), "marker must remain a regular file");
    assert_eq!(
        std::fs::read(&marker).expect("read existing marker"),
        b"already-marked",
        "re-marking must not truncate an existing regular marker"
    );

    age_past_ttl(dir);
    roots.sweep_uploads().await;
    assert!(Path::new(&upload.path).exists(), "idempotently marked upload must survive sweep");
}

#[cfg(unix)]
#[tokio::test]
async fn mark_uploads_sent_does_not_follow_a_symlink_marker() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let upload = roots
        .save_attachment(&UploadedFile {
            name: "sent.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save upload");
    let dir = Path::new(&upload.path).parent().expect("uuid dir");
    let sentinel = home.path().join("sentinel.txt");
    std::fs::write(&sentinel, b"do-not-truncate").expect("write sentinel");
    let marker = dir.join(SENT_UPLOAD_MARKER);
    std::os::unix::fs::symlink(&sentinel, &marker).expect("plant marker symlink");

    roots.mark_uploads_sent(std::slice::from_ref(&upload.path)).await;

    assert_eq!(
        std::fs::read(&sentinel).expect("read sentinel"),
        b"do-not-truncate",
        "marking sent must never follow or truncate a symlink target"
    );
    assert!(
        std::fs::symlink_metadata(&marker).expect("marker lstat").file_type().is_symlink(),
        "symlink marker must be left untouched"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mark_uploads_sent_does_not_follow_a_dangling_symlink_marker() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let upload = roots
        .save_attachment(&UploadedFile {
            name: "sent.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save upload");
    let dir = Path::new(&upload.path).parent().expect("uuid dir");
    let missing_target = home.path().join("must-not-be-created.txt");
    let marker = dir.join(SENT_UPLOAD_MARKER);
    std::os::unix::fs::symlink(&missing_target, &marker).expect("plant dangling marker symlink");

    roots.mark_uploads_sent(std::slice::from_ref(&upload.path)).await;

    assert!(
        std::fs::symlink_metadata(&missing_target).is_err(),
        "marking sent must not create the target of a dangling symlink"
    );
    assert!(
        std::fs::symlink_metadata(&marker).expect("marker lstat").file_type().is_symlink(),
        "dangling symlink marker must be left untouched"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mark_uploads_sent_refuses_a_symlink_upload_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create elsewhere");
    std::fs::write(elsewhere.join("note.txt"), b"mine").expect("write note");
    std::fs::create_dir_all(paths.uploads_dir()).expect("create uploads dir");
    let link_dir = paths.uploads_dir().join(uuid::Uuid::new_v4().to_string());
    std::os::unix::fs::symlink(&elsewhere, &link_dir).expect("plant dir symlink");

    roots.mark_uploads_sent(&[link_dir.join("note.txt").to_string_lossy().into_owned()]).await;

    assert!(
        std::fs::symlink_metadata(elsewhere.join(SENT_UPLOAD_MARKER)).is_err(),
        "marking sent must not follow a symlinked upload directory"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mark_uploads_sent_refuses_a_symlink_uploads_root() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let elsewhere = home.path().join("elsewhere-uploads");
    let subdir = elsewhere.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&subdir).expect("create elsewhere subdir");
    std::fs::write(subdir.join("note.txt"), b"mine").expect("write note");
    let uploads = paths.uploads_dir();
    std::fs::create_dir_all(uploads.parent().expect("uploads parent")).expect("create parent");
    std::os::unix::fs::symlink(&elsewhere, &uploads).expect("plant uploads root symlink");

    let attached = uploads
        .join(subdir.file_name().expect("uuid name"))
        .join("note.txt")
        .to_string_lossy()
        .into_owned();
    roots.mark_uploads_sent(&[attached]).await;

    assert!(
        std::fs::symlink_metadata(subdir.join(SENT_UPLOAD_MARKER)).is_err(),
        "marking sent must not follow a symlinked uploads root"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mark_uploads_sent_works_when_home_has_a_symlink_ancestor() {
    let outer = tempfile::tempdir().expect("tempdir");
    let real_home = outer.path().join("real-home");
    std::fs::create_dir_all(&real_home).expect("real home");
    let linked_home = outer.path().join("linked-home");
    std::os::unix::fs::symlink(&real_home, &linked_home).expect("link home");

    let paths = Paths::new(linked_home);
    let roots = FileRoots::of(&paths);
    let upload = roots
        .save_attachment(&UploadedFile {
            name: "photo.png".into(),
            bytes: b"png".to_vec(),
        })
        .await
        .expect("save upload");
    let dir = Path::new(&upload.path).parent().expect("uuid dir");
    let marker = dir.join(SENT_UPLOAD_MARKER);

    roots.mark_uploads_sent(std::slice::from_ref(&upload.path)).await;

    let meta = std::fs::symlink_metadata(&marker).expect("marker created under symlinked home ancestor");
    assert!(meta.file_type().is_file(), "marker must be a regular file");
}

#[tokio::test]
async fn write_sent_marker_rejects_directory_marker_and_accepts_existing_regular_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir_with_subdir_marker = home.path().join("dir-marker");
    std::fs::create_dir_all(dir_with_subdir_marker.join(SENT_UPLOAD_MARKER)).expect("create marker dir");

    let err = write_sent_marker(&dir_with_subdir_marker)
        .await
        .expect_err("directory at marker path must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

    let normal_dir = home.path().join("normal");
    std::fs::create_dir_all(&normal_dir).expect("create normal dir");
    write_sent_marker(&normal_dir).await.expect("first write succeeds");
    write_sent_marker(&normal_dir).await.expect("second write is idempotent");
}

#[test]
fn filenames_are_escaped_like_encode_uri_component() {
    assert_eq!(encode_uri_component("a b.txt"), "a%20b.txt");
    assert_eq!(encode_uri_component("héllo.png"), "h%C3%A9llo.png");
    assert_eq!(encode_uri_component("keep-_.!~*'()"), "keep-_.!~*'()");
    assert_eq!(encode_uri_component("a/b&c=d"), "a%2Fb%26c%3Dd");
}

/// Defence in depth: a device reaching this computer through Droppen
/// lists, reads, downloads and uploads under the home directory —
/// composer attachments included — but not
/// into the server's own data or config directory, however the path gets
/// there: directly, through `..`, through a symlink (a dangling one for
/// an upload too), or in another case on a case-insensitive disk. A 403
/// `not_from_cloud`. Local users are unaffected.
#[tokio::test]
async fn devices_through_droppen_are_fenced_out_of_the_servers_own_directories() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let (data, config) = (paths.data_dir(), paths.config_dir());
    let key = data.join("instances/default/agent/machine-key.json");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, b"{\"seed\":\"secret\"}").unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("settings.json"), b"{}").unwrap();
    let attachment = paths.uploads_dir().join("u-1/shot.png");
    std::fs::create_dir_all(attachment.parent().unwrap()).unwrap();
    std::fs::write(&attachment, b"png").unwrap();
    std::fs::write(home.path().join("notes.txt"), b"hello").unwrap();
    std::os::unix::fs::symlink(&config, home.path().join("cfg")).unwrap();
    std::os::unix::fs::symlink(config.join("planted.sh"), home.path().join("dangling")).unwrap();
    let h = |rest: &str| format!("{}/{rest}", home.path().display());
    let private = |r: Result<(), FsError>| matches!(r, Err(FsError::Private));

    let cloud = Reach::Cloud;
    assert!(private(roots.list_dir(cloud, Some(&data.to_string_lossy())).await.map(drop)));
    assert!(private(roots.read_file_safe(cloud, &key.to_string_lossy()).await.map(drop)));
    assert!(private(roots.stat_for_download(cloud, &key.to_string_lossy()).await.map(drop)));
    assert!(
        private(roots.read_file_safe(cloud, &h("cfg/settings.json")).await.map(drop)),
        "through a symlink"
    );
    assert!(private(roots.list_dir(cloud, Some(&h("cfg"))).await.map(drop)));
    assert!(
        private(roots.read_file_safe(cloud, &h("x/../.config/remote-hand/settings.json")).await.map(drop)),
        "through .."
    );
    let config_case = h(".CONFIG/Remote-Hand/settings.json");
    let key_case = h(".LOCAL/Share/Remote-Hand/instances/default/agent/machine-key.json");
    if case_insensitive(home.path()) {
        // Another case names the very same directories: fenced.
        for variant in [&config_case, &key_case] {
            assert!(
                private(roots.read_file_safe(cloud, variant).await.map(drop)),
                "another case on a case-insensitive disk: {variant}"
            );
        }
    } else {
        // Another case is another name: nothing is there...
        for variant in [&config_case, &key_case] {
            assert!(
                matches!(roots.read_file_safe(cloud, variant).await, Err(FsError::Other)),
                "another case on a case-sensitive disk names nothing: {variant}"
            );
        }
        // ...and what is made there is not the config directory, which
        // the fence knows by identity, not by name: it reads.
        std::fs::create_dir_all(Path::new(&config_case).parent().unwrap()).unwrap();
        std::fs::write(&config_case, b"mine").unwrap();
        assert_eq!(roots.read_file_safe(cloud, &config_case).await.unwrap().content, "mine");
        assert!(roots.list_dir(cloud, Some(&h(".CONFIG/Remote-Hand"))).await.is_ok());
        assert!(private(roots.list_dir(cloud, Some(&config.to_string_lossy())).await.map(drop)));
    }
    let file = UploadedFile {
        name: "planted.sh".into(),
        bytes: b"echo pwned".to_vec(),
    };
    assert!(private(roots.save_upload(cloud, &config.to_string_lossy(), &file).await.map(drop)));
    let through = UploadedFile {
        name: "dangling".into(),
        bytes: b"echo pwned".to_vec(),
    };
    assert!(
        private(roots.save_upload(cloud, &h(""), &through).await.map(drop)),
        "a dangling symlink in an allowed directory"
    );
    assert!(!config.join("planted.sh").exists(), "nothing landed");
    let refused = FsError::Private.into_api("x");
    assert_eq!(
        (refused.status().as_u16(), refused.body()["error"].as_str()),
        (403, Some("not_from_cloud"))
    );

    // What uses the computer goes on, attachments included.
    assert!(roots.read_file_safe(cloud, &h("notes.txt")).await.is_ok());
    assert!(roots.stat_for_download(cloud, &attachment.to_string_lossy()).await.is_ok());
    assert!(roots.list_dir(cloud, Some("~")).await.is_ok());
    let note = UploadedFile {
        name: "new.txt".into(),
        bytes: b"x".to_vec(),
    };
    assert!(roots.save_upload(cloud, "~", &note).await.is_ok());

    // Local users are not fenced.
    assert!(roots.read_file_safe(Reach::Local, &key.to_string_lossy()).await.is_ok());
    assert!(roots.list_dir(Reach::Local, Some(&h("cfg"))).await.is_ok());
}

/// The same fence at the routes: the request's identity decides.
#[tokio::test]
async fn the_file_routes_fence_bridged_devices_by_their_identity() {
    let home = tempfile::tempdir().expect("tempdir");
    // The sub-state a server under `home` hands these routes: its paths, of
    // its instance (the unit tests' `unittest`).
    let state = FilesState {
        paths: Arc::new(Paths::for_instance(home.path().to_path_buf(), "unittest")),
    };
    let key = state.paths.data_dir().join("instances/default/agent/machine-key.json");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, b"{}").unwrap();
    let who = |name: &str| {
        MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
            username: name.into(),
            token_sha256: None,
        }))
    };
    let path = key.to_string_lossy().into_owned();
    let refused = |e: ApiError| (e.status().as_u16(), e.body()["error"].as_str().map(str::to_string));
    let read = |name: &str| fs_read(State(state.clone()), who(name), ApiQuery(FsReadQuery { path: path.clone() }));
    assert_eq!(refused(read("cloud:d-1").await.unwrap_err()), (403, Some("not_from_cloud".into())));
    assert!(read("alice").await.is_ok());
    let list = fs_list(
        State(state.clone()),
        who("cloud:d-1"),
        ApiQuery(FsListQuery {
            path: Some(state.paths.data_dir().to_string_lossy().into_owned()),
        }),
    );
    assert_eq!(refused(list.await.unwrap_err()).0, 403);
    let download = fs_download(
        State(state.clone()),
        who("cloud:d-1"),
        ApiQuery(FsDownloadQuery {
            path: path.clone(),
            inline: None,
        }),
    );
    assert_eq!(refused(download.await.err().unwrap()).0, 403);

    // What the transcript links to in the managed Claude root, at the
    // routes too: a plan reads, a pasted image draws; the login does not.
    let claude = state.paths.claude_root(droppen_instance::paths::ClaudeRoot::Managed);
    for (file, bytes) in [
        ("plans/p.md", &b"# plan"[..]),
        ("image-cache/s-1/1.png", b"png"),
        (".credentials.json", b"{}"),
    ] {
        std::fs::create_dir_all(claude.join(file).parent().unwrap()).unwrap();
        std::fs::write(claude.join(file), bytes).unwrap();
    }
    let at = |file: &str| claude.join(file).to_string_lossy().into_owned();
    let plan = fs_read(State(state.clone()), who("cloud:d-1"), ApiQuery(FsReadQuery { path: at("plans/p.md") }));
    assert_eq!(plan.await.expect("a plan reads").0.content, "# plan");
    let image = fs_download(
        State(state.clone()),
        who("cloud:d-1"),
        ApiQuery(FsDownloadQuery {
            path: at("image-cache/s-1/1.png"),
            inline: Some(true),
        }),
    );
    assert!(image.await.is_ok(), "a pasted image draws");
    let login = fs_read(
        State(state.clone()),
        who("cloud:d-1"),
        ApiQuery(FsReadQuery {
            path: at(".credentials.json"),
        }),
    );
    assert_eq!(refused(login.await.unwrap_err()), (403, Some("not_from_cloud".into())));
}

/// What the transcript links to in this instance's managed Claude root —
/// a plan a session wrote and named, a pasted image it read back, the
/// memory notes it saved, a tool's saved output — reads for the account's
/// own devices (list, read, download), however the path gets there;
/// nothing can be uploaded into it; and everything else in the root, the
/// rest of the data directory and the config directory stay fenced: the
/// login and its backups, what was pasted, the transcripts themselves, the
/// machine key and the databases, another instance's root — through `..`,
/// through a symlink in an opened directory, a symlink in an opened
/// directory's place, a `memory` or `tool-results` at another depth, or
/// another case on a case-insensitive disk.
#[tokio::test]
async fn devices_through_droppen_read_what_the_transcript_links_to_in_the_claude_root() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let claude = paths.claude_root(droppen_instance::paths::ClaudeRoot::Managed);
    let data = paths.data_dir();
    let put = |path: &Path, bytes: &[u8]| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    let session = claude.join("projects/-w/s-1");
    put(&claude.join("plans/p.md"), b"# plan");
    put(&claude.join("image-cache/s-1/1.png"), b"png");
    put(&session.join("tool-results/toolu_1.txt"), b"long output");
    put(&claude.join("projects/-w/memory/MEMORY.md"), b"- [deploy](deploy.md)");
    for secret in [
        ".credentials.json",
        ".claude.json",
        "backups/.claude.json.backup.1",
        "paste-cache/p.txt",
        "settings.json",
        "sessions/123.json",
        "projects/-w/s-1.jsonl",
        "projects/-w/tool-results/x.txt",
        "projects/-w/s-1/subagents/tool-results/x.txt",
        "tool-results/x.txt",
        "projects/memory/x.md",
        "projects/-w/s-1/memory/x.md",
    ] {
        put(&claude.join(secret), b"secret");
    }
    put(&paths.instance_dir().join("agent/machine-key.json"), b"{\"seed\":\"secret\"}");
    put(&paths.instance_db(), b"db");
    put(&paths.config_db(), b"db");
    put(&data.join("instances/other/claude/plans/q.md"), b"another instance's plan");
    put(&data.join("claude/plans/old.md"), b"the legacy root's plan");
    std::os::unix::fs::symlink("../.credentials.json", claude.join("plans/creds.md")).unwrap();
    std::os::unix::fs::symlink(paths.instance_dir().join("agent/machine-key.json"), session.join("tool-results/key.txt")).unwrap();
    std::os::unix::fs::symlink(claude.join("plans"), home.path().join("plans-link")).unwrap();
    let at = |rest: &str| claude.join(rest).to_string_lossy().into_owned();
    let cloud = Reach::Cloud;
    let private = |r: Result<(), FsError>| matches!(r, Err(FsError::Private));

    // Read again: list, read, download — also through a link in the home directory.
    assert_eq!(roots.read_file_safe(cloud, &at("plans/p.md")).await.unwrap().content, "# plan");
    assert!(roots.list_dir(cloud, Some(&at("plans"))).await.is_ok());
    assert!(roots.stat_for_download(cloud, &at("image-cache/s-1/1.png")).await.is_ok());
    assert!(roots.list_dir(cloud, Some(&at("image-cache/s-1"))).await.is_ok());
    assert!(roots.read_file_safe(cloud, &at("projects/-w/s-1/tool-results/toolu_1.txt")).await.is_ok());
    assert!(roots.list_dir(cloud, Some(&at("projects/-w/s-1/tool-results"))).await.is_ok());
    assert!(roots.stat_for_download(cloud, &at("projects/-w/memory/MEMORY.md")).await.is_ok());
    assert!(roots.list_dir(cloud, Some(&at("projects/-w/memory"))).await.is_ok());
    let linked = format!("{}/plans-link/p.md", home.path().display());
    assert!(roots.read_file_safe(cloud, &linked).await.is_ok(), "through a symlink");

    // Still fenced.
    for secret in [
        at(".credentials.json"),
        at(".claude.json"),
        at("backups/.claude.json.backup.1"),
        at("paste-cache/p.txt"),
        at("settings.json"),
        at("sessions/123.json"),
        at("projects/-w/s-1.jsonl"),
        at("projects/-w/tool-results/x.txt"),
        at("projects/-w/s-1/subagents/tool-results/x.txt"),
        at("tool-results/x.txt"),
        at("projects/memory/x.md"),
        at("projects/-w/s-1/memory/x.md"),
        at("plans/../.credentials.json"),
        at("plans/creds.md"),
        at("projects/-w/s-1/tool-results/key.txt"),
        paths.instance_dir().join("agent/machine-key.json").to_string_lossy().into_owned(),
        paths.instance_db().to_string_lossy().into_owned(),
        paths.config_db().to_string_lossy().into_owned(),
        data.join("instances/other/claude/plans/q.md").to_string_lossy().into_owned(),
        data.join("claude/plans/old.md").to_string_lossy().into_owned(),
    ] {
        assert!(private(roots.read_file_safe(cloud, &secret).await.map(drop)), "{secret}");
        assert!(private(roots.stat_for_download(cloud, &secret).await.map(drop)), "{secret}");
    }
    for dir in [
        at(""),
        at("projects"),
        at("projects/-w"),
        at("projects/-w/s-1"),
        at("backups"),
        at("paste-cache"),
    ] {
        assert!(private(roots.list_dir(cloud, Some(&dir)).await.map(drop)), "{dir}");
    }

    // Another case opens nothing more. On a case-insensitive disk it
    // names the same directories, so an opened one stays open and the
    // rest stay fenced.
    let variants = [
        ("PLANS", "p.md"),
        ("Image-Cache/s-1", "1.png"),
        ("projects/-w/s-1/Tool-Results", "toolu_1.txt"),
        ("projects/-w/Memory", "MEMORY.md"),
    ];
    let secrets = [".Credentials.json", "Projects/-w/S-1.jsonl", "PROJECTS/-w/Tool-Results/x.txt"];
    if case_insensitive(home.path()) {
        for (dir, file) in variants {
            let variant = at(&format!("{dir}/{file}"));
            assert!(roots.read_file_safe(cloud, &variant).await.is_ok(), "{variant}");
            assert!(roots.list_dir(cloud, Some(&at(dir))).await.is_ok(), "{dir}");
        }
        for secret in secrets {
            assert!(private(roots.read_file_safe(cloud, &at(secret)).await.map(drop)), "{secret}");
        }
    } else {
        // On a case-sensitive one another case is another name: nothing is
        // there, in the fenced root...
        for (dir, file) in variants {
            let variant = at(&format!("{dir}/{file}"));
            assert!(private(roots.read_file_safe(cloud, &variant).await.map(drop)), "{variant}");
        }
        for secret in secrets {
            assert!(private(roots.read_file_safe(cloud, &at(secret)).await.map(drop)), "{secret}");
        }
        // ...and a directory made under that name is not the opened one.
        for (dir, file) in variants {
            let variant = at(&format!("{dir}/{file}"));
            put(Path::new(&variant), b"made by hand");
            assert!(private(roots.read_file_safe(cloud, &variant).await.map(drop)), "{variant}");
            assert!(private(roots.list_dir(cloud, Some(&at(dir))).await.map(drop)), "{dir}");
        }
        assert_eq!(roots.read_file_safe(cloud, &at("plans/p.md")).await.unwrap().content, "# plan");
    }

    // Read only: nothing is uploaded into them.
    let file = UploadedFile {
        name: "planted.md".into(),
        bytes: b"x".to_vec(),
    };
    for dir in [
        at("plans"),
        at("image-cache/s-1"),
        at("projects/-w/memory"),
        at("projects/-w/s-1/tool-results"),
    ] {
        assert!(private(roots.save_upload(cloud, &dir, &file).await.map(drop)), "{dir}");
        assert!(!Path::new(&dir).join("planted.md").exists(), "{dir}");
    }
    let into = UploadedFile {
        name: "into-plans.md".into(),
        bytes: b"x".to_vec(),
    };
    std::os::unix::fs::symlink(claude.join("plans/into-plans.md"), home.path().join("into-plans.md")).unwrap();
    assert!(
        private(roots.save_upload(cloud, "~", &into).await.map(drop)),
        "a dangling symlink into an opened directory"
    );
    assert!(!claude.join("plans/into-plans.md").exists());
    assert!(
        roots.save_upload(Reach::Local, &at("plans"), &file).await.is_ok(),
        "local users are not fenced"
    );

    // A symlink in an opened directory's place opens nothing.
    std::fs::remove_dir_all(claude.join("plans")).unwrap();
    std::os::unix::fs::symlink(paths.instance_dir().join("agent"), claude.join("plans")).unwrap();
    assert!(private(roots.read_file_safe(cloud, &at("plans/machine-key.json")).await.map(drop)));
}

/// The walk up from a path compares directories, and a hard link has no
/// directory of its own: a second name for the login or the machine key,
/// made in a reopened directory, would go through as whatever it is called
/// there. So a device neither reads, downloads nor sees listed a
/// hard-linked file in one (plans, pasted images, memory, saved tool
/// output, attachments), however the path gets there, while the
/// single-named files beside it read. Elsewhere in the home directory a
/// hard-linked file (a build's output) reads; local users are not fenced.
#[tokio::test]
async fn devices_through_droppen_do_not_read_hard_links_in_reopened_directories() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);
    let claude = paths.claude_root(droppen_instance::paths::ClaudeRoot::Managed);
    let put = |path: &Path, bytes: &[u8]| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    let credentials = claude.join(".credentials.json");
    let key = paths.instance_dir().join("agent/machine-key.json");
    let settings = paths.config_dir().join("settings.json");
    let login = claude.join(".claude.json");
    for secret in [&credentials, &key, &settings, &login] {
        put(secret, b"secret");
    }
    let cloud = Reach::Cloud;
    let private = |r: Result<(), FsError>| matches!(r, Err(FsError::Private));
    let names = |list: FsList| list.entries.into_iter().map(|e| e.name).collect::<Vec<_>>();

    for (dir, plain, linked, secret) in [
        (claude.join("plans"), "p.md", "creds.md", &credentials),
        (claude.join("image-cache/s-1"), "1.png", "2.png", &key),
        (claude.join("projects/-w/memory"), "MEMORY.md", "deploy.md", &settings),
        (claude.join("projects/-w/s-1/tool-results"), "toolu_1.txt", "toolu_2.txt", &login),
        (paths.uploads_dir().join("u-1"), "shot.png", "key.png", &key),
    ] {
        let (plain_name, linked_name) = (plain.to_string(), linked.to_string());
        let (plain, linked) = (dir.join(plain), dir.join(linked));
        put(&plain, b"mine");
        std::fs::hard_link(secret, &linked).unwrap();
        let (plain, linked) = (plain.to_string_lossy().into_owned(), linked.to_string_lossy().into_owned());
        let shown = names(roots.list_dir(cloud, Some(&dir.to_string_lossy())).await.unwrap());

        assert_eq!(roots.read_file_safe(cloud, &plain).await.unwrap().content, "mine", "{plain}");
        assert!(roots.stat_for_download(cloud, &plain).await.is_ok(), "{plain}");
        assert!(private(roots.read_file_safe(cloud, &linked).await.map(drop)), "{linked}");
        assert!(private(roots.stat_for_download(cloud, &linked).await.map(drop)), "{linked}");
        assert!(shown.contains(&plain_name), "{plain} is listed");
        assert!(!shown.contains(&linked_name), "{linked} is not listed");

        // Through a symlink, which is judged where it lands.
        let via = home.path().join("via");
        let _ = std::fs::remove_file(&via);
        std::os::unix::fs::symlink(&linked, &via).unwrap();
        assert!(private(roots.read_file_safe(cloud, &via.to_string_lossy()).await.map(drop)), "{linked}");

        // Local users are not fenced.
        assert_eq!(roots.read_file_safe(Reach::Local, &linked).await.unwrap().content, "secret");
        let local = names(roots.list_dir(Reach::Local, Some(&dir.to_string_lossy())).await.unwrap());
        assert!(local.contains(&linked_name), "{linked} is listed locally");
    }

    // Elsewhere in the home directory a hard-linked file still reads:
    // cargo links every build output to its hashed twin.
    let deps = home.path().join("app/target/debug/deps/app-0123abcd");
    put(&deps, b"\x7fELF");
    let built = home.path().join("app/target/debug/app");
    std::fs::hard_link(&deps, &built).unwrap();
    assert!(roots.stat_for_download(cloud, &built.to_string_lossy()).await.is_ok());
    let shown = names(roots.list_dir(cloud, Some(&built.parent().unwrap().to_string_lossy())).await.unwrap());
    assert!(shown.contains(&"app".to_string()));
}

#[test]
fn a_requests_reach_is_cloud_only_for_bridged_devices() {
    let who = |name: &str| {
        MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
            username: name.into(),
            token_sha256: None,
        }))
    };
    assert_eq!(Reach::of(&who("cloud:d-abc")), Reach::Cloud);
    assert_eq!(Reach::of(&who("alice")), Reach::Local);
    assert_eq!(Reach::of(&MaybeIdentity(None)), Reach::Local);
}

/// Past the ceiling, the answer is the handler's own `400` and message.
///
/// `vec![0u8; n]` of this size costs nothing to allocate (zeroed pages are
/// mapped lazily) and both functions check the length before they touch the
/// bytes, so nothing is ever faulted in.
#[tokio::test]
async fn an_over_limit_upload_keeps_the_typescript_refusal() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let roots = FileRoots::of(&paths);

    let file = UploadedFile {
        name: "big.bin".to_string(),
        bytes: vec![0u8; (UPLOAD_LIMIT + 1) as usize],
    };
    match roots.save_upload(Reach::Local, &home.path().to_string_lossy(), &file).await {
        Err(FsError::Access(message)) => assert_eq!(message, "file exceeds the 200 MiB upload limit"),
        other => panic!("an over-limit upload was not refused: {other:?}"),
    }

    let file = UploadedFile {
        name: "big.bin".to_string(),
        bytes: vec![0u8; (ATTACHMENT_LIMIT + 1) as usize],
    };
    match roots.save_attachment(&file).await {
        Err(FsError::Access(message)) => assert_eq!(message, "file exceeds the 100 MiB upload limit"),
        other => panic!("an over-limit attachment was not refused: {other:?}"),
    }
}
