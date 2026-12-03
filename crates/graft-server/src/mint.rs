//! Minting tokens (`docs/design.md` §12.1): the `MintToken` RPC and
//! `admin token mint`.
//!
//! Over the API a caller can mint only a token no broader than its own: it
//! must hold every scope it asks for, it cannot outlive its own token (the
//! TTL is capped by the server's maximum and by the caller's remaining
//! life), and only a service principal mints for another identity. On the
//! server host the operator mints any scopes (`admin token
//! mint`), which is how the first token exists.

use graft_auth::{Claims, Scope, SigningKey, Token};
use graft_model::{Clock as _, SystemClock};
use graft_proto::types::MintToken;
use graft_proto::{ApiError, Principal, PrincipalKind};

/// What to mint.
#[derive(Clone, Debug)]
pub(crate) struct MintRequest {
    pub(crate) subject: String,
    pub(crate) kind: PrincipalKind,
    pub(crate) scopes: Vec<String>,
    pub(crate) ttl_s: u64,
    pub(crate) session: Option<String>,
    pub(crate) work_item: Option<String>,
}

/// Seconds since the epoch, for token expiry.
pub(crate) fn now_s() -> i64 {
    SystemClock.now().ms.div_euclid(1000)
}

/// Mints `req` at `now_s`. Fails with `InvalidChange` on an empty subject,
/// a scope that does not parse, a zero TTL, or a scope its kind may not
/// carry ([`check_kind`]).
pub(crate) fn mint(key: &SigningKey, req: MintRequest, now_s: i64) -> Result<Token, ApiError> {
    if req.ttl_s == 0 {
        return Err(invalid("ttl"));
    }
    for s in &req.scopes {
        let scope = Scope::parse(s).map_err(|_| invalid("scope"))?;
        check_kind(&req, &scope)?;
    }
    let jti = graft_auth::new_jti().map_err(|_| ApiError::Unavailable {
        retry_after_ms: 1_000,
    })?;
    let exp = now_s.saturating_add(i64::try_from(req.ttl_s).unwrap_or(i64::MAX));
    let claims = Claims {
        principal: Principal {
            subject: req.subject,
            kind: req.kind,
            session: req.session,
            work_item: req.work_item,
            scopes: req.scopes,
        },
        exp,
        jti,
    };
    graft_auth::mint(key, &claims).map_err(|_| invalid("subject"))
}

/// Which token kinds may carry `scope` (D41, amended by WI-4387):
///
/// - `mirror:bind` and `mirror:export` only the operator kind (a human token
///   with no session), the `oversight` kind, or a `service` token. Never an
///   agent, session or CI token. The service token is the engine's: it is
///   already trusted to mint every session token, and it must hold these
///   grants to mint them into an oversight session's token.
/// - The mirror permission set (`repo:*:mirror`) only the `mirror` kind, and
///   the `mirror` kind nothing else (so never a `repo:<r>:land:<line>` scope,
///   WI-4711).
fn check_kind(req: &MintRequest, scope: &Scope) -> Result<(), ApiError> {
    let operator = (req.kind == PrincipalKind::Human && req.session.is_none())
        || matches!(req.kind, PrincipalKind::Oversight | PrincipalKind::Service);
    let mirror_set = matches!(scope, Scope::Mirror { .. });
    let allowed = if req.kind == PrincipalKind::Mirror {
        mirror_set
    } else {
        !mirror_set && (operator || !(scope.is_mirror_grant() || scope.is_any_line_land()))
    };
    if allowed {
        Ok(())
    } else {
        Err(invalid("scope-kind"))
    }
}

/// Most scopes one minted token may carry.
const MAX_SCOPES: usize = 32;
/// Longest subject, session or work item a minted token may carry.
const MAX_FIELD_BYTES: usize = 128;

