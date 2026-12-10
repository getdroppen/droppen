use super::*;
use crate::testing::{package, tarball, Entry};

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("instances").join("t");
    (dir, instance)
}

/// Install `bytes` into a fresh instance, expecting a refusal, and check
/// that no package (nor a temporary one) was left behind.
fn refusal(bytes: &[u8]) -> String {
    let (_dir, instance) = temp();
    let message = match install(&instance, bytes) {
        Err(InstallError::Refused(message)) => message,
        Err(InstallError::TooLarge { message, .. }) => message,
        Err(other) => panic!("expected a refusal, got {other:?}"),
        Ok(installed) => panic!("expected a refusal, installed {}", installed.manifest.id),
    };
    let leftovers = leftover_work_dirs(&instance);
    assert!(leftovers.is_empty(), "{message:?} left something behind: {leftovers:?}");
    message
}

#[test]
fn a_minimal_package_installs_with_its_build_and_entry() {
    let (_dir, instance) = temp();
    let installed = install(
        &instance,
        &tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"export default {};\n")]),
    )
    .unwrap();
    assert_eq!(installed.manifest.id.as_str(), "tasks");
    assert_eq!(installed.entry, "dist/index.js");
    assert!(installed.build.starts_with("0.1.0-") && installed.build.len() == "0.1.0-".len() + 12);
    let dir = package_dir(&instance, "tasks");
    assert!(dir.join("package.json").is_file(), "the package's package.json at the top");
    assert!(dir.join("dist/index.js").is_file());
    let read = read_package(&dir).unwrap();
    assert_eq!(read, installed, "what was installed is what reads back");
    assert_eq!(read.manifest.name.localize("en"), "tasks", "a package without a name takes its id");
}

#[test]
fn a_reinstall_replaces_the_package_and_a_refusal_keeps_the_previous_one() {
    let (_dir, instance) = temp();
    install(&instance, &tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"one")])).unwrap();
    let first = read_package(&package_dir(&instance, "tasks")).unwrap();
    install(&instance, &tarball(&package("tasks", "0.2.0"), &[("dist/index.js", b"two")])).unwrap();
    let second = read_package(&package_dir(&instance, "tasks")).unwrap();
    assert_eq!(second.manifest.version.to_string(), "0.2.0");
    assert_ne!(second.build, first.build);
    assert_eq!(fs::read(package_dir(&instance, "tasks").join("dist/index.js")).unwrap(), b"two");
    assert!(!package_dir(&instance, "tasks").join("dist/old.js").exists());

    let mut broken = package("tasks", "0.3.0");
    broken["droppen"]["id"] = serde_json::json!("Tasks");
    assert!(install(&instance, &tarball(&broken, &[("dist/index.js", b"three")])).is_err());
    let after = read_package(&package_dir(&instance, "tasks")).unwrap();
    assert_eq!(after, second, "the refused install left 0.2.0 in place");
    let leftovers = leftover_work_dirs(&instance);
    assert!(leftovers.is_empty(), "no temporary directory outlived the install: {leftovers:?}");
}

/// `.tmp-*`, `.del-*` and `.old-*` entries left beside the packages (the
/// `.lock` is expected and is not one).
fn leftover_work_dirs(instance: &Path) -> Vec<String> {
    read_dir_names(&packages_dir(instance))
        .into_iter()
        .filter(|name| name.starts_with(".tmp-") || name.starts_with(".del-") || name.starts_with(".old-"))
        .collect()
}

#[test]
fn uninstalling_removes_the_package_and_nothing_else() {
    let (_dir, instance) = temp();
    install(&instance, &tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"x")])).unwrap();
    uninstall(&instance, "tasks").unwrap();
    assert!(!package_dir(&instance, "tasks").exists());
    assert!(leftover_work_dirs(&instance).is_empty(), "the renamed-aside copy was removed too");
    assert!(matches!(uninstall(&instance, "tasks"), Err(InstallError::NotFound(_))));
    assert!(matches!(uninstall(&instance, "../x"), Err(InstallError::NotFound(_))));
}

