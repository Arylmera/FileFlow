use fileflow_core::config::{
    AfterImport, CardRule, CleanupPolicy, EjectPolicy, FolderRule, NameMode, RawJpeg, Route,
};
use fileflow_core::folder::{run_folder_move, undo_moves};
use fileflow_core::ingest::{
    cleanup, plan_ingest, run_ingest, scan_dates, scan_files, FailedCopy, IngestReport,
};
use fileflow_core::photos::{after_import, album_groups, build_import_script, scan_folder};
use fileflow_core::util::NameFilter;
use fileflow_core::{config::Config, layout};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn rule(sources: &[&str], dest: &str, exts: &[&str]) -> CardRule {
    CardRule {
        uuid: "TEST-UUID".into(),
        label: "Test".into(),
        sources: sources.iter().map(|s| s.to_string()).collect(),
        dest: dest.into(),
        layout: "{year}/{date} {name}".into(),
        prompt_name: true,
        name_mode: NameMode::PerDate,
        cleanup: CleanupPolicy::Ask,
        eject: EjectPolicy::Never,
        extensions: exts.iter().map(|s| s.to_string()).collect(),
        rename: String::new(),
        include: String::new(),
        exclude: String::new(),
        routes: vec![],
        backup_dest: String::new(),
        raw_jpeg: RawJpeg::Independent,
    }
}

/// Local date string (YYYY-MM-DD) for one of the fixed test mtimes, for asserting paths.
fn day_of(unix_mtime: i64) -> String {
    let (_, date) = layout::date_parts(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix_mtime as u64),
    );
    date
}

fn write_file(path: &Path, bytes: &[u8], unix_mtime: i64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    let ft = filetime::FileTime::from_unix_time(unix_mtime, 0);
    filetime::set_file_mtime(path, ft).unwrap();
}

// Two timestamps ~2 days apart → distinct local calendar dates in every timezone.
const DAY_A: i64 = 1_718_000_000; // 2024-06-10ish
const DAY_B: i64 = 1_718_200_000; // 2024-06-12ish

#[test]
fn layout_render_drops_empty_name() {
    assert_eq!(layout::render("{year}/{date} {name}", "2026", "2026-06-20", "Trip"), "2026/2026-06-20 Trip");
    assert_eq!(layout::render("{year}/{date} {name}", "2026", "2026-06-20", ""), "2026/2026-06-20");
    assert_eq!(layout::render("{date}", "2026", "2026-06-20", ""), "2026-06-20");
}

#[test]
fn scan_files_respects_globs_and_extensions() {
    let card = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"x", DAY_A);
    write_file(&root.join("DCIM/101MSDCF/b.arw"), b"x", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/c.jpg"), b"x", DAY_A); // filtered out by extensions

    let r = rule(&["DCIM/1*MSDCF"], "/tmp", &["arw"]);
    let files = scan_files(&r, root);
    assert_eq!(files.len(), 2, "glob should match both rollover dirs, jpg filtered out");
    assert!(files.iter().all(|p| p.extension().unwrap() == "arw"));
}

#[test]
fn scan_dates_groups_by_capture_date() {
    let card = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"x", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/b.arw"), b"x", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/c.arw"), b"x", DAY_B);

    let groups = scan_dates(&rule(&["DCIM/100MSDCF"], "/tmp", &["arw"]), root);
    assert_eq!(groups.len(), 2, "two distinct capture dates");
    assert_eq!(groups.iter().map(|g| g.file_count).sum::<usize>(), 3);
    assert!(groups[0].date < groups[1].date, "sorted ascending by date");
    assert_eq!(groups.iter().find(|g| g.file_count == 2).map(|_| ()), Some(()));
}

#[test]
fn run_ingest_copies_verifies_and_is_idempotent() {
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"hello", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/b.arw"), b"world!!", DAY_B);

    let r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    let names = BTreeMap::new(); // no names → folders are just date
    let plan = plan_ingest(&r, root, &names, dest.path());
    assert_eq!(plan.len(), 2);

    let report = run_ingest(&plan, |_, _| {});
    assert_eq!(report.copied.len(), 2);
    assert!(report.failed.is_empty());
    assert_eq!(report.folders.len(), 2, "two date folders created");
    // dest files exist with matching size
    for pc in &plan {
        let s = std::fs::metadata(&pc.src).unwrap().len();
        let d = std::fs::metadata(&pc.dest_path).unwrap().len();
        assert_eq!(s, d);
    }

    // Re-run: everything already present → all skipped, nothing re-copied.
    let report2 = run_ingest(&plan, |_, _| {});
    assert_eq!(report2.copied.len(), 0);
    assert_eq!(report2.skipped.len(), 2);
}

#[test]
fn render_filename_fills_seq_and_keeps_extension() {
    // {seq} is zero-padded to 4; the extension is appended, never templated.
    assert_eq!(layout::render_filename("{date}_{seq}", "2026", "2026-06-20", "", 7, "arw"), "2026-06-20_0007.arw");
    assert_eq!(layout::render_filename("{name}_{seq}", "2026", "2026-06-20", "Trip", 1, "jpg"), "Trip_0001.jpg");
    // Path separators flatten to '-' (a filename has no folders).
    assert_eq!(layout::render_filename("{year}/{seq}", "2026", "2026-06-20", "", 3, "arw"), "2026-0003.arw");
    // A template that renders to nothing — or to a traversal name — falls back to the sequence.
    assert_eq!(layout::render_filename("{name}", "2026", "2026-06-20", "", 5, "arw"), "0005.arw");
    assert_eq!(layout::render_filename("{name}", "2026", "2026-06-20", "..", 5, ""), "0005");
    assert_eq!(layout::render_filename("{name}", "2026", "2026-06-20", ".", 5, "arw"), "0005.arw");
}

