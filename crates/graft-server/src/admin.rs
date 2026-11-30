//! `graft-server admin`: operator commands run on the server host
//! (`docs/design.md` §6.7, §12.1).
//!
//! `token mint` and `repo create` work while the server runs: the first
//! only signs, the second writes one row through SQLite. `fsck` opens the
//! object store, which one process owns at a time, so it runs with the
//! server stopped (as after a restore). `backup` snapshots the metadata
//! while the server runs. `gc` opens the object store too, so it also runs
//! with the server stopped; the sweep lease is in the metadata store, so
//! even a second process could not sweep a repository the server is
//! sweeping.

use std::io::Read as _;
use std::sync::Arc;

use graft_auth::{NoDenylist, Token};
use graft_engine::{Engine, EngineConfig};
use graft_model::{ObjectId, SystemClock};
use graft_proto::types::Gc;
use graft_proto::{AdminApi as _, CallContext, Principal, PrincipalKind};
use graft_store::{ObjectStore, RepoId, StoreError, StoreResult, StoreStats};
use graft_store_sqlite::{SqliteConfig, SqliteMetaStore};

use crate::config::ServerConfig;
use crate::denylist::Denylist;
use crate::mint::{MintRequest, mint, now_s};
use crate::{backup, fsck, keys, serve};

/// Default `token mint` TTL: 30 days, for operator and service tokens
/// that live in Infisical and are rotated there.
pub(crate) const DEFAULT_TTL_S: u64 = 30 * 24 * 3600;

/// A command's failure: the message, and the exit code.
pub(crate) struct Failure(pub(crate) String, pub(crate) u8);

impl Failure {
    fn usage(msg: impl Into<String>) -> Self {
        Self(msg.into(), 64)
    }

    fn failed(msg: impl Into<String>) -> Self {
        Self(msg.into(), 1)
    }
}

/// Runs `admin <args>`.
pub(crate) fn run(config: &ServerConfig, args: &[String]) -> Result<(), Failure> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["token", "mint", rest @ ..] => token_mint(config, rest),
        ["token", "revoke"] => token_revoke(config),
        ["repo", "create", name] => repo_create(config, name),
        ["fsck", repo] => fsck(config, repo),
        ["backup", dir, rest @ ..] => backup(config, dir, rest),
        ["mirror", "rewrap"] => mirror_rewrap(config),
        ["mirror", "credential", repo, upstream] => mirror_credential(config, repo, upstream),
        ["gc", "deletion", repo, switch] => gc_deletion(config, repo, switch),
        ["gc", repo, rest @ ..] => gc(config, repo, rest),
        _ => Err(Failure::usage(crate::USAGE)),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, Failure> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Failure::failed(format!("runtime: {e}")))
}

fn token_mint(config: &ServerConfig, args: &[&str]) -> Result<(), Failure> {
    let mut req = MintRequest {
        subject: String::new(),
        kind: PrincipalKind::Human,
        scopes: Vec::new(),
        ttl_s: DEFAULT_TTL_S,
        session: None,
        work_item: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .map(|v| v.to_string())
                .ok_or_else(|| Failure::usage(format!("{flag} needs a value")))
        };
        match *flag {
            "--subject" => req.subject = value()?,
            "--scope" => req.scopes.push(value()?),
            "--ttl" => {
                req.ttl_s = value()?
                    .parse()
                    .map_err(|_| Failure::usage("--ttl takes seconds"))?
            }
            "--kind" => {
                req.kind = match value()?.as_str() {
                    "human" => PrincipalKind::Human,
                    "agent" => PrincipalKind::Agent,
                    "ci" => PrincipalKind::Ci,
                    "service" => PrincipalKind::Service,
                    "mirror" => PrincipalKind::Mirror,
                    "oversight" => PrincipalKind::Oversight,
                    _ => {
                        return Err(Failure::usage(
                            "--kind is human, agent, ci, service, mirror or oversight",
                        ));
                    }
                }
            }
            "--session" => req.session = Some(value()?),
            "--work-item" => req.work_item = Some(value()?),
            other => return Err(Failure::usage(format!("unknown flag {other}"))),
        }
    }
    if req.subject.is_empty() || req.scopes.is_empty() {
        return Err(Failure::usage(
            "token mint needs --subject and at least one --scope",
        ));
    }
    let key = keys::load_or_create(&config.key_path())
        .map_err(|e| Failure::failed(format!("signing key: {e}")))?;
    let token = mint(&key, req, now_s()).map_err(|e| Failure::failed(e.to_string()))?;
    // The token goes to stdout only, for the operator to store in Infisical.
    println!("{}", token.expose());
    Ok(())
}

