//! `graft repo`: creates repositories (`CreateRepo`, D41). Creating one
//! needs `repos:admin`, after which the creator administers it, or the
//! repository's own admin. A repository that exists is a successful retry.
//!
//! `graft repo mirror` and `graft repo batch` drive the server's mirror
//! settings and batch requests (D41 §3.2, §3.5). Binding, removing and
//! purging need `mirror:bind`, and export lines `mirror:export`; both are
//! grants the server operator or an oversight-kind token holds. A credential is read
//! from a file or standard input,
//! never an argument, and no output carries it. A request that creates
//! something gets one `client_request_id` per invocation, reused on retry.

use std::io::Read as _;
use std::path::Path;

use graft_mcp::{
    MirrorAdmin, changeset_bytes, join_lines, mirror_json, new_client_request_id, parse_lines,
    request_json, with_retry,
};
use graft_proto::api::RepoApi;
use graft_proto::types::{RefKind, UpdateRef, followed_ref};
use graft_proto::{ApiError, pb};
use serde_json::{Value, json};

use crate::cli::{BatchAction, Global, MirrorAction, RepoAction, RepoArgs};
use crate::conn::{call_context, connect, resolve_settings, runtime, working_copy_info};
use crate::error::Failure;
use crate::mirror_client::MirrorClient;
use crate::render::{print_json, short};
use graft_client::workcopy::WorkingCopy;

/// Largest credential accepted, in bytes.
const MAX_CREDENTIAL: u64 = 16 * 1024;

/// Runs a repo action.
pub(crate) fn run(g: &Global, args: &RepoArgs) -> Result<(), Failure> {
    match &args.action {
        RepoAction::Create { name } => runtime()?.block_on(async {
            // The name (or a graft URL) is the repository to connect for.
            let mut g = g.clone();
            g.repo = Some(name.clone());
            let conn = connect(&g, None::<&WorkingCopy>).await?;
            let cx = call_context();
            conn.remote.create_repo(&cx, conn.repo.clone()).await?;
            if g.json {
                return print_json(&json!({ "repo": conn.repo }));
            }
            outln!("created repository {}", conn.repo);
            Ok(())
        }),
        RepoAction::Mirror { action } => {
            // Read the credential before connecting, so a bad source fails
            // without a round trip.
            let credential = match action {
                MirrorAction::Credential {
                    from_file, stdin, ..
                } => Some(read_credential(from_file.as_deref(), *stdin)?),
                _ => None,
            };
            runtime()?.block_on(async {
                let client = mirror_client(g).await?;
                mirror(g, &client, action, credential).await
            })
        }
        RepoAction::Batch { action } => runtime()?.block_on(async {
            let client = match mirror_client(g).await {
                Ok(client) => client,
                Err(failure) => return Err(annotate_batch_token_failure(failure, action)),
            };
            batch(g, &client, action).await
        }),
    }
}

/// Connects to the mirror service of the server the settings name.
async fn mirror_client(g: &Global) -> Result<MirrorClient, Failure> {
    let user = crate::config::load()?;
    let wc = working_copy_info()?;
    let settings = resolve_settings(g, wc.as_ref(), &user)?;
    MirrorClient::connect(&settings.endpoint, settings.token).await
}

/// Reads a credential from `path` or standard input. Trailing line breaks
/// are dropped; nothing of it is ever echoed.
fn read_credential(path: Option<&Path>, stdin: bool) -> Result<Vec<u8>, Failure> {
    let mut raw = Vec::new();
    let read = match (path, stdin) {
        (Some(path), _) => {
            std::fs::File::open(path).and_then(|f| f.take(MAX_CREDENTIAL + 1).read_to_end(&mut raw))
        }
        (None, true) => std::io::stdin()
            .lock()
            .take(MAX_CREDENTIAL + 1)
            .read_to_end(&mut raw),
        (None, false) => return Err(Failure::usage("pass --from-file PATH or --stdin")),
    };
    read.map_err(|e| Failure::usage(format!("cannot read the credential: {}", e.kind())))?;
    if raw.len() as u64 > MAX_CREDENTIAL {
        return Err(Failure::usage(format!(
            "the credential is longer than {MAX_CREDENTIAL} bytes"
        )));
    }
    while matches!(raw.last(), Some(b'\n' | b'\r')) {
        raw.pop();
    }
    if raw.is_empty() {
        return Err(Failure::usage("the credential is empty"));
    }
    Ok(raw)
}