#[test]
fn render_strips_parent_traversal_segments() {
    // A user-typed name with `..`/`.` cannot introduce traversal components.
    let out = layout::render("{year}/{date} {name}", "2026", "2026-06-20", "../../../Volumes/x");
    assert!(!out.split('/').any(|s| s == ".." || s == "."), "no standalone traversal segments: {out}");
    assert_eq!(layout::render("{date}/{name}", "2026", "2026-06-20", "../.."), "2026-06-20");
}

#[test]
fn name_token_cannot_escape_dest_root() {
    // The naming form is free text; a `..`-laden name must still land under the dest root.
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"x", DAY_A);

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date} {name}".into();
    let mut names = BTreeMap::new();
    names.insert(day_of(DAY_A), "../../../../escape".to_string());
    let plan = plan_ingest(&r, root, &names, dest.path());

    let dd = &plan[0].dest_dir;
    assert!(
        !dd.components().any(|c| matches!(c, std::path::Component::ParentDir)),
        "dest_dir has no `..` components: {dd:?}"
    );
    assert!(dd.starts_with(dest.path()), "dest_dir stays under the configured root: {dd:?}");
}

#[test]
fn plan_routes_split_by_extension() {
    let card = tempfile::tempdir().unwrap();
    let archive = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"raw", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/b.jpg"), b"jpg", DAY_A);

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw", "jpg"]);
    r.layout = "{date}".into();
    r.routes = vec![
        Route { extensions: vec!["arw".into()], dest: archive.path().to_string_lossy().into(), layout: "RAW".into() },
        Route { extensions: vec!["jpg".into()], dest: String::new(), layout: "jpg".into() },
    ];
    let plan = plan_ingest(&r, root, &BTreeMap::new(), dest.path());

    let arw = plan.iter().find(|p| p.src.extension().unwrap() == "arw").unwrap();
    let jpg = plan.iter().find(|p| p.src.extension().unwrap() == "jpg").unwrap();
    assert_eq!(arw.dest_path, archive.path().join("RAW/a.arw"), "RAW routed to its own root + layout");
    assert_eq!(jpg.dest_path, dest.path().join("jpg/b.jpg"), "JPG kept default root, own subfolder");
}

#[test]
fn plan_routes_fall_back_to_rule_default_when_unmatched() {
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/c.png"), b"png", DAY_A);

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &[]); // all extensions
    r.layout = "{date}".into();
    r.routes = vec![Route { extensions: vec!["arw".into()], dest: String::new(), layout: "RAW".into() }];
    let plan = plan_ingest(&r, root, &BTreeMap::new(), dest.path());

    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].dest_path, dest.path().join(day_of(DAY_A)).join("c.png"), "no route matched → rule default");
}

#[test]
fn rename_sequences_per_folder_and_copies() {
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/z.arw"), b"one", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"two!!", DAY_A); // same date → same folder

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();
    r.rename = "{date}_{seq}".into();
    let plan = plan_ingest(&r, root, &BTreeMap::new(), dest.path());

    let day = day_of(DAY_A);
    // Files are scanned sorted, so a.arw → _0001, z.arw → _0002.
    let names: Vec<_> = plan.iter().map(|p| p.dest_path.file_name().unwrap().to_str().unwrap().to_string()).collect();
    assert_eq!(names, vec![format!("{day}_0001.arw"), format!("{day}_0002.arw")]);

    let report = run_ingest(&plan, |_, _| {});
    assert_eq!(report.copied.len(), 2, "both renamed files copied");
    assert!(dest.path().join(&day).join(format!("{day}_0001.arw")).exists());
    assert!(dest.path().join(&day).join(format!("{day}_0002.arw")).exists());
}

#[test]
fn rename_with_seq_never_loses_a_file_when_set_changes() {
    // Regression: with `{seq}` the dest name comes from scan position, not the source. A
    // different, equal-sized file added before the first must be COPIED (its bytes land at
    // the destination), never skipped against the first file's bytes (which cleanup would
    // then delete from the card).
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/m_a.arw"), b"AAAAA", DAY_A); // 5 bytes

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();
    r.rename = "{seq}".into();
    let day = day_of(DAY_A);

    run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(std::fs::read(dest.path().join(&day).join("0001.arw")).unwrap(), b"AAAAA");

    write_file(&root.join("DCIM/100MSDCF/a_x.arw"), b"BBBBB", DAY_A); // same size, sorts earlier
    let report = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});

    assert!(
        report.copied.iter().any(|p| p.ends_with("DCIM/100MSDCF/a_x.arw")),
        "the newcomer is copied, not silently skipped against the other file's bytes"
    );
    let contents: Vec<Vec<u8>> = std::fs::read_dir(dest.path().join(&day))
        .unwrap().flatten().map(|e| std::fs::read(e.path()).unwrap()).collect();
    assert!(contents.iter().any(|c| c == b"BBBBB"), "newcomer's bytes are physically at the destination");
    assert!(contents.iter().any(|c| c == b"AAAAA"), "the first file is still present too");
}

#[test]
fn rename_reimport_is_idempotent() {
    // Re-importing the same card with a rename template skips everything (content match),
    // never minting fresh {seq} numbers that duplicate the files.
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/f_a.arw"), b"hello", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/f_b.arw"), b"world!!", DAY_A);

    let mut r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();
    r.rename = "{seq}".into();
    let day = day_of(DAY_A);

    let report1 = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report1.copied.len(), 2);

    let report2 = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report2.copied.len(), 0, "re-import copies nothing");
    assert_eq!(report2.skipped.len(), 2, "both recognised as already present");
    assert_eq!(std::fs::read_dir(dest.path().join(&day)).unwrap().count(), 2, "no duplicate copies");
}