/// The `MintToken` RPC. The new token is a subset of `caller` on every axis:
///
/// - **Scopes**: `caller` must hold every requested scope (a held `*`
///   repository or land line covers any; otherwise names and prefixes
///   compare exactly). A `*` land line is never delegated to an agent.
/// - **Life**: the TTL is at most the server's `max_ttl_s` and the caller's
///   remaining life (`caller_exp_s`), so the new token never outlives the
///   one that minted it. 0 asks for that maximum.
/// - **Identity**: only a service principal (an orchestrator) delegates: it names the
///   subject, session and work item of the token it mints, which is an
///   agent token. Any other caller mints for itself: an empty subject means
///   its own, a different one is refused, and the session and work item are
///   its own (unset, or equal to them). So nobody takes over another
///   principal's workspaces or forges the audit fields on its spans.
pub(crate) fn mint_for(
    key: &SigningKey,
    caller: &Principal,
    caller_exp_s: i64,
    req: MintToken,
    max_ttl_s: u64,
    now_s: i64,
) -> Result<Token, ApiError> {
    if req.scopes.is_empty() {
        return Err(invalid("scope"));
    }
    if req.scopes.len() > MAX_SCOPES {
        return Err(ApiError::LimitExceeded {
            limit: "token-scopes".into(),
            max: MAX_SCOPES as u64,
        });
    }
    for text in &req.scopes {
        let scope = Scope::parse(text).map_err(|_| invalid("scope"))?;
        let path = match &scope {
            Scope::Write { prefix, .. } => prefix.as_ref(),
            _ => None,
        };
        graft_auth::authorize(caller, &scope, path)?;
    }
    // Identity before lifetime: a refused delegation is always a denial,
    // not a ttl error that depends on how much life the caller has left.
    let want = requested_kind(caller, req.kind.as_deref())?;
    let (subject, kind, session, work_item) =
        identity(caller, req.subject, req.session, req.work_item, want)?;
    let remaining = u64::try_from(caller_exp_s.saturating_sub(now_s)).unwrap_or(0);
    let limit = max_ttl_s.min(remaining);
    if req.ttl_s > limit {
        return Err(ApiError::LimitExceeded {
            limit: "token-ttl".into(),
            max: limit,
        });
    }
    mint(
        key,
        MintRequest {
            subject,
            kind,
            scopes: req.scopes,
            ttl_s: if req.ttl_s == 0 { limit } else { req.ttl_s },
            session,
            work_item,
        },
        now_s,
    )
}

type Identity = (String, PrincipalKind, Option<String>, Option<String>);

/// The kind a mint asks for (D41 amendment, WI-4387). Absent keeps the
/// delegation kind; `oversight` is an oversight session token. The engine's
/// `service` token is the minter of session tokens, so it may ask for it; so
/// may an oversight token for itself. Anything else is refused.
fn requested_kind(
    caller: &Principal,
    asked: Option<&str>,
) -> Result<Option<PrincipalKind>, ApiError> {
    match asked {
        None => Ok(None),
        Some("oversight")
            if matches!(
                caller.kind,
                PrincipalKind::Service | PrincipalKind::Oversight
            ) =>
        {
            Ok(Some(PrincipalKind::Oversight))
        }
        Some("oversight") => Err(ApiError::PermissionDenied {
            scope: "delegate".into(),
            path: None,
        }),
        Some(_) => Err(invalid("kind")),
    }
}

/// Who a token minted by `caller` is: see [`mint_for`].
fn identity(
    caller: &Principal,
    subject: String,
    session: Option<String>,
    work_item: Option<String>,
    want: Option<PrincipalKind>,
) -> Result<Identity, ApiError> {
    for (rule, field) in [
        ("subject", Some(&subject)),
        ("session", session.as_ref()),
        ("work-item", work_item.as_ref()),
    ] {
        if field.is_some_and(|f| {
            f.len() > MAX_FIELD_BYTES || f.chars().any(|c| c.is_whitespace() || c.is_control())
        }) {
            return Err(invalid(rule));
        }
    }
    if caller.kind == PrincipalKind::Service {
        let subject = if subject.is_empty() {
            caller.subject.clone()
        } else {
            subject
        };
        let kind = match want {
            Some(PrincipalKind::Oversight) => PrincipalKind::Oversight,
            _ if subject != caller.subject || session.is_some() => PrincipalKind::Agent,
            _ => caller.kind,
        };
        return Ok((subject, kind, session, work_item));
    }
    let own = |asked: Option<String>, held: &Option<String>| match asked {
        Some(a) if Some(&a) != held.as_ref() => Err(()),
        _ => Ok(held.clone()),
    };
    let denied = || ApiError::PermissionDenied {
        scope: "delegate".into(),
        path: None,
    };
    if !subject.is_empty() && subject != caller.subject {
        return Err(denied());
    }
    let session = own(session, &caller.session).map_err(|()| denied())?;
    let work_item = own(work_item, &caller.work_item).map_err(|()| denied())?;
    Ok((caller.subject.clone(), caller.kind, session, work_item))
}

