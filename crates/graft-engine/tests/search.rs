//! `Search` (WI-4982): matches, filters, paging and the per-call budget,
//! each run against the memory and SQLite stores.

mod common;

use common::*;
use graft_engine::EngineConfig;
use graft_model::ChangesetId;
use graft_proto::types::*;
use graft_proto::{ApiError, RepoApi};
use graft_store::MetaStore;

on_both_stores!(
    search_finds_lines_with_filters_and_context,
    search_pages_by_match_limit_without_loss,
    search_skips_binary_files,
    search_refuses_bad_input_and_missing_scope,
);

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("README.md", b"graft\nfind_me here\n"),
        (
            "src/lib.rs",
            b"fn a() {}\nfn find_me() {}\n// FIND_ME loud\nfn b() {}\n",
        ),
        ("src/x/deep.rs", b"find_me deep\n"),
        ("docs/find.txt", b"nothing\nfind_me in docs\n"),
    ]
}

fn setup<M: MetaStore>(repo: &Repo<'_, M>) -> ChangesetId {
    repo.commit(vec![], &files(), &[]).id
}

fn req(repo: &str, at: ChangesetId, pattern: &str) -> Search {
    Search {
        repo: repo.to_owned(),
        at,
        pattern: pattern.to_owned(),
        regex: false,
        ignore_case: false,
        paths: vec![],
        globs: vec![],
        context: 0,
        page: Page::default(),
    }
}

fn hits(r: &SearchResult) -> Vec<(String, u32)> {
    r.matches
        .iter()
        .map(|m| (m.path.to_string(), m.line))
        .collect()
}

fn search_finds_lines_with_filters_and_context<M: MetaStore>(f: &Fixture<M>) {
    let repo = Repo::new(f, "search");
    let at = setup(&repo);
    let run = |r: Search| block_on(repo.e().search(&repo.cx, r)).expect("search");

    let all = run(req(&repo.name, at, "find_me"));
    assert_eq!(
        hits(&all),
        [
            ("README.md".to_owned(), 2),
            ("docs/find.txt".to_owned(), 2),
            ("src/lib.rs".to_owned(), 2),
            ("src/x/deep.rs".to_owned(), 1),
        ]
    );
    assert_eq!(all.matches[2].text, "fn find_me() {}");
    assert_eq!(all.next, None);
    assert!(!all.truncated);
    assert_eq!(all.files_scanned, 4);

    // Case-insensitive picks up the shouted line.
    let mut r = req(&repo.name, at, "find_me");
    r.ignore_case = true;
    r.paths = vec![p("src/lib.rs")];
    assert_eq!(
        hits(&run(r)),
        [("src/lib.rs".to_owned(), 2), ("src/lib.rs".to_owned(), 3)]
    );

    // A literal pattern is not a regex; a regex pattern is.
    assert!(run(req(&repo.name, at, "fn .*()")).matches.is_empty());
    let mut r = req(&repo.name, at, r"^fn [ab]\(\)");
    r.regex = true;
    assert_eq!(
        hits(&run(r)),
        [("src/lib.rs".to_owned(), 1), ("src/lib.rs".to_owned(), 4)]
    );

    // Path prefixes, nested ones collapsed, and globs.
    let mut r = req(&repo.name, at, "find_me");
    r.paths = vec![p("src/x"), p("src"), p("docs")];
    assert_eq!(
        hits(&run(r)),
        [
            ("docs/find.txt".to_owned(), 2),
            ("src/lib.rs".to_owned(), 2),
            ("src/x/deep.rs".to_owned(), 1),
        ]
    );
    let mut r = req(&repo.name, at, "find_me");
    r.globs = vec!["*.rs".to_owned()];
    assert_eq!(
        hits(&run(r)),
        [
            ("src/lib.rs".to_owned(), 2),
            ("src/x/deep.rs".to_owned(), 1)
        ]
    );
    let mut r = req(&repo.name, at, "find_me");
    r.paths = vec![p("missing")];
    assert!(run(r).matches.is_empty());

    // Context lines on both sides, clipped at the file's ends.
    let mut r = req(&repo.name, at, "find_me()");
    r.context = 1;
    let m = &run(r).matches[0];
    assert_eq!(m.before, ["fn a() {}"]);
    assert_eq!(m.after, ["// FIND_ME loud"]);
}