#[test]
fn colliding_source_names_both_survive() {
    // Two rollover dirs hold a same-named, different file. Both must land (one de-collided),
    // and a re-run must recognise both as already present.
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/x.arw"), b"first", DAY_A);
    write_file(&root.join("DCIM/101MSDCF/x.arw"), b"second!!", DAY_A); // different content + size

    let mut r = rule(&["DCIM/1*MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();
    let day = day_of(DAY_A);

    let report = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report.copied.len(), 2, "both rollover files copied");
    let contents: Vec<Vec<u8>> = std::fs::read_dir(dest.path().join(&day))
        .unwrap().flatten().map(|e| std::fs::read(e.path()).unwrap()).collect();
    assert!(contents.iter().any(|c| c == b"first") && contents.iter().any(|c| c == b"second!!"), "both present");

    let report2 = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report2.skipped.len(), 2, "re-run recognises both via the same de-collision chain");
}

#[test]
fn identical_content_distinct_sources_both_kept() {
    // Two distinct card files (rollover dirs) with byte-IDENTICAL content must each get their
    // own copy, not collapse to one — else cleanup deletes a source whose only dest copy
    // belongs to a different source. (Content match alone is not source identity.)
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/x.arw"), b"IDENTICAL", DAY_A);
    write_file(&root.join("DCIM/101MSDCF/x.arw"), b"IDENTICAL", DAY_A);

    let mut r = rule(&["DCIM/1*MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();

    let report = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report.copied.len(), 2, "both distinct sources copied, not deduped");
    assert_eq!(std::fs::read_dir(dest.path().join(day_of(DAY_A))).unwrap().count(), 2, "two files for two sources");
    assert!(report.is_clean(), "cleanup would delete both sources — both have their own copy");
}

#[test]
fn identical_content_not_collapsed_against_preexisting_copy() {
    // Dest already holds the file (a prior import). The card now has TWO identical-content
    // sources with that name: one matches the pre-existing copy (skip), the other gets its
    // own fresh copy rather than also skipping against that single pre-existing file.
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    let day = day_of(DAY_A);
    write_file(&dest.path().join(&day).join("x.arw"), b"SAME", DAY_A); // pre-existing
    write_file(&root.join("DCIM/100MSDCF/x.arw"), b"SAME", DAY_A);
    write_file(&root.join("DCIM/101MSDCF/x.arw"), b"SAME", DAY_A);

    let mut r = rule(&["DCIM/1*MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    r.layout = "{date}".into();
    let report = run_ingest(&plan_ingest(&r, root, &BTreeMap::new(), dest.path()), |_, _| {});
    assert_eq!(report.copied.len() + report.skipped.len(), 2, "both sources accounted for");
    assert_eq!(std::fs::read_dir(dest.path().join(&day)).unwrap().count(), 2, "pre-existing + one fresh = 2");
}

#[test]
fn cleanup_deletes_only_when_fully_clean() {
    let card = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let root = card.path();
    write_file(&root.join("DCIM/100MSDCF/a.arw"), b"hello", DAY_A);

    let r = rule(&["DCIM/100MSDCF"], dest.path().to_str().unwrap(), &["arw"]);
    let plan = plan_ingest(&r, root, &BTreeMap::new(), dest.path());
    let report = run_ingest(&plan, |_, _| {});
    assert!(report.is_clean());

    let deleted = cleanup(&report).unwrap();
    assert_eq!(deleted.deleted.len(), 1);
    assert!(deleted.failed.is_empty());
    assert!(!root.join("DCIM/100MSDCF/a.arw").exists(), "source removed after verified copy");
}

#[test]
fn cleanup_blocked_leaves_card_untouched() {
    // A surviving copy plus a failure: cleanup must delete nothing.
    let card = tempfile::tempdir().unwrap();
    let src = card.path().join("a.arw");
    write_file(&src, b"hello", DAY_A);

    let report = IngestReport {
        copied: vec![src.clone()],
        skipped: vec![],
        folders: vec![],
        failed: vec![FailedCopy { src: PathBuf::from("/nope/b.arw"), error: "boom".into() }],
        ..Default::default()
    };
    assert!(cleanup(&report).is_err(), "any failure blocks cleanup");
    assert!(src.exists(), "no source deleted when the set is not fully clean");
}

#[test]
fn photos_script_sets_skip_flag_and_escapes() {
    let files = vec![PathBuf::from("/a/b c.jpg")];
    let yes = build_import_script(&files, Some("My \"Album\""), true);
    // "skip check" skips the check: to leave duplicates out, the check must run.
    assert!(yes.contains("skip check duplicates false"));
    assert!(yes.contains(r#"album "My \"Album\"""#), "album name escaped");
    assert!(yes.contains(r#"POSIX file "/a/b c.jpg""#));

    let no = build_import_script(&files, Some("Lightroom"), false);
    assert!(no.contains("skip check duplicates true"));
}

#[test]
fn photos_library_script_has_no_album() {
    let files = vec![PathBuf::from("/a/b.jpg")];
    let s = build_import_script(&files, None, true);
    assert!(s.contains("to import {item n of theFiles} skip"), "{s}");
    assert!(s.contains("skip check duplicates false"));
    assert!(!s.contains("into theAlbum"), "library import must not target an album");
    assert!(!s.contains("make new album"));
}

#[test]
fn album_groups_split_by_date_template() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.jpg");
    let b = dir.path().join("b.jpg");
    let c = dir.path().join("c.jpg");
    write_file(&a, b"x", DAY_A);
    write_file(&b, b"x", DAY_A);
    write_file(&c, b"x", DAY_B);

    let by_date = album_groups(&[a.clone(), b.clone(), c.clone()], "{date}", &BTreeMap::new());
    assert_eq!(by_date.len(), 2, "two distinct capture dates → two albums");
    assert_eq!(by_date.values().map(|v| v.len()).sum::<usize>(), 3);

    let by_year = album_groups(&[a, b, c], "{year}", &BTreeMap::new());
    assert_eq!(by_year.len(), 1, "same year → one album");
}

#[test]
fn album_groups_fills_name_token() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.jpg");
    write_file(&a, b"x", DAY_A);
    let (_, date) = fileflow_core::layout::date_parts(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(DAY_A as u64),
    );
    let mut names = BTreeMap::new();
    names.insert(date.clone(), "Holiday".to_string());

    let groups = album_groups(&[a], "{date} {name}", &names);
    assert!(
        groups.contains_key(&format!("{date} Holiday")),
        "album name uses the {{date}} {{name}} pattern"
    );
}

#[test]
fn after_import_archive_moves_files() {
    let dir = tempfile::tempdir().unwrap();
    let exp = dir.path().join("export/a.jpg");
    write_file(&exp, b"img", DAY_A);
    let archive = dir.path().join("export/_imported");

    after_import(std::slice::from_ref(&exp), AfterImport::Archive, &archive);
    assert!(!exp.exists(), "source moved out");
    assert!(archive.join("a.jpg").exists(), "file landed in archive");
}

fn folder_rule(watch: &str, dest: &str) -> FolderRule {
    FolderRule {
        id: String::new(),
        label: "t".into(),
        watch: watch.into(),
        extensions: vec![],
        include: String::new(),
        exclude: String::new(),
        recursive: false,
        target: fileflow_core::config::Destination::Folder {
            dest: dest.into(),
            layout: "{date}".into(),
        },
    }
}

#[test]
fn folder_move_relocates_into_dated_dest() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("incoming");
    let dest = dir.path().join("sorted");
    std::fs::create_dir_all(&watch).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    let a = watch.join("a.jpg");
    write_file(&a, b"x", DAY_A);

    let report =
        run_folder_move(&folder_rule(watch.to_str().unwrap(), dest.to_str().unwrap()), &Default::default(), |_, _| {})
            .unwrap();
    assert_eq!(report.moved.len(), 1);
    assert!(report.failed.is_empty());
    assert!(!a.exists(), "source file moved out");
    let (_, date) = fileflow_core::layout::date_parts(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(DAY_A as u64),
    );
    assert!(dest.join(&date).join("a.jpg").exists(), "moved into a dated subfolder");
}

#[test]
fn folder_move_emits_final_progress_tick() {
    // The UI strip clears only on done >= total, so the last callback must be (total, total).
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("incoming");
    let dest = dir.path().join("sorted");
    std::fs::create_dir_all(&watch).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    write_file(&watch.join("a.jpg"), b"x", DAY_A);

    let mut ticks = Vec::new();
    run_folder_move(&folder_rule(watch.to_str().unwrap(), dest.to_str().unwrap()), &Default::default(), |d, t| {
        ticks.push((d, t))
    })
    .unwrap();
    assert_eq!(ticks.last(), Some(&(1, 1)), "final tick clears the progress strip");
}

#[test]
fn folder_move_errors_when_dest_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("incoming");
    std::fs::create_dir_all(&watch).unwrap();
    write_file(&watch.join("a.jpg"), b"x", DAY_A);

    let missing = dir.path().join("does-not-exist");
    let r = run_folder_move(&folder_rule(watch.to_str().unwrap(), missing.to_str().unwrap()), &Default::default(), |_, _| {});
    assert!(r.is_err(), "missing dest root → error");
    assert!(watch.join("a.jpg").exists(), "source untouched when dest unavailable");
}

#[test]
fn config_roundtrips_through_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default();
    let mut card = rule(&["DCIM/100MSDCF"], "~/dest", &["arw", "jpg"]);
    card.rename = "{date}_{seq}".into();
    card.routes = vec![Route { extensions: vec!["arw".into()], dest: "~/raw".into(), layout: "RAW".into() }];
    cfg.cards.push(card);
    cfg.save(&path).unwrap();

    // Routes nest as `[[card.routes]]` — the field name must match the TS IPC key (no rename).
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("[[card.routes]]"), "routes serialize under the `routes` key:\n{written}");
    assert!(!written.contains("[[card.route]]"), "no legacy `route` key");

    let back = Config::load(&path).unwrap();
    assert_eq!(back.cards.len(), 1);
    assert_eq!(back.cards[0].uuid, "TEST-UUID");
    assert_eq!(back.cards[0].extensions, vec!["arw", "jpg"]);
    assert_eq!(back.cards[0].rename, "{date}_{seq}");
    assert_eq!(back.cards[0].routes.len(), 1);
    assert_eq!(back.cards[0].routes[0].dest, "~/raw");

    // Missing file → default, not an error.
    let absent = Config::load(&dir.path().join("nope.toml")).unwrap();
    assert!(absent.cards.is_empty());

    // A config written before this feature (no `rename`/`routes`) still loads.
    let legacy = dir.path().join("legacy.toml");
    std::fs::write(&legacy, "[[card]]\nuuid = \"U\"\nsources = [\"DCIM/100MSDCF\"]\ndest = \"~/d\"\n").unwrap();
    let old = Config::load(&legacy).unwrap();
    assert_eq!(old.cards.len(), 1);
    assert!(old.cards[0].rename.is_empty() && old.cards[0].routes.is_empty());
}

#[test]
fn scan_folder_skips_files_still_being_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_file(&root.join("settled.jpg"), b"x", DAY_A); // old mtime → settled
    std::fs::write(root.join("writing.jpg"), b"x").unwrap(); // fresh mtime → skipped

    let files = scan_folder(root, &["jpg".into()], &NameFilter::default());
    assert_eq!(files.len(), 1, "only the settled file is returned");
    assert_eq!(files[0].file_name().unwrap(), "settled.jpg");
}