#[test]
fn a_package_may_not_ship_the_install_record_in_any_case() {
    for name in [".droppen-install.json", ".DROPPEN-INSTALL.JSON"] {
        let message = refusal(&crate::testing::raw_tarball(&[
            Entry::file("package/package.json", package("tasks", "0.1.0").to_string().into_bytes()),
            Entry::file(format!("package/{name}"), b"{}"),
        ]));
        assert!(message.contains("reserved for the install's own record"), "{name}: {message}");
    }
}

/// tar-rs reads a GNU long-name header body whole before yielding an
/// entry, so a header that claims a gigabyte is the bomb the decompressed
/// bound exists for. The refusal must be short (the body is not echoed)
/// and must not take long.
#[test]
fn a_gnu_long_name_header_that_claims_a_gigabyte_is_refused_cheaply() {
    let started = std::time::Instant::now();
    let message = refusal(&crate::testing::raw_tarball(&[Entry::long_name(
        vec![b'a'; 2 * 1024 * 1024],
        1024 * 1024 * 1024,
    )]));
    assert!(message.len() < 1024, "the refusal echoed the header body: {} bytes", message.len());
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
}

/// The same header carrying a real (not lying) name: tar hands this module
/// the whole path, and it must be refused by length rather than copied.
#[test]
fn a_path_from_a_long_name_header_is_refused_by_length() {
    let mut name = b"package/".to_vec();
    name.extend(std::iter::repeat(b'a').take(MAX_ENTRY_PATH + 1));
    name.extend_from_slice(b".js");
    let declared = name.len() as u64;
    let message = refusal(&crate::testing::raw_tarball(&[
        Entry::long_name(name, declared),
        Entry::file("package/short.js", b"x"),
    ]));
    assert!(message.contains("path is over"), "{message}");
    assert!(message.len() < 1024, "the refusal echoed the path: {} bytes", message.len());
}

/// A path over the 200-byte message cap but under the refusal limit is
/// still the path the file is extracted to: only messages are shortened.
#[test]
fn a_long_but_legal_path_is_used_whole() {
    let (_dir, instance) = temp();
    // Over the 200-byte message cap, with every component under NAME_MAX.
    let deep = format!("dist/{}/{}.js", "a".repeat(120), "b".repeat(120));
    let mut pkg = package("tasks", "0.1.0");
    pkg["exports"] = serde_json::json!({ ".": format!("./{deep}") });
    let long = format!("package/{deep}");
    let entries = vec![
        Entry::long_name(long.clone().into_bytes(), long.len() as u64),
        Entry::file("package/short.js", b"export default {};\n".to_vec()),
        Entry::file("package/package.json", serde_json::to_vec(&pkg).unwrap()),
    ];
    let installed = install(&instance, &crate::testing::raw_tarball(&entries)).unwrap();
    assert_eq!(installed.entry, deep);
    assert!(package_dir(&instance, "tasks").join(&deep).is_file(), "the whole name was written");
}

/// The same cap holds for package.json's own strings: a header is not the
/// only place a megabyte-long name can hide.
#[test]
fn a_huge_name_in_package_json_is_not_echoed() {
    let mut pkg = package("tasks", "0.1.0");
    pkg.as_object_mut().expect("an object").remove("exports");
    pkg["main"] = serde_json::json!(format!("{}.js", "a".repeat(1024 * 1024)));
    let message = refusal(&tarball(&pkg, &[("dist/index.js", b"x")]));
    assert!(message.len() < 1024, "the refusal echoed the entry: {} bytes", message.len());
}

/// Hitting the decompression bound mid-entry is "too large", not "not a
/// gzip'd tar": the bound is checked before the tar error is reported.
#[test]
fn exceeding_the_decompression_bound_is_too_large() {
    let message = refusal(&crate::testing::streamed_long_name(
        100 * 1024 * 1024,
        MAX_DECOMPRESSED_BYTES + 1024 * 1024,
    ));
    assert!(message.contains("decompresses to more than"), "{message}");
}