/// Adds the scope requirement when a `repo batch` command failed before
/// connecting because its token file was missing or empty.
fn annotate_batch_token_failure(failure: Failure, action: &BatchAction) -> Failure {
    if failure.kind() != "token" {
        return failure;
    }
    match action {
        BatchAction::Cut { name, .. } => failure.with_note(format!(
            "`graft repo batch cut` needs a token with `mirror:export` (oversight or operator) or `repo:{name}:admin`"
        )),
        BatchAction::Cancel { .. } => failure.with_note(
            "`graft repo batch cancel` needs a token with `mirror:bind` (oversight or operator)",
        ),
        BatchAction::Status { .. } | BatchAction::List { .. } => failure,
    }
}

fn mentions_mirror_grant(scope: &str) -> bool {
    scope
        .split_whitespace()
        .any(|part| part == "mirror:bind" || part == "mirror:export")
}

/// A refusal, with a note when it is for a mirror grant.
fn refused(e: ApiError) -> Failure {
    let mirror_grant = matches!(
        &e,
        ApiError::PermissionDenied { scope, .. } if mentions_mirror_grant(scope)
    );
    let failure = Failure::from(e);
    if mirror_grant {
        failure.with_detail("mirror_grant", true.into()).with_note(
            "mirror:bind and mirror:export are held by the server operator and oversight-kind tokens; other tokens are refused",
        )
    } else {
        failure
    }
}

/// A refusal on `batch cut`: explains both accepted grants (`mirror:export` on
/// an oversight-kind or operator token, or `repo:<repo>:admin`), even against
/// an older server whose refusal named only `repo:<repo>:admin`.
fn refused_batch_cut(e: ApiError, repo: &str) -> Failure {
    if matches!(&e, ApiError::PermissionDenied { .. }) {
        return Failure::from(e)
            .with_detail("mirror_grant", true.into())
            .with_note(format!(
                "cutting a batch needs `mirror:export` (held by an oversight-kind or operator token) or `repo:{repo}:admin`"
            ))
            .with_note(
                "worker/agent tokens hold neither grant; run from an oversight session or refresh/re-issue the token with `mirror:export` or `repo:admin`",
            );
    }
    refused(e)
}

fn lines(follow: &[String], export: &[String]) -> Result<Vec<pb::MirrorLine>, Failure> {
    Ok(join_lines(
        parse_lines(follow, "follow").map_err(Failure::usage)?,
        parse_lines(export, "export").map_err(Failure::usage)?,
    ))
}