#[test]
fn scan_folder_skips_a_file_that_grows_during_the_recheck() {
    // A large/slow write that's quiet for >2s but still growing must be skipped, so a
    // half-written file is never handed to Photos (the >100MB metadata-warning case).
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let export = root.join("export.jpg");
    write_file(&export, b"partial", DAY_A); // old mtime → passes the quiet gate

    // A writer appends more bytes shortly after the scan samples the size.
    let target = export.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&target).unwrap();
        f.write_all(b"...the rest of a big file...").unwrap();
    });

    let files = scan_folder(&root, &["jpg".into()], &NameFilter::default());
    writer.join().unwrap();
    assert!(files.is_empty(), "a file still growing across the re-check is skipped");
}

#[test]
fn name_filter_include_exclude_and_fail_closed() {
    let f = NameFilter::compile("^IMG_", "_thumb").unwrap();
    assert!(f.accepts(Path::new("/x/IMG_1.jpg")));
    assert!(!f.accepts(Path::new("/x/other.jpg")), "not matched by include");
    assert!(!f.accepts(Path::new("/x/IMG_1_thumb.jpg")), "matched by exclude wins");

    // Unset filter (and Default) accept everything.
    assert!(NameFilter::default().accepts(Path::new("/x/anything.bin")));

    // An unset filter is a true no-op — it accepts even non-UTF8 names (which a regex
    // can't be tested against). Once a pattern is set, an untestable name is rejected.
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(OsStr::from_bytes(b"/x/\xff\xfe.jpg"));
        assert!(NameFilter::default().accepts(&bad), "no patterns set = pass-through");
        assert!(!NameFilter::compile("^IMG_", "").unwrap().accepts(&bad));
    }

    // Invalid regex: compile errors, and compile_or_deny denies everything (fail closed).
    assert!(NameFilter::compile("(", "").is_err());
    assert!(!NameFilter::compile_or_deny("(", "").accepts(Path::new("/x/anything.bin")));
}