/// Paging by a small match limit, including mid-file, returns exactly the
/// unpaged answer.
fn search_pages_by_match_limit_without_loss<M: MetaStore>(f: &Fixture<M>) {
    let repo = Repo::new(f, "paging");
    let at = repo
        .commit(
            vec![],
            &[
                ("a", b"x\nx\nx\n"),
                ("b/c", b"x\n"),
                ("b/d", b"y\n"),
                ("e", b"x\nx\n"),
            ],
            &[],
        )
        .id;
    let full = block_on(repo.e().search(&repo.cx, req(&repo.name, at, "x"))).expect("full");
    assert_eq!(full.matches.len(), 6);
    let mut got = Vec::new();
    let mut token = None;
    let mut calls = 0;
    loop {
        let mut r = req(&repo.name, at, "x");
        r.page = Page { limit: 2, token };
        let page = block_on(repo.e().search(&repo.cx, r)).expect("page");
        assert!(page.matches.len() <= 2);
        assert!(!page.truncated);
        got.extend(page.matches);
        calls += 1;
        token = page.next;
        if token.is_none() {
            break;
        }
        assert!(calls < 10, "paging must make progress");
    }
    assert_eq!(got, full.matches);
}

fn search_skips_binary_files<M: MetaStore>(f: &Fixture<M>) {
    let repo = Repo::new(f, "binary");
    let at = repo
        .commit(vec![], &[("bin", b"x\0x\n"), ("txt", b"x\n")], &[])
        .id;
    let r = block_on(repo.e().search(&repo.cx, req(&repo.name, at, "x"))).expect("search");
    assert_eq!(hits(&r), [("txt".to_owned(), 1)]);
    assert_eq!(r.files_skipped, 1);
}

fn search_refuses_bad_input_and_missing_scope<M: MetaStore>(f: &Fixture<M>) {
    let repo = Repo::new(f, "refuse");
    let at = setup(&repo);
    let run = |cx: &graft_proto::CallContext, r: Search| block_on(repo.e().search(cx, r));
    assert!(matches!(
        run(&repo.cx, req(&repo.name, at, "")),
        Err(ApiError::InvalidChange { .. })
    ));
    let mut r = req(&repo.name, at, "(");
    r.regex = true;
    assert!(matches!(
        run(&repo.cx, r),
        Err(ApiError::InvalidChange { .. })
    ));
    let mut r = req(&repo.name, at, "x");
    r.page.token = Some("garbage".to_owned());
    assert!(matches!(
        run(&repo.cx, r),
        Err(ApiError::InvalidChange { .. })
    ));
    // Read scope on another repository is not enough.
    let other = cx(&["repo:elsewhere:read"]);
    assert!(run(&other, req(&repo.name, at, "x")).is_err());
    // Read scope on this one is.
    let reader = cx(&[&format!("repo:{}:read", repo.name)]);
    assert!(run(&reader, req(&repo.name, at, "find_me")).is_ok());
}

/// A file budget stops the scan with `truncated` and resumes losslessly.
#[test]
fn search_budget_truncates_and_resumes() {
    // A file budget stops the scan with `truncated` and resumes losslessly.
    let f = memory_with(EngineConfig {
        search_max_files: 1,
        ..EngineConfig::default()
    });
    let repo = Repo::new(&f, "budget");
    let at = repo
        .commit(vec![], &[("a", b"x\n"), ("b", b"x\n"), ("c", b"x\n")], &[])
        .id;
    let mut got = Vec::new();
    let mut token = None;
    let mut truncated = 0;
    loop {
        let mut r = req(&repo.name, at, "x");
        r.page.token = token;
        let page = block_on(repo.e().search(&repo.cx, r)).expect("page");
        assert!(page.files_scanned <= 1);
        truncated += u32::from(page.truncated);
        got.extend(page.matches.into_iter().map(|m| m.path.to_string()));
        token = page.next;
        if token.is_none() {
            break;
        }
    }
    assert_eq!(got, ["a", "b", "c"]);
    assert_eq!(truncated, 2);
}