async fn mirror(
    g: &Global,
    client: &MirrorClient,
    action: &MirrorAction,
    credential: Option<Vec<u8>>,
) -> Result<(), Failure> {
    let cx = call_context();
    let key = |name: &str, upstream: &str| pb::MirrorKey {
        repo: name.to_owned(),
        upstream: upstream.to_owned(),
    };
    match action {
        MirrorAction::Add {
            name,
            upstream,
            follow,
            export,
            interval,
            disabled,
            start_at,
        } => {
            let lines = lines(follow, export)?;
            if lines.is_empty() {
                return Err(Failure::usage(
                    "name at least one --follow or --export BRANCH=LINE",
                ));
            }
            let row = client
                .set_mirror(
                    &cx,
                    pb::SetMirrorRequest {
                        repo: name.clone(),
                        upstream: upstream.clone(),
                        lines,
                        interval_s: interval.unwrap_or(0),
                        enabled: !disabled,
                        export: None,
                        expected_version: None,
                        start_at: start_at.clone(),
                    },
                )
                .await
                .map_err(refused)?;
            print_mirror(g, "added", &row)
        }
        MirrorAction::Set {
            name,
            upstream,
            enable,
            disable,
            follow,
            export,
            interval,
            start_at,
        } => {
            let old = client
                .get_mirror(&cx, key(name, upstream))
                .await
                .map_err(refused)?;
            let new_lines = if follow.is_empty() && export.is_empty() {
                old.lines.clone()
            } else {
                lines(follow, export)?
            };
            let enabled = match (enable, disable) {
                (true, _) => true,
                (_, true) => false,
                _ => old.enabled,
            };
            let row = client
                .set_mirror(
                    &cx,
                    pb::SetMirrorRequest {
                        repo: name.clone(),
                        upstream: upstream.clone(),
                        lines: new_lines,
                        interval_s: interval.unwrap_or(old.interval_s),
                        enabled,
                        export: old.export,
                        expected_version: Some(old.version),
                        start_at: start_at.clone(),
                    },
                )
                .await
                .map_err(refused)?;
            print_mirror(g, "updated", &row)
        }
        MirrorAction::Credential { name, upstream, .. } => {
            let credential = credential.expect("read before connecting");
            let old = client
                .get_mirror(&cx, key(name, upstream))
                .await
                .map_err(refused)?;
            let row = client
                .set_mirror_credential(
                    &cx,
                    pb::SetMirrorCredentialRequest {
                        repo: name.clone(),
                        upstream: upstream.clone(),
                        credential,
                        expected_version: old.version,
                    },
                )
                .await
                .map_err(refused)?;
            print_mirror(g, "sealed a credential into", &row)
        }
        MirrorAction::Remove {
            name,
            upstream,
            clear_followed,
        } => {
            let out = client
                .remove_mirror(
                    &cx,
                    pb::RemoveMirrorRequest {
                        repo: name.clone(),
                        upstream: upstream.clone(),
                        expected_version: None,
                        clear_followed: *clear_followed,
                    },
                )
                .await
                .map_err(refused)?;
            if g.json {
                return print_json(&json!({
                    "repo": name,
                    "upstream": upstream,
                    "cleared": out.cleared,
                }));
            }
            outln!("removed mirror {name} {upstream}");
            for line in &out.cleared {
                outln!("cleared followed marker on {line}");
            }
            Ok(())
        }
        MirrorAction::Purge {
            name,
            upstream,
            request_id,
        } => {
            let req = pb::PurgeMirrorRequest {
                repo: name.clone(),
                upstream: upstream.clone(),
                client_request_id: request_id
                    .clone()
                    .unwrap_or_else(|| new_client_request_id("cli")),
            };
            let r = with_retry(|| client.purge_mirror(&cx, req.clone()))
                .await
                .map_err(|e| retryable(refused(e), &req.client_request_id))?;
            print_request(g, "purge requested", &r)
        }
        MirrorAction::MarkFollowed {
            name,
            line,
            changeset,
            force,
        } => {
            if force.is_some() && changeset.is_none() {
                return Err(Failure::usage("--force requires --changeset"));
            }
            let old = force
                .as_deref()
                .map(graft_model::ChangesetId::parse)
                .transpose()
                .map_err(|_| Failure::usage("--force is not a changeset id"))?;
            let mut target_global = g.clone();
            target_global.repo = Some(name.clone());
            let conn = connect(&target_global, None::<&WorkingCopy>).await?;
            let target = match changeset {
                Some(id) => conn.resolve(&cx, id).await?,
                None => {
                    let page = client
                        .list_mirrors(
                            &cx,
                            pb::ListMirrorsRequest {
                                repo: name.clone(),
                                enabled: None,
                                limit: 100,
                                page_token: String::new(),
                            },
                        )
                        .await
                        .map_err(refused)?;
                    // last_changeset is kept per mirror, not per line, so it is
                    // only this line's head when the mirror follows just this line.
                    let mirror = page
                        .mirrors
                        .iter()
                        .find(|m| {
                            m.lines
                                .iter()
                                .any(|l| l.line == *line && l.direction == "follow")
                        })
                        .ok_or_else(|| Failure::usage("no mirror follows this line"))?;
                    if mirror
                        .lines
                        .iter()
                        .filter(|l| l.direction == "follow")
                        .count()
                        != 1
                    {
                        return Err(Failure::usage(
                            "--changeset is required when the mirror follows more than one line",
                        ));
                    }
                    let status = mirror
                        .status
                        .as_ref()
                        .and_then(|s| s.last_changeset.clone())
                        .ok_or_else(|| Failure::usage(
                        "--changeset is required when mirror status has no last imported changeset",
                    ))?;
                    let bytes: [u8; 32] = status.try_into().map_err(|_| {
                        Failure::usage("mirror status has an invalid last changeset")
                    })?;
                    graft_model::ChangesetId(graft_model::ObjectId(bytes))
                }
            };
            let marker_name = followed_ref(line);
            let current = conn
                .remote
                .resolve_ref(
                    &cx,
                    graft_proto::types::ResolveRef {
                        repo: name.clone(),
                        name: marker_name.clone(),
                    },
                )
                .await;
            if current.is_ok() && force.is_none() {
                return Err(Failure::usage(format!(
                    "followed marker {marker_name} already exists; pass --force <old-id> to replace it"
                )));
            }
            let view = conn
                .remote
                .update_ref(
                    &cx,
                    UpdateRef {
                        repo: name.clone(),
                        name: marker_name,
                        expected: old,
                        new: target,
                        kind: RefKind::Tool,
                        lease_epoch: None,
                    },
                )
                .await?;
            if g.json {
                return print_json(&json!({"repo": name, "line": line, "ref": view.name,
                    "target": view.target.to_string()}));
            }
            outln!("marked {name} {line} followed at {}", short(view.target));
            Ok(())
        }
        MirrorAction::Status {
            name,
            upstream,
            limit,
            cursor,
        } => {
            if let (Some(name), Some(upstream)) = (name, upstream) {
                let row = client
                    .get_mirror(&cx, key(name, upstream))
                    .await
                    .map_err(refused)?;
                return print_mirror(g, "mirror", &row);
            }
            let page = client
                .list_mirrors(
                    &cx,
                    pb::ListMirrorsRequest {
                        repo: name.clone().unwrap_or_default(),
                        enabled: None,
                        limit: *limit,
                        page_token: cursor.clone().unwrap_or_default(),
                    },
                )
                .await
                .map_err(refused)?;
            let next = (!page.next_page_token.is_empty()).then_some(page.next_page_token);
            if g.json {
                return print_json(&json!({
                    "mirrors": page.mirrors.iter().map(mirror_json).collect::<Vec<_>>(),
                    "next_page_token": next,
                }));
            }
            if page.mirrors.is_empty() {
                outln!("no mirrors");
            }
            for m in &page.mirrors {
                outln!("{}", mirror_line(m));
            }
            if let Some(next) = next {
                outln!("more: --cursor {next}");
            }
            Ok(())
        }
    }
}