#[test]
fn scan_files_whitelists_and_blacklists_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_file(&root.join("DCIM/100MSDCF/IMG_001.jpg"), b"a", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/IMG_001_thumb.jpg"), b"b", DAY_A);
    write_file(&root.join("DCIM/100MSDCF/scratch.jpg"), b"c", DAY_A);

    let mut r = rule(&["DCIM/100MSDCF"], "/tmp/out", &["jpg"]);
    r.include = "^IMG_".into(); // only IMG_*
    r.exclude = "_thumb".into(); // …but not thumbnails
    let names: Vec<_> = scan_files(&r, root)
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(names, vec!["IMG_001.jpg"], "whitelist ∩ not-blacklist");
}

#[test]
fn scan_files_bad_regex_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_file(&root.join("DCIM/100MSDCF/IMG_001.jpg"), b"a", DAY_A);
    let mut r = rule(&["DCIM/100MSDCF"], "/tmp/out", &["jpg"]);
    r.include = "(".into(); // invalid → deny all (fail closed)
    assert!(scan_files(&r, root).is_empty());
}

#[test]
fn scan_folder_applies_name_filter() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_file(&root.join("keep.jpg"), b"x", DAY_A);
    write_file(&root.join("draft_skip.jpg"), b"x", DAY_A);

    let filter = NameFilter::compile("", "^draft_").unwrap();
    let files = scan_folder(root, &["jpg".into()], &filter);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_name().unwrap(), "keep.jpg");
}

#[test]
fn folder_move_never_overwrites_and_dedups_identical() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("incoming");
    let dest = dir.path().join("sorted");
    std::fs::create_dir_all(&dest).unwrap();
    let day = dest.join(day_of(DAY_A));
    // A different file already holds the name, and an identical one holds another.
    write_file(&day.join("a.jpg"), b"OLD", DAY_A);
    write_file(&day.join("b.jpg"), b"same", DAY_A);
    write_file(&watch.join("a.jpg"), b"NEW", DAY_A);
    write_file(&watch.join("b.jpg"), b"same", DAY_A);

    let rule = folder_rule(watch.to_str().unwrap(), dest.to_str().unwrap());
    let report = run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap();
    assert!(report.failed.is_empty());
    assert_eq!(std::fs::read(day.join("a.jpg")).unwrap(), b"OLD", "existing file untouched");
    assert_eq!(std::fs::read(day.join("a-1.jpg")).unwrap(), b"NEW", "new file de-collided");
    assert!(!watch.join("b.jpg").exists(), "identical source removed");
    assert!(!day.join("b-1.jpg").exists(), "no duplicate for identical content");
}

#[test]
fn folder_move_undo_puts_files_back_and_ignore_skips_them() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("incoming");
    let dest = dir.path().join("sorted");
    std::fs::create_dir_all(&dest).unwrap();
    let a = watch.join("a.jpg");
    write_file(&a, b"x", DAY_A);
    let rule = folder_rule(watch.to_str().unwrap(), dest.to_str().unwrap());

    let report = run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap();
    assert!(!a.exists());
    let back = undo_moves(&report.moved);
    assert!(back.failed.is_empty() && a.exists(), "file restored to its source");

    let ignore = [(a.clone(), fileflow_core::util::Stamp::of(&a).unwrap())].into();
    let again = run_folder_move(&rule, &ignore, |_, _| {}).unwrap();
    assert!(again.moved.is_empty() && a.exists(), "an undone file isn't moved again");
}