/// `token revoke`: reads a token from stdin (never argv) and refuses it
/// from now on, for reads and writes. Only its `jti` and expiry are stored. The token
/// must still be live and signed by this server's key, since that is the
/// only way its `jti` is known.
fn token_revoke(config: &ServerConfig) -> Result<(), Failure> {
    let mut text = String::new();
    std::io::stdin()
        .take(graft_auth::MAX_TOKEN_LEN as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| Failure::failed(format!("read stdin: {e}")))?;
    let key = keys::load_or_create(&config.key_path())
        .map_err(|e| Failure::failed(format!("signing key: {e}")))?;
    let now = now_s();
    let claims = graft_auth::verify(
        &key.verifying_key(),
        &Token::from_encoded(text.trim().to_owned()),
        now,
        &NoDenylist,
    )
    .map_err(|_| {
        Failure::failed(
            "not a live token of this server (expired, malformed, or signed by another key)",
        )
    })?;
    if !config.meta_db.exists() {
        return Err(Failure::failed(format!(
            "{} does not exist; start the server once first",
            config.meta_db.display()
        )));
    }
    let deny = Denylist::open(&config.meta_db).map_err(Failure::failed)?;
    deny.revoke(&claims.jti, claims.exp, now)
        .map_err(Failure::failed)?;
    println!("revoked {} until {}", claims.jti, claims.exp);
    Ok(())
}

fn repo_create(config: &ServerConfig, name: &str) -> Result<(), Failure> {
    repo_create_quiet(config, name).map_err(Failure::failed)?;
    println!("repository {name} exists");
    Ok(())
}

pub(crate) fn repo_create_quiet(config: &ServerConfig, name: &str) -> Result<(), String> {
    if let Some(dir) = config.meta_db.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let meta = SqliteMetaStore::open(SqliteConfig::new(&config.meta_db))
        .map_err(|e| format!("open {}: {e:?}", config.meta_db.display()))?;
    // Only metadata changes; the object store stays with the server.
    let engine = Engine::new(
        Arc::new(meta),
        Arc::new(NoObjects),
        Arc::new(SystemClock),
        EngineConfig::default(),
    );
    let cx = operator(&format!("repo:{name}:admin"));
    runtime()
        .map_err(|failure| failure.0)?
        .block_on(engine.create_repo(&cx, name.to_owned()))
        .map_err(|e| e.to_string())
}

fn fsck(config: &ServerConfig, repo: &str) -> Result<(), Failure> {
    let (meta, objects) = serve::open_stores(config, None)
        .map_err(|e| Failure::failed(format!("{e} (fsck needs the server stopped)")))?;
    let report = runtime()?
        .block_on(fsck::fsck(&meta, &objects, repo))
        .map_err(Failure::failed)?;
    for line in &report.details {
        println!("problem: {line}");
    }
    println!(
        "fsck {repo}: {} changesets ({} collected), {} trees, {} blobs, {} bytes, {} refs, {} workspaces, {} problems",
        report.changesets,
        report.collected,
        report.trees,
        report.blobs,
        report.bytes,
        report.refs,
        report.workspaces,
        report.problems
    );
    if report.is_clean() {
        Ok(())
    } else {
        Err(Failure::failed(format!("fsck {repo}: not clean")))
    }
}