async fn batch(g: &Global, client: &MirrorClient, action: &BatchAction) -> Result<(), Failure> {
    let cx = call_context();
    match action {
        BatchAction::Cut {
            name,
            line,
            base,
            exclude,
            request_id,
        } => {
            if base.is_some() {
                return Err(Failure::usage(
                    "--base is not supported: a batch is always cut at the base line's tip",
                ));
            }
            let excludes = exclude
                .iter()
                .map(|e| changeset_bytes("--exclude", e))
                .collect::<Result<Vec<_>, _>>()
                .map_err(Failure::usage)?;
            let req = pb::CutBatchRequest {
                repo: name.clone(),
                line: line.clone(),
                base: None,
                excludes,
                client_request_id: request_id
                    .clone()
                    .unwrap_or_else(|| new_client_request_id("cli")),
            };
            let r = with_retry(|| client.cut_batch(&cx, req.clone()))
                .await
                .map_err(|e| retryable(refused_batch_cut(e, name), &req.client_request_id))?;
            print_request(g, "batch requested", &r)
        }
        BatchAction::Status { name, line } => {
            let view = client
                .get_batch(
                    &cx,
                    pb::BatchKey {
                        repo: name.clone(),
                        line: line.clone(),
                    },
                )
                .await
                .map_err(refused)?;
            if g.json {
                return print_json(&json!({ "batch": view.batch.as_ref().map(request_json) }));
            }
            match &view.batch {
                Some(r) => outln!("{}", request_line(r)),
                None => outln!("no open batch on {line}"),
            }
            Ok(())
        }
        BatchAction::Cancel { name, id } => {
            let r = client
                .cancel_request(
                    &cx,
                    pb::CancelRequestRequest {
                        repo: name.clone(),
                        id: *id,
                    },
                )
                .await
                .map_err(refused)?;
            print_request(g, "request cancelled", &r)
        }
        BatchAction::List {
            name,
            line,
            limit,
            cursor,
        } => {
            let page = client
                .list_batches(
                    &cx,
                    pb::ListBatchesRequest {
                        repo: name.clone(),
                        line: line.clone(),
                        page_token: cursor.clone().unwrap_or_default(),
                        limit: *limit,
                    },
                )
                .await
                .map_err(refused)?;
            let next = (!page.next_page_token.is_empty()).then_some(page.next_page_token);
            if g.json {
                return print_json(&json!({
                    "batches": page.batches.iter().map(request_json).collect::<Vec<_>>(),
                    "next_page_token": next,
                }));
            }
            if page.batches.is_empty() {
                outln!("no batches");
            }
            for r in &page.batches {
                outln!("{}", request_line(r));
            }
            if let Some(next) = next {
                outln!("more: --cursor {next}");
            }
            Ok(())
        }
    }
}