#[test]
fn recursive_scan_descends_but_skips_nested_destination() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("in");
    let dest = watch.join("sorted"); // destination nested inside the watch folder
    std::fs::create_dir_all(&dest).unwrap();
    write_file(&watch.join("sub/a.jpg"), b"x", DAY_A);
    write_file(&dest.join("old.jpg"), b"y", DAY_A);

    let mut rule = folder_rule(watch.to_str().unwrap(), dest.to_str().unwrap());
    let flat = run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap();
    assert!(flat.moved.is_empty(), "top level only by default");

    rule.recursive = true;
    let deep = run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap();
    assert_eq!(deep.moved.len(), 1, "subfolder file moved, destination not rescanned");
    assert!(dest.join("old.jpg").exists());
}

#[test]
fn raw_jpeg_pairs_share_route_and_seq_or_skip_the_jpeg() {
    let card = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let raw_dest = tempfile::tempdir().unwrap();
    for n in ["DSC1.ARW", "DSC1.JPG", "DSC2.JPG"] {
        write_file(&card.path().join("DCIM").join(n), n.as_bytes(), DAY_A);
    }
    let mut r = rule(&["DCIM"], out.path().to_str().unwrap(), &[]);
    r.rename = "{seq}".into();
    r.routes = vec![Route { extensions: vec!["arw".into()], dest: raw_dest.path().to_str().unwrap().into(), layout: String::new() }];

    r.raw_jpeg = RawJpeg::Together;
    let plan = plan_ingest(&r, card.path(), &BTreeMap::new(), out.path());
    let find = |n: &str| plan.iter().find(|p| p.src.ends_with(n)).unwrap();
    assert_eq!(find("DSC1.JPG").root, raw_dest.path(), "paired JPEG follows its RAW's route");
    assert_eq!(find("DSC1.JPG").dest_path.file_stem(), find("DSC1.ARW").dest_path.file_stem(), "pair shares {{seq}}");
    assert_eq!(find("DSC2.JPG").root, out.path(), "lone JPEG keeps the default route");

    r.raw_jpeg = RawJpeg::SkipJpeg;
    let plan = plan_ingest(&r, card.path(), &BTreeMap::new(), out.path());
    assert_eq!(plan.len(), 2, "JPEG with a RAW twin is skipped");
    assert!(plan.iter().all(|p| !p.src.ends_with("DSC1.JPG")));
}

#[test]
fn backup_plan_mirrors_into_one_root() {
    let card = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    write_file(&card.path().join("DCIM/a.arw"), b"a", DAY_A);
    let mut r = rule(&["DCIM"], out.path().to_str().unwrap(), &[]);
    r.routes = vec![Route { extensions: vec!["arw".into()], dest: "/elsewhere".into(), layout: "RAW/{date}".into() }];
    r.backup_dest = backup.path().to_str().unwrap().into();
    let (_, plan) = fileflow_core::ingest::plan_with_backup(&r, card.path(), &BTreeMap::new(), out.path());
    assert_eq!(plan[0].dest_path, backup.path().join("RAW").join(day_of(DAY_A)).join("a.arw"));
    fileflow_core::ingest::check_space(&plan).unwrap();
}

#[test]
fn exif_datetime_parses_and_rejects_unset_clock() {
    let c = layout::parse_exif_datetime("2026:06:20 14:03:22").unwrap();
    assert_eq!((c.year.as_str(), c.date.as_str(), c.time.as_str()), ("2026", "2026-06-20", "140322"));
    assert!(layout::parse_exif_datetime("0000:00:00 00:00:00").is_none());
    assert!(layout::parse_exif_datetime("").is_none());
}

#[test]
fn filename_template_takes_capture_tokens() {
    let cap = layout::Capture { year: "2026".into(), date: "2026-06-20".into(), time: "140322".into(), camera: "ILCE-7M4".into() };
    assert_eq!(
        layout::render_filename_cap("{date}_{time}_{camera}_{orig}_{seq}", &cap, "", 2, "arw", "DSC0001"),
        "2026-06-20_140322_ILCE-7M4_DSC0001_0002.arw"
    );
}

/// A minimal little-endian TIFF (the container ARW/NEF/DNG use) with Model in IFD0 and
/// DateTimeOriginal in the Exif IFD.
fn tiff_with_exif(model: &str, when: &str) -> Vec<u8> {
    let mut b = Vec::new();
    let u16le = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_le_bytes());
    let u32le = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let (exif_ifd, dto_at) = (38u32, 56u32);
    let model_at = dto_at + when.len() as u32 + 1;
    b.extend_from_slice(b"II");
    u16le(&mut b, 42);
    u32le(&mut b, 8);
    // IFD0: Model (ASCII), ExifIFDPointer (LONG)
    u16le(&mut b, 2);
    for (tag, typ, count, val) in [(0x0110u16, 2u16, model.len() as u32 + 1, model_at), (0x8769, 4, 1, exif_ifd)] {
        u16le(&mut b, tag);
        u16le(&mut b, typ);
        u32le(&mut b, count);
        u32le(&mut b, val);
    }
    u32le(&mut b, 0);
    // Exif IFD: DateTimeOriginal
    u16le(&mut b, 1);
    u16le(&mut b, 0x9003);
    u16le(&mut b, 2);
    u32le(&mut b, when.len() as u32 + 1);
    u32le(&mut b, dto_at);
    u32le(&mut b, 0);
    b.extend_from_slice(when.as_bytes());
    b.push(0);
    b.extend_from_slice(model.as_bytes());
    b.push(0);
    b
}

#[test]
fn capture_date_comes_from_exif_over_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("DSC0001.ARW");
    write_file(&raw, &tiff_with_exif("ILCE-7M4", "2021:03:04 05:06:07"), DAY_A);
    let cap = layout::capture_of(&raw).unwrap();
    assert_eq!(cap.date, "2021-03-04", "EXIF date wins over the 2024 mtime");
    assert_eq!(cap.time, "050607");
    assert_eq!(cap.camera, "ILCE-7M4");

    let plain = dir.path().join("note.jpg");
    write_file(&plain, b"not really a jpeg", DAY_A);
    assert_eq!(layout::capture_of(&plain).unwrap().date, day_of(DAY_A), "no EXIF → mtime");
}