/// Glob-rejected files, symlinks and subtrees all count against the per-call
/// budget, so an unmatched glob cannot walk a whole snapshot in one call, and
/// resuming across truncated pages still finds later matches losslessly.
#[test]
fn search_unmatched_glob_and_subtrees_respect_budget() {
    let f = memory_with(EngineConfig {
        search_max_files: 3,
        ..EngineConfig::default()
    });
    let repo = Repo::new(&f, "glob-budget");
    let blob_id = repo.upload(&[b"needle\n"])[0];
    let sym_id = repo.upload(&[b"target"])[0];
    let changes = vec![
        graft_model::Change::Put {
            path: p("a/f0.txt"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
        graft_model::Change::Put {
            path: p("a/f1.txt"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
        graft_model::Change::Put {
            path: p("b/sub/f2.txt"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
        graft_model::Change::Put {
            path: p("b/sub/link"),
            kind: graft_model::EntryKind::Symlink,
            id: sym_id,
        },
        graft_model::Change::Put {
            path: p("c/f3.txt"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
        graft_model::Change::Put {
            path: p("d/f4.txt"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
        graft_model::Change::Put {
            path: p("z/hit.rs"),
            kind: graft_model::EntryKind::File,
            id: blob_id,
        },
    ];
    let at = block_on(
        repo.e()
            .create_changeset(&repo.cx, commit_req(&repo.name, vec![], changes)),
    )
    .expect("commit")
    .id;

    // 1. A glob that matches nothing still hits the budget and pages cleanly.
    let mut token = None;
    let mut truncated_pages = 0u32;
    let mut calls = 0u32;
    loop {
        let mut r = req(&repo.name, at, "needle");
        r.globs = vec!["*.nomatch".to_owned()];
        r.page.token = token;
        let page = block_on(repo.e().search(&repo.cx, r)).expect("page");
        assert!(page.matches.is_empty());
        assert_eq!(page.files_scanned, 0);
        if page.truncated {
            assert!(page.next.is_some());
            truncated_pages += 1;
        }
        calls += 1;
        assert!(calls < 20, "unmatched glob walk must make progress");
        token = page.next;
        if token.is_none() {
            break;
        }
    }
    assert!(
        truncated_pages >= 2,
        "expected budget truncation over >3 entries/subtrees, got {truncated_pages}"
    );

    // 2. A glob matching only a late file still finds it across truncated pages.
    let mut token = None;
    let mut got = Vec::new();
    let mut truncated_pages = 0u32;
    let mut calls = 0u32;
    loop {
        let mut r = req(&repo.name, at, "needle");
        r.globs = vec!["*.rs".to_owned()];
        r.page.token = token;
        let page = block_on(repo.e().search(&repo.cx, r)).expect("page");
        truncated_pages += u32::from(page.truncated);
        got.extend(page.matches.into_iter().map(|m| m.path.to_string()));
        calls += 1;
        assert!(calls < 20, "filtered search must make progress");
        token = page.next;
        if token.is_none() {
            break;
        }
    }
    assert!(truncated_pages >= 2);
    assert_eq!(got, ["z/hit.rs"]);

    // 3. Even with budget 1, resuming through nested subtrees makes strict progress.
    let f1 = memory_with(EngineConfig {
        search_max_files: 1,
        ..EngineConfig::default()
    });
    let repo1 = Repo::new(&f1, "deep-budget-1");
    let at1 = repo1
        .commit(
            vec![],
            &[
                ("d1/d2/d3/a.txt", b"needle\n"),
                ("d1/d2/d3/b.rs", b"needle\n"),
            ],
            &[],
        )
        .id;
    let mut token = None;
    let mut got = Vec::new();
    let mut calls = 0u32;
    loop {
        let mut r = req(&repo1.name, at1, "needle");
        r.globs = vec!["*.rs".to_owned()];
        r.page.token = token;
        let page = block_on(repo1.e().search(&repo1.cx, r)).expect("page");
        got.extend(page.matches.into_iter().map(|m| m.path.to_string()));
        calls += 1;
        assert!(calls < 20, "nested budget-1 walk must make progress");
        token = page.next;
        if token.is_none() {
            break;
        }
    }
    assert_eq!(got, ["d1/d2/d3/b.rs"]);
}

/// Blobs larger than `MAX_FILE_BYTES` are skipped from the frame header before
/// decompression.
#[test]
fn search_skips_oversized_blob() {
    let f = memory();
    let repo = Repo::new(&f, "oversized");
    let big = vec![b'x'; graft_engine::search::MAX_FILE_BYTES + 1];
    let at = repo
        .commit(vec![], &[("big.txt", &big), ("small.txt", b"x\n")], &[])
        .id;
    let r = block_on(repo.e().search(&repo.cx, req(&repo.name, at, "x"))).expect("search");
    assert_eq!(hits(&r), [("small.txt".to_owned(), 1)]);
    assert_eq!(r.files_skipped, 1);
    assert_eq!(r.files_scanned, 2);
}
