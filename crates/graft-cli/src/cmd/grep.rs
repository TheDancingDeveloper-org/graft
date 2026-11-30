//! `graft grep`: search file contents at a changeset on the server
//! (WI-4982), one page at a time, without a clone or workspace.

use graft_proto::api::RepoApi;
use graft_proto::types::{Page, Search};

use crate::cli::{Global, GrepArgs};
use crate::conn::{call_context, connect, default_rev, repo_path, runtime, working_copy_info};
use crate::error::Failure;
use crate::render::{print_json, search};

/// Searches a snapshot and prints `path:line:text`, grep style.
pub(crate) fn run(g: &Global, args: &GrepArgs) -> Result<(), Failure> {
    let paths = args
        .paths
        .iter()
        .map(|p| repo_path(p))
        .collect::<Result<Vec<_>, _>>()?;
    runtime()?.block_on(async {
        let wc = working_copy_info()?;
        let conn = connect(g, wc.as_ref()).await?;
        let cx = call_context();
        let rev = args.at.clone().unwrap_or_else(|| default_rev(wc.as_ref()));
        let at = conn.resolve(&cx, &rev).await?;
        let result = conn
            .remote
            .search(
                &cx,
                Search {
                    repo: conn.repo.clone(),
                    at,
                    pattern: args.pattern.clone(),
                    regex: args.regex,
                    ignore_case: args.ignore_case,
                    paths,
                    globs: args.globs.clone(),
                    context: args.context,
                    page: Page {
                        limit: args.limit,
                        token: args.cursor.clone(),
                    },
                },
            )
            .await?;
        if g.json {
            return print_json(&search(at, &result));
        }
        let with_context = args.context > 0;
        for (n, m) in result.matches.iter().enumerate() {
            if with_context && n > 0 {
                outln!("--");
            }
            let first = m.line as usize - m.before.len();
            for (k, l) in m.before.iter().enumerate() {
                outln!("{}-{}-{}", m.path, first + k, l);
            }
            outln!("{}:{}:{}", m.path, m.line, m.text);
            for (k, l) in m.after.iter().enumerate() {
                outln!("{}-{}-{}", m.path, m.line as usize + 1 + k, l);
            }
        }
        if let Some(next) = &result.next {
            if result.truncated {
                outln!("stopped on the server's scan budget; more: --cursor {next}");
            } else {
                outln!("more: --cursor {next}");
            }
        }
        Ok(())
    })
}