/// A failure that may have been recorded: it names the key a retry reuses.
fn retryable(failure: Failure, client_request_id: &str) -> Failure {
    failure
        .with_detail("client_request_id", client_request_id.into())
        .with_note(format!(
            "to retry the same request, pass --request-id {client_request_id}"
        ))
}

fn print_mirror(g: &Global, verb: &str, m: &pb::Mirror) -> Result<(), Failure> {
    if g.json {
        return print_json(&json!({ "mirror": mirror_json(m) }));
    }
    outln!("{verb} {}", mirror_line(m));
    Ok(())
}

fn print_request(g: &Global, verb: &str, r: &pb::MirrorRequest) -> Result<(), Failure> {
    if g.json {
        return print_json(&json!({ "request": request_json(r) }));
    }
    outln!("{verb}: {}", request_line(r));
    Ok(())
}

/// The request error code for a forge that refused the stored credential.
const AUTH_FAILED: &str = "auth_failed";

/// One line for a mirror row, from its JSON form so both outputs agree.
fn mirror_line(m: &pb::Mirror) -> String {
    let v = mirror_json(m);
    let lines: Vec<String> = m
        .lines
        .iter()
        .map(|l| format!("{}={}({})", l.branch, l.line, l.direction))
        .collect();
    let status = match &v["status"]["error_code"] {
        Value::String(code) => code.clone(),
        _ if v["status"].is_null() => "not polled".to_owned(),
        _ => "ok".to_owned(),
    };
    format!(
        "{} {} {} v{} credential:{} lines:{} status:{}",
        m.repo,
        m.upstream,
        if m.enabled { "enabled" } else { "disabled" },
        m.version,
        credential_word(&v),
        if lines.is_empty() {
            "-".to_owned()
        } else {
            lines.join(",")
        },
        status
    ) + &m
        .start_at
        .as_ref()
        .map(|s| format!(" start_at:{s}"))
        .unwrap_or_default()
}

/// The credential field of a mirror line: `none`, or `set` with its last
/// authentication (gh#357), so a sealed value that has never worked does not
/// read as a working one: `set(auth:never)`, `set(auth:ok@<ms>)`,
/// `set(auth:failed@<ms>)`.
fn credential_word(v: &Value) -> String {
    if v["credential_set"] != Value::Bool(true) {
        return "none".to_owned();
    }
    let auth = &v["credential_auth"];
    match (auth["state"].as_str(), auth["at_ms"].as_i64()) {
        (Some(state), Some(at)) => format!("set(auth:{state}@{at})"),
        _ => "set(auth:never)".to_owned(),
    }
}