/// A directory header with a 33 GiB size would have tar skip 33 GiB of
/// stream. The header is refused before any of it is read.
#[test]
fn a_directory_header_with_a_huge_size_is_refused_at_the_header() {
    let started = std::time::Instant::now();
    let message = refusal(&crate::testing::raw_tarball(&[Entry::dir_with_size(
        "package/dist",
        33 * 1024 * 1024 * 1024,
    )]));
    assert!(message.contains("carries data but is not a regular file"), "{message}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
}

/// Two installs of one id at once serialize on `plugin-packages/.lock`:
/// both succeed, one package is left, and no work directory survives.
#[test]
fn installs_of_one_id_from_two_threads_leave_one_whole_package() {
    let (_dir, instance) = temp();
    let one = tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"one")]);
    let two = tarball(&package("tasks", "0.2.0"), &[("dist/index.js", b"two")]);
    for _ in 0..50 {
        let (first_instance, second_instance) = (instance.clone(), instance.clone());
        let (first_bytes, second_bytes) = (one.clone(), two.clone());
        let first = std::thread::spawn(move || install(&first_instance, &first_bytes));
        let second = std::thread::spawn(move || install(&second_instance, &second_bytes));
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert!(first.is_ok(), "{first:?}");
        assert!(second.is_ok(), "{second:?}");
        let read = read_package(&package_dir(&instance, "tasks")).expect("one whole package");
        assert!(
            matches!(read.manifest.version.to_string().as_str(), "0.1.0" | "0.2.0"),
            "{}",
            read.manifest.version
        );
    }
    assert!(leftover_work_dirs(&instance).is_empty());
}

/// The one-step swap the install relies on where the platform has it; a
/// filesystem that refuses falls back, but this host's does not.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_platform_can_exchange_two_directories_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(left.join("was-left")).unwrap();
    fs::create_dir_all(right.join("was-right")).unwrap();
    exchange(&left, &right).expect("the platform exchanges directories");
    assert!(left.join("was-right").is_dir(), "the contents swapped");
    assert!(right.join("was-left").is_dir());
}

/// An uninstall's renamed-aside copy is swept, never put back: a
/// half-removed uninstall must not come back on the next install.
#[test]
fn an_uninstalls_aside_copy_is_swept_not_restored() {
    let (_dir, instance) = temp();
    install(&instance, &tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"x")])).unwrap();
    let parent = packages_dir(&instance);
    // What `uninstall` leaves if `remove_dir_all` fails halfway.
    let aside = parent.join(format!(".del-{}", uuid::Uuid::new_v4()));
    fs::rename(package_dir(&instance, "tasks"), &aside).unwrap();
    // Any later sweep — here the next uninstall, which then finds nothing.
    assert!(matches!(uninstall(&instance, "tasks"), Err(InstallError::NotFound(_))));
    assert!(!package_dir(&instance, "tasks").exists(), "the plugin stays uninstalled");
    assert!(!aside.exists(), "the aside copy is deleted, not restored");
}

/// An interrupted fallback swap leaves `.old-<id>.<uuid>`; the next
/// install puts it back, and stale temporaries go.
#[test]
fn a_sweep_restores_an_orphaned_old_copy_and_removes_stale_temporaries() {
    let (_dir, instance) = temp();
    install(&instance, &tarball(&package("tasks", "0.1.0"), &[("dist/index.js", b"one")])).unwrap();
    let parent = packages_dir(&instance);
    let orphan = parent.join(".old-tasks.00000000-0000-4000-8000-000000000000");
    fs::rename(package_dir(&instance, "tasks"), &orphan).unwrap();
    fs::create_dir_all(parent.join(".tmp-deadbeef")).unwrap();

    install(&instance, &tarball(&package("other", "0.1.0"), &[("dist/index.js", b"x")])).unwrap();
    assert!(package_dir(&instance, "tasks").exists(), "the orphaned copy was put back");
    assert!(!orphan.exists());
    assert!(!parent.join(".tmp-deadbeef").exists());
    assert!(leftover_work_dirs(&instance).is_empty());
}

