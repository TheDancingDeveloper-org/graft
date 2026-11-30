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
