//! `Search`: lines matching a pattern in one snapshot (WI-4982).
//!
//! A server-side `grep` over a line or changeset, so a caller can find a
//! symbol without opening a workspace or cloning. The walk is the same
//! pre-order walk as a recursive `ListTree`, restricted to the requested
//! path prefixes, and each call is bounded:
//!
//! - at most [`MAX_FILES_PER_CALL`] tree entries (files, symlinks, submodules
//!   and subtrees) visited and [`MAX_BYTES_PER_CALL`] bytes of file content
//!   read (the defaults of `EngineConfig::search_max_files` and
//!   `search_max_bytes`); a call that reaches either stops, sets `truncated`
//!   and returns a `next` token to resume;
//! - files over [`MAX_FILE_BYTES`] (checked from the frame header before
//!   decompression), and files whose first [`BINARY_SNIFF`] bytes hold a NUL,
//!   are skipped (`files_skipped`);
//! - at most the page limit of matches (the engine's page cap); a page
//!   that fills mid-file resumes at the next line of that file;
//! - a pattern of at most [`MAX_PATTERN`] bytes, compiled with a bounded
//!   regex size; [`MAX_CONTEXT`] context lines; each returned line capped at
//!   [`MAX_LINE`] bytes.
//!
//! The budget is counted, not timed, so a call's cost and its answer do
//! not depend on machine speed. Search needs read scope only.

use std::cmp::Ordering;

use graft_model::{ObjectKind, ObjectSource, RepoPath, Tree, TreeEntry, TreeId};
use graft_proto::types::{Search, SearchMatch, SearchResult};
use graft_proto::{ApiError, CallContext};
use graft_store::{MetaStore, ObjectStore, RepoId};
use regex::bytes::{Regex, RegexBuilder};

use crate::access::Need;
use crate::source::Trees;
use crate::{Engine, errors};

/// Default tree entries (files and subtrees) visited per call before it stops
/// and hands back `next`.
pub const MAX_FILES_PER_CALL: u32 = 20_000;
/// Default bytes of file content read per call before it stops.
pub const MAX_BYTES_PER_CALL: u64 = 64 << 20;
/// Files larger than this are skipped.
pub const MAX_FILE_BYTES: usize = 1 << 20;
/// Bytes sniffed for a NUL to call a file binary.
pub const BINARY_SNIFF: usize = 8 << 10;
/// Longest accepted pattern.
pub const MAX_PATTERN: usize = 1024;
/// Most context lines on each side of a match.
pub const MAX_CONTEXT: u32 = 10;
/// Longest returned line, in bytes (cut at a character boundary).
pub const MAX_LINE: usize = 512;
/// Most path prefixes and most globs per request.
pub const MAX_FILTERS: usize = 64;
/// Compiled regex size cap.
const REGEX_SIZE: usize = 1 << 20;

/// A resume point: after `line` (1-based; 0 means the whole file is still
/// to do) of `path`, or after the whole of `path` when `line` is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cursor {
    path: RepoPath,
    /// Resume inside this file after this many lines.
    line: Option<u32>,
}

impl Cursor {
    fn encode(&self) -> String {
        match self.line {
            Some(n) => format!("{n}:{}", self.path),
            None => format!("-:{}", self.path),
        }
    }

    fn decode(t: &str) -> Result<Self, ApiError> {
        let bad = || errors::invalid(None, "page-token");
        let (head, path) = t.split_once(':').ok_or_else(bad)?;
        let line = match head {
            "-" => None,
            n => Some(n.parse::<u32>().map_err(|_| bad())?),
        };
        let path = RepoPath::new(path).map_err(|_| bad())?;
        Ok(Cursor { path, line })
    }
}

fn preorder(a: &RepoPath, b: &RepoPath) -> Ordering {
    a.components()
        .map(str::as_bytes)
        .cmp(b.components().map(str::as_bytes))
}

/// A compiled `*`/`?` glob.
struct Glob {
    re: Regex,
    full_path: bool,
}