/// One line for a request, from its JSON form.
fn request_line(r: &pb::MirrorRequest) -> String {
    let v = request_json(r);
    let mut out = format!(
        "#{} {} {} {} state:{}",
        r.id,
        r.repo,
        if r.line.is_empty() { "-" } else { &r.line },
        v["kind"].as_str().unwrap_or("?"),
        v["state"].as_str().unwrap_or("?"),
    );
    if let Some(b) = v["batch_state"].as_str() {
        out.push_str(&format!(" batch:{b}"));
    }
    if let Some(url) = v["result"]["pr_url"].as_str() {
        out.push_str(&format!(" pr:{url}"));
    }
    if let Some(code) = v["result"]["error_code"].as_str() {
        out.push_str(&format!(" error:{code}"));
        if code == AUTH_FAILED {
            out.push_str(&format!(
                " (the forge refused repository {}'s stored mirror credential; reseal it with `graft repo mirror credential`)",
                r.repo
            ));
        }
    }
    out.push_str(&format!(" request-id:{}", r.client_request_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mirror(set: bool, at: Option<i64>, ok: Option<bool>) -> pb::Mirror {
        pb::Mirror {
            repo: "r".into(),
            upstream: "https://github.com/o/r.git".into(),
            credential_set: set,
            credential_auth_at_ms: at,
            credential_auth_ok: ok,
            ..Default::default()
        }
    }

    #[test]
    fn a_sealed_credential_shows_its_last_authentication() {
        let word = |m: &pb::Mirror| credential_word(&mirror_json(m));
        assert_eq!(word(&mirror(false, None, None)), "none");
        assert_eq!(word(&mirror(true, None, None)), "set(auth:never)");
        assert_eq!(word(&mirror(true, Some(5), Some(true))), "set(auth:ok@5)");
        assert_eq!(
            word(&mirror(true, Some(6), Some(false))),
            "set(auth:failed@6)"
        );
        assert!(mirror_line(&mirror(true, None, None)).contains(" credential:set(auth:never) "));
    }

    #[test]
    fn an_auth_failed_request_names_the_credential() {
        let r = pb::MirrorRequest {
            repo: "r".into(),
            result: Some(pb::MirrorRequestOutcome {
                error_code: Some(AUTH_FAILED.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let line = request_line(&r);
        assert!(
            line.contains(
                "error:auth_failed (the forge refused repository r's stored mirror credential"
            ),
            "{line}"
        );
    }

    #[test]
    fn mentions_mirror_grant_detects_single_and_compound_scopes() {
        assert!(mentions_mirror_grant("mirror:bind"));
        assert!(mentions_mirror_grant("mirror:export"));
        assert!(mentions_mirror_grant("repo:r:admin or mirror:export"));
        assert!(!mentions_mirror_grant("repo:r:admin"));
        assert!(!mentions_mirror_grant("repo:r:mirror"));
    }

    #[test]
    fn refused_batch_cut_explains_both_grants_for_new_and_legacy_servers() {
        for scope in [
            "repo:nzbvault:admin or mirror:export",
            "repo:nzbvault:admin",
        ] {
            let failure = refused_batch_cut(
                ApiError::PermissionDenied {
                    scope: scope.into(),
                    path: None,
                },
                "nzbvault",
            );
            assert_eq!(failure.detail()["mirror_grant"], json!(true));
            assert!(
                failure
                    .notes()
                    .iter()
                    .any(|n| n.contains("mirror:export") && n.contains("repo:nzbvault:admin")),
                "{scope}: {:?}",
                failure.notes()
            );
            assert!(
                failure
                    .notes()
                    .iter()
                    .any(|n| n.contains("oversight") && n.contains("refresh/re-issue")),
                "{scope}: {:?}",
                failure.notes()
            );
        }
    }

    #[test]
    fn annotate_batch_token_failure_names_required_scopes_for_cut_only() {
        let cut = BatchAction::Cut {
            name: "nzbvault".into(),
            line: "backlog-2".into(),
            base: None,
            exclude: Vec::new(),
            request_id: None,
        };
        let token_err = Failure::new(crate::Exit::Failure, "token", "missing");
        let annotated = annotate_batch_token_failure(token_err, &cut);
        assert!(
            annotated
                .notes()
                .iter()
                .any(|n| n.contains("mirror:export") && n.contains("repo:nzbvault:admin")),
            "{:?}",
            annotated.notes()
        );

        let non_token = Failure::new(crate::Exit::Failure, "config", "bad config");
        let untouched = annotate_batch_token_failure(non_token, &cut);
        assert!(untouched.notes().is_empty());
    }
}