/// `gc <repo> [--dry-run] [--verify]`: one sweep pass (design §8.6), or
/// with `--dry-run` what one would collect. A pass is refused until the
/// operator turns deletion on for the repository (`gc deletion`).
fn gc(config: &ServerConfig, repo: &str, args: &[&str]) -> Result<(), Failure> {
    let (mut dry_run, mut verify) = (false, false);
    for flag in args {
        match *flag {
            "--dry-run" => dry_run = true,
            "--verify" => verify = true,
            _ => return Err(Failure::usage("gc <repo> [--dry-run] [--verify]")),
        }
    }
    let (meta, objects) = serve::open_stores(config, None)
        .map_err(|e| Failure::failed(format!("{e} (gc needs the server stopped)")))?;
    // One pass, run to its budget without the rate limit's pauses.
    let engine = Engine::new(
        Arc::new(meta),
        Arc::new(objects),
        Arc::new(SystemClock),
        config.engine_config(),
    )
    .with_gc(serve::gc_settings(config, Arc::new(graft_gc::NoPace)));
    let cx = serve::gc_context(repo);
    let rt = runtime()?;
    if dry_run {
        let report = rt
            .block_on(engine.gc(
                &cx,
                Gc {
                    repo: repo.to_owned(),
                    dry_run: true,
                },
            ))
            .map_err(|e| Failure::failed(e.to_string()))?;
        println!(
            "gc {repo} (dry run): {} changesets collectable, {} objects doomable, {} bytes",
            report.changesets, report.objects, report.bytes
        );
        return Ok(());
    }
    let r = rt
        .block_on(engine.gc_sweep(&cx, repo, verify))
        .map_err(|e| Failure::failed(e.to_string()))?;
    println!(
        "gc {repo}: {} workspaces lapsed ({} drafts abandoned), {} changesets collected, \
         {} rows moved, {} rows expired, {} objects doomed, {} deleted ({} recovered), \
         {} bytes reclaimed, {} skipped{}",
        r.lapsed,
        r.abandoned,
        r.collected,
        r.moved,
        r.expired,
        r.doomed,
        r.deleted,
        r.recovered,
        r.bytes,
        r.skipped,
        if r.more {
            "; more to do: run again"
        } else {
            ""
        }
    );
    Ok(())
}

/// `gc deletion <repo> on|off`: the operator's deletion switch, journalled
/// as an `AdminAction`. Off on every repository until turned on.
fn gc_deletion(config: &ServerConfig, repo: &str, switch: &str) -> Result<(), Failure> {
    let on = match switch {
        "on" => true,
        "off" => false,
        _ => return Err(Failure::usage("gc deletion <repo> on|off")),
    };
    if !config.meta_db.exists() {
        return Err(Failure::failed(format!(
            "{} does not exist; start the server once first",
            config.meta_db.display()
        )));
    }
    let meta = SqliteMetaStore::open(SqliteConfig::new(&config.meta_db))
        .map_err(|e| Failure::failed(format!("open {}: {e:?}", config.meta_db.display())))?;
    let rt = runtime()?;
    let id = rt
        .block_on(graft_store::MetaStore::repo(&meta, repo))
        .map_err(|e| Failure::failed(format!("{e:?}")))?
        .ok_or_else(|| Failure::failed(format!("no repository {repo}")))?;
    rt.block_on(graft_gc::set_deletion(&meta, id, on, "operator"))
        .map_err(|e| Failure::failed(format!("{e:?}")))?;
    println!("gc deletion for {repo} is {switch}");
    Ok(())
}

fn open_meta(config: &ServerConfig) -> Result<SqliteMetaStore, Failure> {
    if !config.meta_db.exists() {
        return Err(Failure::failed(format!(
            "{} does not exist; start the server once first",
            config.meta_db.display()
        )));
    }
    SqliteMetaStore::open(SqliteConfig::new(&config.meta_db))
        .map_err(|e| Failure::failed(format!("open {}: {e:?}", config.meta_db.display())))
}