fn compile_glob(g: &str) -> Result<Glob, ApiError> {
    if g.is_empty() || g.len() > MAX_PATTERN {
        return Err(errors::invalid(None, "search-glob"));
    }
    let mut re = String::from("^");
    for c in g.chars() {
        match c {
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            c => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    re.push('$');
    let re = RegexBuilder::new(&re)
        .size_limit(REGEX_SIZE)
        .build()
        .map_err(|_| errors::invalid(None, "search-glob"))?;
    Ok(Glob {
        re,
        full_path: g.contains('/'),
    })
}

fn compile_pattern(req: &Search) -> Result<Regex, ApiError> {
    if req.pattern.is_empty() || req.pattern.len() > MAX_PATTERN {
        return Err(errors::invalid(None, "search-pattern"));
    }
    let src = if req.regex {
        req.pattern.clone()
    } else {
        regex::escape(&req.pattern)
    };
    RegexBuilder::new(&src)
        .case_insensitive(req.ignore_case)
        .size_limit(REGEX_SIZE)
        .dfa_size_limit(REGEX_SIZE)
        .build()
        .map_err(|_| errors::invalid(None, "search-pattern"))
}

/// The prefixes to walk: sorted in pre-order, with any prefix under
/// another dropped, so the walk visits each file at most once and in one
/// global order.
fn roots(mut paths: Vec<RepoPath>) -> Vec<Option<RepoPath>> {
    if paths.is_empty() {
        return vec![None];
    }
    paths.sort_by(preorder);
    let mut out: Vec<RepoPath> = Vec::new();
    for p in paths {
        if out.last().is_some_and(|last| p.starts_with(last)) {
            continue;
        }
        out.push(p);
    }
    out.into_iter().map(Some).collect()
}

fn cut(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let s = String::from_utf8_lossy(line);
    if s.len() <= MAX_LINE {
        return s.into_owned();
    }
    let mut end = MAX_LINE;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Where a prefix's walk begins.
enum Start {
    Dir(TreeId),
    File(TreeEntry),
}

struct Frame {
    path: Option<RepoPath>,
    tree: Tree,
    next: usize,
}

/// Counters and output of one call.
struct Scan {
    matches: Vec<SearchMatch>,
    limit: usize,
    /// Tree entries (files, symlinks, submodules and subtrees) visited at or
    /// after the resume cursor in this call.
    visited: u32,
    files: u32,
    bytes: u64,
    skipped: u32,
    /// Where to resume, once the call has stopped.
    stop: Option<(Cursor, bool)>,
}

/// First entry in `entries` that could be at or after `after` in pre-order.
///
/// `Tree::entries` is sorted by name bytes, so seeking along strict ancestors
/// of `after` skips earlier siblings in O(log n) without scanning them.
fn seek_index(dir: Option<&RepoPath>, entries: &[TreeEntry], after: Option<&Cursor>) -> usize {
    let Some(a) = after else {
        return 0;
    };
    let target = match dir {
        None => a.path.as_str().split('/').next(),
        Some(d) if a.path.starts_with(d) && a.path != *d => {
            a.path.as_str()[d.as_str().len() + 1..].split('/').next()
        }
        Some(_) => None,
    };
    let Some(comp) = target else {
        return 0;
    };
    entries.partition_point(|e| e.name.as_bytes() < comp.as_bytes())
}

fn is_strict_ancestor(path: &RepoPath, after: Option<&Cursor>) -> bool {
    after.is_some_and(|a| preorder(path, &a.path) == Ordering::Less && a.path.starts_with(path))
}

impl<M: MetaStore, O: ObjectStore> Engine<M, O> {
    fn budget_exhausted(&self, scan: &Scan) -> bool {
        scan.visited >= self.config.search_max_files.max(1)
            || scan.bytes >= self.config.search_max_bytes.max(1)
    }

    pub(crate) async fn do_search(
        &self,
        cx: &CallContext,
        req: Search,
    ) -> Result<SearchResult, ApiError> {
        self.require_read(cx, &req.repo, Need::Read).await?;
        if req.paths.len() > MAX_FILTERS || req.globs.len() > MAX_FILTERS {
            return Err(errors::invalid(None, "search-filters"));
        }
        let re = compile_pattern(&req)?;
        let globs = req
            .globs
            .iter()
            .map(|g| compile_glob(g))
            .collect::<Result<Vec<_>, _>>()?;
        let after = req.page.token.as_deref().map(Cursor::decode).transpose()?;
        let repo = self.repo_id(&req.repo).await?;
        let trees = Trees::new(&*self.objects, repo);
        let context = req.context.min(MAX_CONTEXT) as usize;
        let mut scan = Scan {
            matches: Vec::new(),
            limit: self.page_size(req.page.limit) as usize,
            visited: 0,
            files: 0,
            bytes: 0,
            skipped: 0,
            stop: None,
        };
        let root = self.root_of(repo, req.at).await?;
        for prefix in roots(req.paths) {
            // A prefix wholly before the resume point holds nothing to do.
            if let (Some(a), Some(p)) = (&after, &prefix)
                && preorder(p, &a.path) == Ordering::Less
                && !a.path.starts_with(p)
            {
                continue;
            }
            let start = match &prefix {
                None => Some(Start::Dir(root)),
                Some(p) => trees
                    .lookup(root, p)
                    .await
                    .map_err(errors::source)?
                    .map(|e| {
                        if e.kind.is_tree() {
                            Start::Dir(TreeId(e.id))
                        } else {
                            Start::File(e)
                        }
                    }),
            };
            let Some(start) = start else { continue };
            if let Some(p) = &prefix
                && !is_strict_ancestor(p, after.as_ref())
                && self.budget_exhausted(&scan)
            {
                scan.stop = Some((resume_before(p.clone(), 0), true));
                break;
            }
            self.walk(
                repo,
                &trees,
                prefix,
                start,
                after.as_ref(),
                &re,
                &globs,
                context,
                &mut scan,
            )
            .await?;
            if scan.stop.is_some() {
                break;
            }
        }
        let (next, truncated) = match scan.stop {
            Some((c, t)) => (Some(c.encode()), t),
            None => (None, false),
        };
        Ok(SearchResult {
            matches: scan.matches,
            next,
            truncated,
            files_scanned: scan.files,
            files_skipped: scan.skipped,
        })
    }

    /// Walks one prefix: a directory in pre-order, or a single file.
    #[allow(clippy::too_many_arguments)]
    async fn walk(
        &self,
        repo: RepoId,
        trees: &Trees<'_, O>,
        prefix: Option<RepoPath>,
        start: Start,
        after: Option<&Cursor>,
        re: &Regex,
        globs: &[Glob],
        context: usize,
        scan: &mut Scan,
    ) -> Result<(), ApiError> {
        let dir = match start {
            Start::Dir(t) => t,
            Start::File(e) => {
                if let Some(path) = prefix {
                    self.visit(repo, path, &e, after, re, globs, context, scan)
                        .await?;
                }
                return Ok(());
            }
        };
        let tree = trees.tree(dir).await.map_err(errors::source)?;
        let next = seek_index(prefix.as_ref(), &tree.entries, after);
        let mut stack = vec![Frame {
            path: prefix,
            tree,
            next,
        }];
        while let Some(top) = stack.last_mut() {
            let Some(e) = top.tree.entries.get(top.next).cloned() else {
                stack.pop();
                continue;
            };
            top.next += 1;
            let path = match top.path.as_ref() {
                None => RepoPath::new(&e.name),
                Some(d) => d.join(&e.name),
            }
            .map_err(|err| errors::path(&e.name, err))?;
            if e.kind.is_tree() {
                if let Some(a) = after
                    && preorder(&path, &a.path) == Ordering::Less
                {
                    // Skip a subtree wholly before the resume point unread;
                    // descend through strict ancestors without charging the
                    // budget so deep cursors always make forward progress.
                    if a.path.starts_with(&path) {
                        let tree = trees.tree(TreeId(e.id)).await.map_err(errors::source)?;
                        let next = seek_index(Some(&path), &tree.entries, after);
                        stack.push(Frame {
                            path: Some(path),
                            tree,
                            next,
                        });
                    }
                    continue;
                }
                if self.budget_exhausted(scan) {
                    scan.stop = Some((resume_before(path, 0), true));
                    return Ok(());
                }
                scan.visited += 1;
                let tree = trees.tree(TreeId(e.id)).await.map_err(errors::source)?;
                stack.push(Frame {
                    path: Some(path),
                    tree,
                    next: 0,
                });
                continue;
            }
            self.visit(repo, path, &e, after, re, globs, context, scan)
                .await?;
            if scan.stop.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Searches one file entry, honouring the resume point and the budget.
    #[allow(clippy::too_many_arguments)]
    async fn visit(
        &self,
        repo: RepoId,
        path: RepoPath,
        e: &TreeEntry,
        after: Option<&Cursor>,
        re: &Regex,
        globs: &[Glob],
        context: usize,
        scan: &mut Scan,
    ) -> Result<(), ApiError> {
        let mut skip_lines = 0u32;
        if let Some(a) = after {
            match preorder(&path, &a.path) {
                Ordering::Less => return Ok(()),
                Ordering::Equal => match a.line {
                    None => return Ok(()),
                    Some(n) => skip_lines = n,
                },
                Ordering::Greater => {}
            }
        }
        if self.budget_exhausted(scan) {
            scan.stop = Some((resume_before(path, skip_lines), true));
            return Ok(());
        }
        scan.visited += 1;
        if e.kind == graft_model::EntryKind::Submodule || e.kind == graft_model::EntryKind::Symlink
        {
            return Ok(());
        }
        if !globs.is_empty() {
            let name = path.name();
            let hit = globs.iter().any(|g| {
                let subject = if g.full_path { path.as_str() } else { name };
                g.re.is_match(subject.as_bytes())
            });
            if !hit {
                return Ok(());
            }
        }
        let data = match self
            .payload_bounded(repo, e.id, ObjectKind::Blob, MAX_FILE_BYTES)
            .await?
            .ok_or(ApiError::MissingObjects { ids: vec![e.id] })?
        {
            Ok(data) => data,
            Err(len) => {
                scan.files += 1;
                scan.bytes += len;
                scan.skipped += 1;
                return Ok(());
            }
        };
        scan.files += 1;
        scan.bytes += data.len() as u64;
        if data.len() > MAX_FILE_BYTES || data[..data.len().min(BINARY_SNIFF)].contains(&0) {
            scan.skipped += 1;
            return Ok(());
        }
        let lines: Vec<&[u8]> = data
            .strip_suffix(b"\n")
            .unwrap_or(&data)
            .split(|b| *b == b'\n')
            .collect();
        if data.is_empty() {
            return Ok(());
        }
        for (i, line) in lines.iter().enumerate().skip(skip_lines as usize) {
            if !re.is_match(line) {
                continue;
            }
            if scan.matches.len() == scan.limit {
                // Resume at this line: everything before it is done.
                scan.stop = Some((
                    Cursor {
                        path,
                        line: Some(i as u32),
                    },
                    false,
                ));
                return Ok(());
            }
            scan.matches.push(SearchMatch {
                path: path.clone(),
                line: i as u32 + 1,
                text: cut(line),
                before: lines[i.saturating_sub(context)..i]
                    .iter()
                    .map(|l| cut(l))
                    .collect(),
                after: lines[i + 1..(i + 1 + context).min(lines.len())]
                    .iter()
                    .map(|l| cut(l))
                    .collect(),
            });
        }
        Ok(())
    }
}

/// A cursor that resumes at `path` itself (from line `line`).
fn resume_before(path: RepoPath, line: u32) -> Cursor {
    Cursor {
        path,
        line: Some(line),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips() {
        for c in [
            Cursor {
                path: RepoPath::new("a/b.rs").unwrap(),
                line: Some(12),
            },
            Cursor {
                path: RepoPath::new("x:y").unwrap(),
                line: None,
            },
        ] {
            assert_eq!(Cursor::decode(&c.encode()).unwrap(), c);
        }
        assert!(Cursor::decode("nope").is_err());
        assert!(Cursor::decode("1x:a").is_err());
    }

    #[test]
    fn globs_match_names_or_paths() {
        let g = compile_glob("*.rs").unwrap();
        assert!(g.re.is_match(b"lib.rs") && !g.full_path);
        assert!(!g.re.is_match(b"lib.rsx"));
        let g = compile_glob("src/*.rs").unwrap();
        assert!(g.full_path && g.re.is_match(b"src/a.rs") && !g.re.is_match(b"src/x/a.rs"));
        let g = compile_glob("a.b").unwrap();
        assert!(!g.re.is_match(b"axb"));
    }

    #[test]
    fn nested_prefixes_collapse() {
        let r = roots(vec![
            RepoPath::new("b").unwrap(),
            RepoPath::new("a/x").unwrap(),
            RepoPath::new("a").unwrap(),
        ]);
        assert_eq!(
            r,
            vec![
                Some(RepoPath::new("a").unwrap()),
                Some(RepoPath::new("b").unwrap())
            ]
        );
    }

    #[test]
    fn long_lines_are_cut_on_a_char_boundary() {
        let s = "é".repeat(MAX_LINE);
        let out = cut(s.as_bytes());
        assert!(out.len() <= MAX_LINE && out.chars().all(|c| c == 'é'));
        assert_eq!(cut(b"abc\r"), "abc");
    }
}