fn invalid(rule: &str) -> ApiError {
    ApiError::InvalidChange {
        path: String::new(),
        rule: rule.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graft_auth::NoDenylist;

    fn caller(scopes: &[&str]) -> Principal {
        Principal {
            subject: "vogt".into(),
            kind: PrincipalKind::Service,
            session: None,
            work_item: None,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn ask(scopes: &[&str], ttl_s: u64) -> MintToken {
        MintToken {
            subject: "ses_1".into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            ttl_s,
            session: Some("ses_1".into()),
            work_item: Some("WI-1".into()),
            kind: None,
        }
    }

    #[test]
    fn mints_no_broader_than_the_caller() {
        let key = SigningKey::from_seed(&[7; 32]);
        let vogt = caller(&["repo:r:admin"]);
        let token = mint_for(
            &key,
            &vogt,
            1_000 + 3600,
            ask(&["repo:r:write:src"], 60),
            3600,
            1_000,
        )
        .expect("narrower scopes mint");
        let claims =
            graft_auth::verify(&key.verifying_key(), &token, 1_000, &NoDenylist).expect("valid");
        assert_eq!(claims.exp, 1_060);
        assert_eq!(claims.principal.kind, PrincipalKind::Agent);
        assert_eq!(claims.principal.scopes, ["repo:r:write:src"]);

        let writer = caller(&["repo:r:write:src"]);
        assert!(matches!(
            mint_for(
                &key,
                &writer,
                4_600,
                ask(&["repo:r:write"], 60),
                3600,
                1_000
            ),
            Err(ApiError::PermissionDenied { .. })
        ));
        assert!(matches!(
            mint_for(
                &key,
                &vogt,
                4_600,
                ask(&["repo:other:read"], 60),
                3600,
                1_000
            ),
            Err(ApiError::PermissionDenied { .. })
        ));
        assert!(matches!(
            mint_for(&key, &vogt, 4_600, ask(&["repo:r:read"], 7200), 3600, 1_000),
            Err(ApiError::LimitExceeded { .. })
        ));
        assert!(matches!(
            mint_for(&key, &vogt, 4_600, ask(&["nonsense"], 60), 3600, 1_000),
            Err(ApiError::InvalidChange { .. })
        ));
    }

    #[test]
    fn a_token_never_outlives_its_caller() {
        let key = SigningKey::from_seed(&[7; 32]);
        let vogt = caller(&["repo:r:admin"]);
        // The caller has 30 s left: a longer TTL is refused, and the default
        // (0) is capped at what is left.
        assert!(matches!(
            mint_for(&key, &vogt, 1_030, ask(&["repo:r:read"], 60), 3600, 1_000),
            Err(ApiError::LimitExceeded { max: 30, .. })
        ));
        let token = mint_for(&key, &vogt, 1_030, ask(&["repo:r:read"], 0), 3600, 1_000)
            .expect("capped default");
        let claims =
            graft_auth::verify(&key.verifying_key(), &token, 1_000, &NoDenylist).expect("valid");
        assert_eq!(claims.exp, 1_030);
        // A caller whose token has expired mints nothing.
        assert!(mint_for(&key, &vogt, 1_000, ask(&["repo:r:read"], 0), 3600, 1_000).is_err());
    }

    #[test]
    fn a_refused_delegation_is_denied_however_much_life_the_caller_has_left() {
        let key = SigningKey::from_seed(&[7; 32]);
        let agent = Principal {
            subject: "ses_1".into(),
            kind: PrincipalKind::Agent,
            session: Some("ses_1".into()),
            work_item: None,
            scopes: vec!["repo:r:write".into()],
        };
        let mut req = ask(&["repo:r:write"], 600);
        req.subject = "alice".into();
        req.session = None;
        req.work_item = None;
        // Exactly the ttl asked, and a tick short of it: the identity
        // refusal must not lose to the ttl cap.
        for caller_exp_s in [1_000 + 600, 1_000 + 599, 1_000 + 1] {
            assert!(
                matches!(
                    mint_for(&key, &agent, caller_exp_s, req.clone(), 3600, 1_000),
                    Err(ApiError::PermissionDenied { .. })
                ),
                "exp {caller_exp_s}"
            );
        }
    }

    #[test]
    fn only_a_service_mints_for_another_identity() {
        let key = SigningKey::from_seed(&[7; 32]);
        let verify = |t: &Token| {
            graft_auth::verify(&key.verifying_key(), t, 1_000, &NoDenylist)
                .expect("valid")
                .principal
        };
        let bob = Principal {
            subject: "bob".into(),
            kind: PrincipalKind::Human,
            session: Some("ses_b".into()),
            work_item: None,
            scopes: vec!["repo:r:write".into()],
        };
        let as_bob = |subject: &str, session: Option<&str>, work_item: Option<&str>| MintToken {
            subject: subject.into(),
            scopes: vec!["repo:r:read".into()],
            ttl_s: 60,
            session: session.map(Into::into),
            work_item: work_item.map(Into::into),
            kind: None,
        };
        for req in [
            as_bob("alice", None, None),
            as_bob("", Some("ses_x"), None),
            as_bob("bob", None, Some("WI-1")),
        ] {
            assert!(
                matches!(
                    mint_for(&key, &bob, 4_600, req.clone(), 3600, 1_000),
                    Err(ApiError::PermissionDenied { .. })
                ),
                "{req:?}"
            );
        }
        // Its own identity, named or not, with its own session.
        for req in [as_bob("", None, None), as_bob("bob", Some("ses_b"), None)] {
            let p = verify(&mint_for(&key, &bob, 4_600, req, 3600, 1_000).expect("mints"));
            assert_eq!(
                (
                    p.subject.as_str(),
                    p.kind,
                    p.session.as_deref(),
                    p.work_item
                ),
                ("bob", PrincipalKind::Human, Some("ses_b"), None)
            );
        }
        // A service names the identity; the token is an agent's.
        let vogt = caller(&["repo:r:write"]);
        let p = verify(
            &mint_for(&key, &vogt, 4_600, as_bob("ses_9", None, None), 3600, 1_000)
                .expect("delegates"),
        );
        assert_eq!(
            (p.subject.as_str(), p.kind),
            ("ses_9", PrincipalKind::Agent)
        );
        // Fields are bounded and printable.
        for req in [
            as_bob(&"x".repeat(MAX_FIELD_BYTES + 1), None, None),
            as_bob("ses 9", None, None),
            as_bob("ses_9", Some("a\nb"), None),
        ] {
            assert!(matches!(
                mint_for(&key, &vogt, 4_600, req, 3600, 1_000),
                Err(ApiError::InvalidChange { .. })
            ));
        }
    }

    #[test]
    fn a_service_mints_the_oversight_kind_but_an_oversight_token_cannot_delegate() {
        let key = SigningKey::from_seed(&[7; 32]);
        let verify = |t: &Token| {
            graft_auth::verify(&key.verifying_key(), t, 1_000, &NoDenylist)
                .expect("valid")
                .principal
        };
        let ask_oversight = |subject: &str, session: Option<&str>, scopes: &[&str]| MintToken {
            subject: subject.into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            ttl_s: 60,
            session: session.map(Into::into),
            work_item: None,
            kind: Some("oversight".into()),
        };

        // The engine's service token holds the mirror grants; it mints an
        // oversight session token for a subject it names.
        let engine = caller(&[
            "repo:r:read",
            "repo:r:write",
            "repo:r:drafts",
            "repo:r:land:main",
            "mirror:bind",
            "mirror:export",
        ]);
        let minted = mint_for(
            &key,
            &engine,
            4_600,
            ask_oversight("ses_9", Some("ses_9"), &["repo:r:read", "mirror:bind"]),
            3600,
            1_000,
        )
        .expect("a service mints the oversight kind");
        let p = verify(&minted);
        assert_eq!(
            (p.subject.as_str(), p.kind, p.session.as_deref()),
            ("ses_9", PrincipalKind::Oversight, Some("ses_9"))
        );
        assert!(p.scopes.contains(&"mirror:bind".to_string()));

        // A service that does not hold the grant cannot delegate it.
        assert!(matches!(
            mint_for(
                &key,
                &caller(&["repo:r:read"]),
                4_600,
                ask_oversight("ses_9", None, &["mirror:bind"]),
                3600,
                1_000
            ),
            Err(ApiError::PermissionDenied { .. })
        ));

        // An oversight token may ask for its own kind, and nothing else.
        let oversight = Principal {
            subject: "ses_o".into(),
            kind: PrincipalKind::Oversight,
            session: Some("ses_o".into()),
            work_item: None,
            scopes: vec!["mirror:bind".into()],
        };
        let own = mint_for(
            &key,
            &oversight,
            4_600,
            ask_oversight("", Some("ses_o"), &["mirror:bind"]),
            3600,
            1_000,
        )
        .expect("an oversight token mints for itself");
        assert_eq!(verify(&own).kind, PrincipalKind::Oversight);
        assert!(matches!(
            mint_for(
                &key,
                &oversight,
                4_600,
                ask_oversight("alice", None, &["mirror:bind"]),
                3600,
                1_000
            ),
            Err(ApiError::PermissionDenied { .. })
        ));

        // An agent cannot ask for the kind at all.
        assert!(matches!(
            mint_for(
                &key,
                &Principal {
                    subject: "ses_a".into(),
                    kind: PrincipalKind::Agent,
                    session: Some("ses_a".into()),
                    work_item: None,
                    scopes: vec!["mirror:bind".into()],
                },
                4_600,
                ask_oversight("", Some("ses_a"), &["mirror:bind"]),
                3600,
                1_000
            ),
            Err(ApiError::PermissionDenied { .. })
        ));
    }

    fn admin_mint(
        kind: PrincipalKind,
        session: Option<&str>,
        scopes: &[&str],
    ) -> Result<Token, ApiError> {
        let key = SigningKey::from_seed(&[7; 32]);
        mint(
            &key,
            MintRequest {
                subject: "s".into(),
                kind,
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                ttl_s: 60,
                session: session.map(Into::into),
                work_item: None,
            },
            1_000,
        )
    }

    fn refused(r: Result<Token, ApiError>) -> bool {
        matches!(r, Err(ApiError::InvalidChange { rule, .. }) if rule == "scope-kind")
    }

    #[test]
    fn a_mirror_token_carries_only_the_mirror_set() {
        let ok = admin_mint(PrincipalKind::Mirror, None, &["repo:*:mirror"]).expect("mints");
        let claims = graft_auth::verify(
            &SigningKey::from_seed(&[7; 32]).verifying_key(),
            &ok,
            1_000,
            &NoDenylist,
        )
        .expect("valid");
        assert_eq!(claims.principal.kind, PrincipalKind::Mirror);
        for extra in [
            "repo:r:read",
            "repo:*:read",
            "repo:r:admin",
            "repos:admin",
            "mirror:bind",
            "mirror:export",
            "objects:read",
        ] {
            assert!(
                refused(admin_mint(
                    PrincipalKind::Mirror,
                    None,
                    &["repo:*:mirror", extra]
                )),
                "{extra}"
            );
        }
        // And no other kind carries the mirror set.
        for kind in [
            PrincipalKind::Human,
            PrincipalKind::Agent,
            PrincipalKind::Ci,
            PrincipalKind::Service,
        ] {
            assert!(
                refused(admin_mint(kind, None, &["repo:*:mirror"])),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_mirror_token_never_carries_a_land_scope() {
        for scope in ["repo:r:land:main", "repo:*:land:backlog-1"] {
            assert!(
                refused(admin_mint(PrincipalKind::Mirror, None, &[scope])),
                "{scope} alone"
            );
            assert!(
                refused(admin_mint(
                    PrincipalKind::Mirror,
                    None,
                    &["repo:*:mirror", scope]
                )),
                "{scope} beside the mirror set"
            );
            // Other kinds are unchanged: they still mint a land scope.
            for kind in [
                PrincipalKind::Human,
                PrincipalKind::Agent,
                PrincipalKind::Ci,
                PrincipalKind::Service,
            ] {
                admin_mint(kind, None, &[scope]).expect("land mints for other kinds");
            }
        }
    }

    #[test]
    fn bind_and_export_mint_only_into_the_operator_oversight_or_service_kind() {
        for scope in ["mirror:bind", "mirror:export"] {
            admin_mint(PrincipalKind::Human, None, &[scope]).expect("operator mints");
            admin_mint(PrincipalKind::Oversight, None, &[scope]).expect("oversight mints");
            admin_mint(PrincipalKind::Service, None, &[scope]).expect("the engine mints");
            for (kind, session) in [
                (PrincipalKind::Agent, Some("ses_1")),
                (PrincipalKind::Agent, None),
                (PrincipalKind::Human, Some("ses_1")),
                (PrincipalKind::Ci, None),
            ] {
                assert!(
                    refused(admin_mint(kind, session, &[scope])),
                    "{scope} into {kind:?} {session:?}"
                );
            }
        }
        // repos:admin is delegable.
        admin_mint(PrincipalKind::Agent, Some("ses_1"), &["repos:admin"]).expect("delegable");
    }

    #[test]
    fn a_service_cannot_delegate_bind_or_export_to_an_agent() {
        let key = SigningKey::from_seed(&[7; 32]);
        let vogt = caller(&["mirror:bind", "mirror:export", "repos:admin"]);
        for scope in ["mirror:bind", "mirror:export"] {
            assert!(refused(mint_for(
                &key,
                &vogt,
                4_600,
                ask(&[scope], 60),
                3600,
                1_000
            )));
        }
        mint_for(&key, &vogt, 4_600, ask(&["repos:admin"], 60), 3600, 1_000)
            .expect("repos:admin delegates");
    }

    #[test]
    fn a_service_with_wildcard_lines_mints_for_a_new_repository() {
        let key = SigningKey::from_seed(&[7; 32]);
        let vogt = caller(&["repo:*:read", "repo:*:write", "repo:*:land:*"]);
        let token = mint_for(
            &key,
            &vogt,
            4_600,
            ask(
                &[
                    "repo:email-rs:read",
                    "repo:email-rs:write",
                    "repo:email-rs:land:backlog-1",
                ],
                60,
            ),
            3600,
            1_000,
        )
        .expect("mints for a repository onboarded after the caller");
        let claims =
            graft_auth::verify(&key.verifying_key(), &token, 1_000, &NoDenylist).expect("valid");
        assert_eq!(claims.principal.kind, PrincipalKind::Agent);
        // The wildcard line itself is never delegated to an agent.
        for scope in ["repo:*:land:*", "repo:email-rs:land:*"] {
            assert!(refused(mint_for(
                &key,
                &vogt,
                4_600,
                ask(&[scope], 60),
                3600,
                1_000
            )));
        }
    }

    #[test]
    fn a_wildcard_line_mints_only_into_the_operator_oversight_or_service_kind() {
        for scope in ["repo:*:land:*", "repo:a:land:*"] {
            admin_mint(PrincipalKind::Human, None, &[scope]).expect("operator mints");
            admin_mint(PrincipalKind::Oversight, None, &[scope]).expect("oversight mints");
            admin_mint(PrincipalKind::Service, None, &[scope]).expect("the engine mints");
            for (kind, session) in [
                (PrincipalKind::Agent, Some("ses_1")),
                (PrincipalKind::Agent, None),
                (PrincipalKind::Human, Some("ses_1")),
                (PrincipalKind::Ci, None),
                (PrincipalKind::Mirror, None),
            ] {
                assert!(
                    refused(admin_mint(kind, session, &[scope])),
                    "{scope} into {kind:?} {session:?}"
                );
            }
        }
    }
}