/// `mirror credential <repo> <upstream>` (D41 §3.4, §6): seals the
/// credential read from stdin (never argv) into an existing mirror row, as
/// `SetMirrorCredential` under `mirror:bind` would. The interim per-row
/// PATs are seeded this way, e.g.
/// `printenv GRAFT_DEV_MIRROR_TOKEN_GRAFT | graft-server admin mirror credential graft <url>`.
/// Empty input clears the credential.
fn mirror_credential(config: &ServerConfig, repo: &str, upstream: &str) -> Result<(), Failure> {
    let ring = config
        .key_ring()
        .map_err(|e| Failure::failed(e.to_string()))?;
    let mut raw = Vec::new();
    std::io::stdin()
        .take(crate::credentials::MAX_CREDENTIAL as u64 + 2)
        .read_to_end(&mut raw)
        .map_err(|e| Failure::failed(format!("read stdin: {e}")))?;
    // One trailing newline (from `echo` or `printenv`) is not part of it.
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    let credential = crate::credentials::Secret::new(raw);
    let meta = open_meta(config)?;
    let rt = runtime()?;
    let id = rt
        .block_on(graft_store::MetaStore::repo(&meta, repo))
        .map_err(|e| Failure::failed(format!("{e:?}")))?
        .ok_or_else(|| Failure::failed(format!("no repository {repo}")))?;
    let row = rt
        .block_on(graft_store::MetaStore::get_mirror(&meta, id, upstream))
        .map_err(|e| Failure::failed(format!("{e:?}")))?
        .ok_or_else(|| Failure::failed(format!("no mirror of {repo} on that upstream")))?;
    let operator = Principal {
        subject: "operator".into(),
        kind: PrincipalKind::Human,
        session: None,
        work_item: None,
        scopes: vec!["mirror:bind".into()],
    };
    let req = graft_proto::pb::SetMirrorCredentialRequest {
        repo: repo.to_owned(),
        upstream: upstream.to_owned(),
        credential: credential.expose().to_vec(),
        expected_version: row.version,
    };
    let m = rt
        .block_on(crate::mirrors::set_credential(
            &meta,
            &operator,
            &ring,
            now_s().saturating_mul(1000),
            req,
        ))
        .map_err(|e| Failure::failed(e.to_string()))?;
    match m.kek_id {
        Some(k) => println!(
            "credential of {repo} sealed under {k}; row version {}",
            m.version
        ),
        None => println!("credential of {repo} cleared; row version {}", m.version),
    }
    Ok(())
}

/// `mirror rewrap` (D41 §3.4): re-wraps every mirror credential under the
/// active `credential_kek`, one transaction per row. Runs while the server
/// runs; once it reports no failures the old key can be retired.
fn mirror_rewrap(config: &ServerConfig) -> Result<(), Failure> {
    let ring = config
        .key_ring()
        .map_err(|e| Failure::failed(e.to_string()))?;
    let meta = open_meta(config)?;
    let rt = runtime()?;
    let now_ms = now_s().saturating_mul(1000);
    let report = rt
        .block_on(crate::mirrors::rewrap_all(&meta, &ring, now_ms))
        .map_err(|e| Failure::failed(e.to_string()))?;
    println!(
        "rewrapped {} credential(s) under {}; {} unchanged",
        report.rewrapped,
        ring.active_id().unwrap_or("-"),
        report.unchanged
    );
    if report.failed.is_empty() {
        return Ok(());
    }
    for (repo, upstream) in &report.failed {
        eprintln!("did not rewrap {repo} {upstream}");
    }
    Err(Failure::failed(format!(
        "{} credential(s) did not rewrap; keep the old key",
        report.failed.len()
    )))
}

fn backup(config: &ServerConfig, dir: &str, args: &[&str]) -> Result<(), Failure> {
    let objects = match args {
        [] => None,
        ["--objects"] => Some(config.objects_dir.as_path()),
        _ => return Err(Failure::usage("backup <dir> [--objects]")),
    };
    let s = backup::backup(&config.meta_db, objects, std::path::Path::new(dir))
        .map_err(Failure::failed)?;
    println!("metadata snapshot: {}", s.meta.display());
    if objects.is_some() {
        println!(
            "objects: {} copied ({} bytes), {} already present",
            s.objects_copied, s.bytes_copied, s.objects_present
        );
    }
    Ok(())
}

/// The operator acting on the host, holding exactly `scope`.
fn operator(scope: &str) -> CallContext {
    CallContext {
        principal: Principal {
            subject: "operator".into(),
            kind: PrincipalKind::Human,
            session: None,
            work_item: None,
            scopes: vec![scope.to_owned()],
        },
        request_id: "admin".into(),
        deadline_ms: None,
    }
}

/// An object store that holds nothing, for admin commands that touch only
/// metadata.
struct NoObjects;

impl ObjectStore for NoObjects {
    async fn put(&self, _repo: RepoId, _id: ObjectId, _frame: Vec<u8>) -> StoreResult<()> {
        Err(StoreError::Backend(
            "no object store in this command".into(),
        ))
    }
    async fn get(&self, _repo: RepoId, _id: ObjectId) -> StoreResult<Option<Vec<u8>>> {
        Ok(None)
    }
    async fn has(&self, _repo: RepoId, _ids: &[ObjectId]) -> StoreResult<Vec<ObjectId>> {
        Ok(Vec::new())
    }
    async fn delete(&self, _repo: RepoId, _id: ObjectId) -> StoreResult<()> {
        Ok(())
    }
    async fn stats(&self) -> StoreResult<StoreStats> {
        Ok(StoreStats::default())
    }
}