#[test]
fn every_destination_is_checked_before_the_card_is_read() {
    use fileflow_core::ingest::resolve_dest;
    use fileflow_core::Error;
    let card = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let on_card = card.path().join("copies");
    std::fs::create_dir(&on_card).unwrap();
    let text = |p: &Path| p.to_str().unwrap().to_string();
    let missing = text(&out.path().join("missing"));
    let good = rule(&["DCIM"], &text(out.path()), &[]);
    assert_eq!(resolve_dest(&good, card.path()).unwrap(), out.path());

    // The same two refusals apply to the destination, each route, and the backup.
    let with = |bad: &str| {
        let mut dest = good.clone();
        dest.dest = bad.into();
        let mut route = good.clone();
        route.routes = vec![Route::default(), Route { dest: bad.into(), ..Default::default() }];
        let mut backup = good.clone();
        backup.backup_dest = bad.into();
        [dest, route, backup]
    };
    for r in with(&missing) {
        assert!(matches!(resolve_dest(&r, card.path()), Err(Error::DestUnavailable(_))));
    }
    for r in with(&text(&on_card)) {
        assert!(matches!(resolve_dest(&r, card.path()), Err(Error::DestInsideCard(_))));
    }
    assert!(!out.path().join("missing").exists(), "a missing root is never created");

    // Spaces are no backup folder, here as in the plan.
    let mut spaces = good.clone();
    spaces.backup_dest = "  ".into();
    assert!(resolve_dest(&spaces, card.path()).is_ok());
}

#[test]
fn space_check_adds_up_new_files_and_ignores_present_ones() {
    use fileflow_core::ingest::{check_space, PlannedCopy};
    use fileflow_core::util::available_space;
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("big.bin");
    let len: u64 = 256 * 1024 * 1024;
    std::fs::File::create(&src).unwrap().set_len(len).unwrap(); // sized, never written
    let copy_to = |name: String| PlannedCopy {
        src: src.clone(),
        root: dir.path().into(),
        folder: String::new(),
        dest_dir: dir.path().into(),
        dest_path: dir.path().join(name),
    };
    check_space(&[copy_to("one.bin".into())]).unwrap();
    // One copy more than the disk has room for, with a margin for other programs.
    let copies = available_space(dir.path()).unwrap() * 2 / len + 2;
    let plan: Vec<_> = (0..copies).map(|i| copy_to(format!("{i}.bin"))).collect();
    let err = check_space(&plan).unwrap_err();
    assert!(matches!(err, fileflow_core::Error::NoSpace { needed, .. } if needed == copies * len), "{err}");
    // The same number of copies that are already there needs no room.
    let present: Vec<_> = (0..copies).map(|_| copy_to("big.bin".into())).collect();
    check_space(&present).unwrap();
}

#[test]
fn after_import_delete_and_leave() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.jpg");
    write_file(&f, b"x", DAY_A);
    after_import(std::slice::from_ref(&f), AfterImport::Leave, dir.path());
    assert!(f.exists());
    after_import(std::slice::from_ref(&f), AfterImport::Delete, dir.path());
    assert!(!f.exists());
}

#[test]
fn a_card_rule_with_every_field_set_survives_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut card = rule(&["DCIM"], "~/dest", &["arw"]);
    card.routes = vec![Route { extensions: vec!["arw".into()], dest: "~/raw".into(), layout: "RAW".into() }];
    // These two are declared after the `routes` array of tables.
    card.backup_dest = "~/backup".into();
    card.raw_jpeg = RawJpeg::SkipJpeg;
    let cfg = Config { cards: vec![card.clone(), card], ..Default::default() };
    cfg.save(&path).unwrap();
    // Debug shows the struct itself, so a field that serde skips is seen as lost.
    assert_eq!(format!("{:?}", Config::load(&path).unwrap()), format!("{cfg:?}"));
}

#[test]
fn writable_checks_of_one_folder_do_not_disturb_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let all_true = std::thread::scope(|s| {
        let checks: Vec<_> =
            (0..8).map(|_| s.spawn(|| (0..200).all(|_| fileflow_core::ingest::is_writable_dir(dir.path())))).collect();
        checks.into_iter().all(|c| c.join().unwrap())
    });
    assert!(all_true, "a writable folder was reported as not writable");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "a probe file was left");
}

#[test]
fn has_dated_files_agrees_with_scan_dates() {
    let dir = tempfile::tempdir().unwrap();
    let r = rule(&["DCIM"], "/out", &["arw"]);
    let agree = |expected: bool| {
        assert_eq!(fileflow_core::ingest::has_dated_files(&r, dir.path()), expected);
        assert_eq!(!scan_dates(&r, dir.path()).is_empty(), expected);
    };
    agree(false); // no source folder
    write_file(&dir.path().join("DCIM/a.txt"), b"x", DAY_A);
    agree(false); // nothing the rule wants
    write_file(&dir.path().join("DCIM/a.arw"), b"x", DAY_A);
    agree(true);
}