#[test]
fn every_refusal_says_why_and_leaves_nothing_behind() {
    let js = ("dist/index.js", &b"export {};\n"[..]);
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (
            crate::testing::raw_tarball(&[Entry::symlink("package/dist/index.js", "../../../etc/passwd")]),
            "not a regular file or a directory",
        ),
        (
            crate::testing::raw_tarball(&[Entry::hardlink("package/dist/index.js", "package/package.json")]),
            "not a regular file or a directory",
        ),
        (crate::testing::raw_tarball(&[Entry::file("/etc/passwd", b"x")]), "is an absolute path"),
        (
            crate::testing::raw_tarball(&[Entry::file("package/../escape.js", b"x")]),
            "steps out of the package",
        ),
        (
            crate::testing::raw_tarball(&[Entry::file("package/dist/index.js", b"x")]),
            "no package/package.json",
        ),
        (tarball(&serde_json::json!({"version": "0.1.0"}), &[js]), "no \"droppen\" manifest"),
        (
            tarball(
                &with_manifest(serde_json::json!({"id": "Tasks", "engines": {"droppen": "^0.1.0"}})),
                &[js],
            ),
            "is not a plugin id",
        ),
        (
            tarball(
                &with_version(serde_json::json!({"id": "tasks", "engines": {"droppen": "^0.1.0"}}), "1.0"),
                &[js],
            ),
            "the droppen manifest is not one",
        ),
        (
            tarball(
                &with_manifest(
                    serde_json::json!({"id": "tasks", "version": "0.1.0", "engines": {"droppen": "^0.1.0"}, "permissions": ["files:write"]}),
                ),
                &[js],
            ),
            "unknown variant",
        ),
        (
            tarball(
                &with_manifest(serde_json::json!({"id": "tasks", "version": "0.1.0", "engines": {"droppen": "^0.1.0"}, "aliases": ["tasks"]})),
                &[js],
            ),
            "one lower-case path segment",
        ),
        (
            tarball(
                &with_manifest(serde_json::json!({"id": "tasks", "version": "0.1.0", "engines": {"droppen": "^0.1.0"}, "aliases": ["/settings"]})),
                &[js],
            ),
            "would shadow the shell's own settings",
        ),
        (
            tarball(
                &with_manifest(serde_json::json!({"id": "tasks", "version": "0.1.0", "engines": {"droppen": "^9.0.0"}})),
                &[js],
            ),
            "needs Droppen plugin SDK ^9.0.0",
        ),
        (tarball(&entry_package("../outside.js"), &[js]), "steps out of the package"),
        (tarball(&entry_package("/etc/passwd.js"), &[js]), "absolute"),
        (tarball(&entry_package("dist/index.ts"), &[js]), "not a .js or .mjs file"),
        (tarball(&entry_package("dist/missing.js"), &[js]), "does not exist"),
        (
            crate::testing::raw_tarball(&[Entry::file("other/package.json", b"{}")]),
            "not under package/",
        ),
        (
            crate::testing::raw_tarball(&[Entry::file("package/package.json", b"{}"), Entry::file("package/package.json", b"{}")]),
            "appears twice",
        ),
        (
            crate::testing::raw_tarball(&[Entry::file("package/.droppen-install.json", b"{}")]),
            "reserved for the install's own record",
        ),
        (b"not a tarball at all".to_vec(), "not a gzip'd tar"),
        (
            crate::testing::raw_tarball(&[Entry::file_with_size("package/big.bin", MAX_UNPACKED_BYTES + 1, b"")]),
            "unpacks to more than",
        ),
        // Over the tarball cap: the check runs before the gzip is read.
        (vec![0u8; MAX_TARBALL_BYTES + 1], "over"),
    ];
    for (bytes, why) in cases {
        let message = refusal(&bytes);
        assert!(message.contains(why), "{why:?} not in {message:?}");
    }
}

#[test]
fn more_than_two_thousand_files_is_refused() {
    let mut entries = vec![Entry::file("package/package.json", package("tasks", "0.1.0").to_string().into_bytes())];
    for index in 0..MAX_FILES + 1 {
        entries.push(Entry::file(format!("package/dist/{index}.js"), b"x".to_vec()));
    }
    let message = refusal(&crate::testing::raw_tarball(&entries));
    assert!(message.contains("more than 2000 files"), "{message}");
}

fn read_dir_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn with_manifest(droppen: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "name": "@x/tasks", "version": "0.1.0", "droppen": droppen })
}

fn with_version(droppen: serde_json::Value, version: &str) -> serde_json::Value {
    serde_json::json!({ "name": "@x/tasks", "version": version, "droppen": droppen })
}

fn entry_package(entry: &str) -> serde_json::Value {
    serde_json::json!({
        "name": "@x/tasks",
        "version": "0.1.0",
        "module": entry,
        "droppen": {"id": "tasks", "engines": {"droppen": "^0.1.0"}}
    })
}