#[test]
fn an_atomic_write_that_fails_keeps_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fileflow_core::util::write_atomic(&path, b"old").unwrap();
    fileflow_core::util::write_atomic(&path, b"new").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");

    // The target can't be replaced: the error comes back and no temporary file stays.
    let blocked = dir.path().join("blocked");
    std::fs::create_dir_all(blocked.join("x")).unwrap();
    assert!(fileflow_core::util::write_atomic(&blocked, b"new").is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn cleanup_keeps_a_file_that_changed_since_it_was_copied() {
    let (card, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (same, new) = (card.path().join("DCIM/a.arw"), card.path().join("DCIM/b.arw"));
    write_file(&same, b"first", 1_718_000_000);
    write_file(&new, b"first", 1_718_000_000);
    let plan = plan_ingest(&rule(&["DCIM"], "/", &[]), card.path(), &BTreeMap::new(), dest.path());
    let report = run_ingest(&plan, |_, _| {});
    assert_eq!(report.copied.len(), 2);

    // The card went back to the camera, which used a name again for a photo of the same size.
    write_file(&new, b"other", 1_718_090_000);
    let done = cleanup(&report).unwrap();
    assert_eq!(done.deleted, vec![same]);
    assert_eq!(done.failed.len(), 1);
    assert_eq!(std::fs::read(&new).unwrap(), b"other");
}

#[test]
fn only_a_clear_answer_of_photos_counts_as_imported() {
    use fileflow_core::photos::{import_to_photos, AlbumTarget};
    let files: Vec<PathBuf> = (1..=7).map(|n| PathBuf::from(format!("/in/{n}.jpg"))).collect();
    // 1 imported, 2 a duplicate, 3 refused, 4 and 5 gave no result, 6 is garbled, 7 has no line.
    let answers = "1 ok\n2 none\n3 error -43 File not found\n4 error -2753 no value\n5 error -2763 no result\n6 okay\n\n";
    let library = AlbumTarget::Library;
    let rep = import_to_photos(&files, &library, true, |script| {
        assert!(script.contains("if errorCode is -1743 then error"), "a refusal must stop the script");
        Ok(answers.to_string())
    })
    .unwrap();
    assert_eq!(rep.imported, files[..1]);
    assert_eq!(rep.failed, [(files[2].clone(), "-43 File not found".to_string())]);
    assert_eq!(rep.unconfirmed, [&files[1..2], &files[3..]].concat());
    assert_eq!(rep.left_out, [&files[1..2], &files[3..5]].concat(), "a missing or garbled line is no answer");

    let silent = import_to_photos(&files, &library, true, |_| Ok(String::new())).unwrap();
    assert!(silent.imported.is_empty() && silent.unconfirmed.len() == 7 && silent.left_out.is_empty(), "no answer confirms nothing");
}

#[test]
fn an_album_that_fails_does_not_undo_the_others() {
    use fileflow_core::photos::{import_to_photos, AlbumTarget};
    use fileflow_core::Error;
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<_> = [DAY_A, DAY_B].iter().map(|day| dir.path().join(format!("{day}.jpg"))).collect();
    write_file(&files[0], b"x", DAY_A);
    write_file(&files[1], b"x", DAY_B);
    let by_date = AlbumTarget::Template { template: "{date}".into(), names: BTreeMap::new() };

    // Either album can be the bad one: the other keeps its result.
    for bad in 0..2 {
        let mut calls = 0;
        let rep = import_to_photos(&files, &by_date, true, |script| {
            calls += 1;
            if script.contains(&format!("{}", files[bad].display()).replace('\\', "\\\\")) {
                return Err(Error::Osascript("album is locked".into()));
            }
            Ok("1 ok\n".into())
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(rep.imported, [files[1 - bad].clone()]);
        assert_eq!(rep.failed.len(), 1);
        assert_eq!(rep.failed[0].0, files[bad]);
        assert!(rep.failed[0].1.contains("album is locked"));
    }

    // Nothing got through: that is an error, and a missing permission is asked for only once.
    let mut calls = 0;
    let refused = import_to_photos(&files, &by_date, true, |_| {
        calls += 1;
        Err(Error::PhotosNotAuthorized)
    });
    assert!(matches!(refused, Err(Error::PhotosNotAuthorized)));
    assert_eq!(calls, 1);
}

#[test]
fn a_file_that_cannot_be_cleaned_up_does_not_stop_the_others() {
    for action in [AfterImport::Delete, AfterImport::Archive] {
        let dir = tempfile::tempdir().unwrap();
        let (gone, last) = (dir.path().join("in/gone.jpg"), dir.path().join("in/last.jpg"));
        write_file(&last, b"x", DAY_A);
        let kept = after_import(&[gone.clone(), last.clone()], action, &dir.path().join("archive"));
        assert_eq!(kept.iter().map(|f| &f.src).collect::<Vec<_>>(), [&gone]);
        assert!(!kept[0].error.is_empty());
        assert!(!last.exists(), "the next file is still handled");
    }
}

#[test]
fn a_destination_around_the_watch_folder_does_not_hide_its_subfolders() {
    let dir = tempfile::tempdir().unwrap();
    let watch = dir.path().join("in");
    write_file(&watch.join("a.txt"), b"a", DAY_A);
    write_file(&watch.join("sub/b.txt"), b"b", DAY_A);
    let mut rule = folder_rule(watch.to_str().unwrap(), dir.path().to_str().unwrap());
    rule.recursive = true;
    let done = run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap();
    assert_eq!((done.moved.len(), done.failed.len()), (2, 0));

    // A layout that leads back into the watch folder: a file that is there already stays, and
    // is not counted as moved again and again.
    rule.target = fileflow_core::config::Destination::Folder { dest: dir.path().to_str().unwrap().into(), layout: "in/{year}".into() };
    write_file(&watch.join("c.txt"), b"c", DAY_A);
    assert_eq!(run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap().moved.len(), 1);
    assert!(run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap().moved.is_empty());

    // Also when the destination is written in another way.
    let roundabout = watch.join("..").display().to_string();
    rule.target = fileflow_core::config::Destination::Folder { dest: roundabout, layout: "in/{year}".into() };
    assert!(run_folder_move(&rule, &Default::default(), |_, _| {}).unwrap().moved.is_empty());
}
