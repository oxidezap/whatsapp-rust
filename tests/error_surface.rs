//! The contract for the public error surface.
//!
//! Two kinds of test live here. The `surface_*` ones read the crate sources and
//! fail on any error type that departs from the pattern, including one added in
//! a future PR that never touches this file. The rest pin the behaviour that
//! makes a failure recoverable by type.

use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use wacore_binary::OwnedNodeRef;
use wacore_binary::builder::NodeBuilder;

use whatsapp_rust::client::{ConnectError, ConnectStage};
use whatsapp_rust::handshake::HandshakeError;

use wacore::request::{IqError as CoreIqError, ServerErrorCode};
use wacore::store::error::StoreError;
use whatsapp_rust::features::{
    BlockingError, ChatStateError, CommunityError, ContactError, GroupError, MediaReuploadError,
    MexError, NewsletterError, PollError, PresenceError, ProfileError, StanzaResponseError,
    TcTokenError,
};
use whatsapp_rust::http::HttpStatusError;
use whatsapp_rust::{
    ClientError, ErrorChainExt, IqError, RejectionStanza, SendError, ServerRejection,
};

// ── Source scan ─────────────────────────────────────────────────────────────

fn rust_sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {dir:?}: {e}"));
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    walk(&root.join("src"), &mut out);
    walk(&root.join("wacore/src"), &mut out);
    out.sort();
    out
}

/// Every `enum` in `text`, including those nested in inline modules.
fn enums_of(text: &str) -> Vec<syn::ItemEnum> {
    fn collect(items: &[syn::Item], out: &mut Vec<syn::ItemEnum>) {
        for item in items {
            match item {
                syn::Item::Enum(item) => out.push(item.clone()),
                syn::Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        collect(items, out);
                    }
                }
                _ => {}
            }
        }
    }
    // A parse failure must be loud: silently skipping a file would let an
    // unchecked error enum through, which is the whole thing this guards.
    let file = syn::parse_file(text).expect("parse Rust source");
    let mut out = Vec::new();
    collect(&file.items, &mut out);
    out
}

fn has_attribute(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident(name))
}

/// A `thiserror` enum, identified by its variants carrying `#[error(..)]`.
fn is_error_enum(item: &syn::ItemEnum) -> bool {
    item.variants
        .iter()
        .any(|variant| has_attribute(&variant.attrs, "error"))
}

/// Names of error enums in `text` that are `pub` and lack `#[non_exhaustive]`.
fn error_enums_missing_non_exhaustive(text: &str) -> Vec<String> {
    enums_of(text)
        .iter()
        .filter(|item| matches!(item.vis, syn::Visibility::Public(_)))
        .filter(|item| is_error_enum(item))
        .filter(|item| !has_attribute(&item.attrs, "non_exhaustive"))
        .map(|item| item.ident.to_string())
        .collect()
}

/// Names of variants in `text` annotated `#[error(transparent)]`.
fn transparent_variants(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in enums_of(text) {
        for variant in &item.variants {
            for attr in &variant.attrs {
                if attr.path().is_ident("error")
                    && attr
                        .parse_args::<syn::Ident>()
                        .is_ok_and(|arg| arg == "transparent")
                {
                    out.push(format!("{}::{}", item.ident, variant.ident));
                }
            }
        }
    }
    out
}

/// `#[error(transparent)]` delegates `source()` to the *wrapped error\'s own*
/// source, so a wrapped leaf disappears from the chain entirely and can never
/// be downcast. `#[error("{0}")]` renders identically and keeps it reachable.
///
/// This is a blanket policy, deliberately wider than the reported symptom: it
/// covers private enums too, because today\'s private error is tomorrow\'s public
/// one and the attribute is invisible at the point where it hurts. Waiving it
/// for a case where erasure is genuinely wanted is a decision to argue for in
/// review, not to make silently.
#[test]
fn surface_has_no_transparent_error_attribute() {
    let mut offenders = Vec::new();
    for file in rust_sources() {
        let text = std::fs::read_to_string(&file).expect("read source");
        for variant in transparent_variants(&text) {
            offenders.push(format!("{} {}", file.display(), variant));
        }
    }
    assert!(
        offenders.is_empty(),
        "`#[error(transparent)]` erases the wrapped error from the source chain. \
         Use `#[error(\"{{0}}\")]`, which renders the same text and keeps it \
         downcastable. Found at:\n  {}",
        offenders.join("\n  ")
    );
}

/// A new variant is a breaking change for anyone matching exhaustively unless
/// the enum is sealed against it.
/// Operation errors closed by design: adding a variant is a breaking
/// change the caller must absorb, and the api-consumer crate proves the
/// exhaustive matches compile. Breaking changes in these enums ride the
/// compatibility preparing phase, the same gate every other breaking
/// change uses, so the closure is recorded here instead of hidden.
const CLOSED_OPERATION_ERRORS: &[&str] = &[
    "SendError",
    "ClientError",
    "ConnectError",
    "DownloadCause",
    "FetchStickerPackError",
    "MediaDownloadError",
    "ClientDownloadError",
    "ClientUploadError",
    "InvalidSendRequest",
    "KeyField",
    "EmptyField",
    "ChatRequirement",
    "RecipientRequirement",
    "MissingMaterial",
    "InvalidArgument",
    "GroupHistoryStale",
];

#[test]
fn surface_error_enums_are_non_exhaustive() {
    let mut offenders = Vec::new();
    for file in rust_sources() {
        let text = std::fs::read_to_string(&file).expect("read source");
        for name in error_enums_missing_non_exhaustive(&text) {
            if CLOSED_OPERATION_ERRORS.contains(&name.as_str()) {
                continue;
            }
            offenders.push(format!("{} {}", file.display(), name));
        }
    }
    assert!(
        offenders.is_empty(),
        "public error enums must be `#[non_exhaustive]` so a new variant is not \
         a breaking change. Found without it:\n  {}",
        offenders.join("\n  ")
    );
}

// ── The scanner guards itself ───────────────────────────────────────────────
//
// Text scanning got both of these wrong: a blank line between the attribute and
// the declaration hid `#[non_exhaustive]`, and an unbalanced brace in a doc
// comment truncated the enum so it stopped looking like an error enum at all.
// The second was fail-open, which is why this is parsed rather than scanned.

#[test]
fn scanner_sees_attributes_separated_by_a_blank_line() {
    let source = "#[derive(Debug, thiserror::Error)]\n#[non_exhaustive]\n\npub enum E {\n    #[error(\"x\")]\n    V,\n}";
    assert!(error_enums_missing_non_exhaustive(source).is_empty());
}

#[test]
fn scanner_sees_through_unbalanced_braces_in_doc_comments() {
    let source = "#[derive(Debug, thiserror::Error)]\npub enum E {\n    /// shape: { \"k\": v }}\n    #[error(\"x\")]\n    V,\n}";
    assert_eq!(error_enums_missing_non_exhaustive(source), vec!["E"]);
}

#[test]
fn scanner_sees_transparent_followed_by_other_text() {
    let source =
        "pub enum E {\n    #[error(transparent)] // legacy\n    V(#[from] std::fmt::Error),\n}";
    assert_eq!(transparent_variants(source), vec!["E::V"]);
}

#[test]
fn scanner_reads_a_declaration_whose_header_wraps() {
    let source =
        "#[derive(Debug, thiserror::Error)]\npub enum\n    E\n{\n    #[error(\"x\")]\n    V,\n}";
    assert_eq!(error_enums_missing_non_exhaustive(source), vec!["E"]);
}

#[test]
fn scanner_ignores_enums_that_are_not_errors() {
    // Prose mentioning Error, and a variant named Error, must not be enough.
    let source = "/// Errors are boxed here.\n#[derive(Debug)]\npub enum Outcome {\n    Value(u8),\n    Error(Box<u8>),\n}";
    assert!(error_enums_missing_non_exhaustive(source).is_empty());
}

#[test]
fn scanner_ignores_private_and_empty_enums_for_non_exhaustive() {
    let private = "#[derive(Debug, thiserror::Error)]\nenum E {\n    #[error(\"x\")]\n    V,\n}";
    assert!(error_enums_missing_non_exhaustive(private).is_empty());
    let empty = "#[derive(Debug)]\npub enum E {}";
    assert!(error_enums_missing_non_exhaustive(empty).is_empty());
}

#[test]
fn scanner_finds_enums_nested_in_modules() {
    let source = "mod inner {\n    #[derive(Debug, thiserror::Error)]\n    pub enum E {\n        #[error(\"x\")]\n        V,\n    }\n}";
    assert_eq!(error_enums_missing_non_exhaustive(source), vec!["E"]);
}

// ── Helpers ─────────────────────────────────────────────────────────────────

fn rejected(code: u16) -> IqError {
    IqError::ServerError {
        code,
        text: "forbidden".to_string(),
        error_type: Some("cancel".to_string()),
        backoff: None,
        response: rejection_stanza(code, "forbidden"),
    }
}

/// The `<iq type="error">` a rejection carries, decoded the way the receive path decodes it.
fn rejection_stanza(code: u16, text: &str) -> RejectionStanza {
    let node = NodeBuilder::new("iq")
        .attr("type", "error")
        .children([NodeBuilder::new("error")
            .attr("code", code.to_string())
            .attr("text", text.to_string())
            .build()])
        .build();
    let mut bytes = wacore_binary::marshal::marshal(&node).expect("the stanza should marshal");
    // marshal() prepends a format byte OwnedNodeRef::new does not expect.
    bytes.remove(0);
    Arc::new(OwnedNodeRef::new(bytes).expect("the stanza should decode")).into()
}

#[track_caller]
fn assert_source_is<T: StdError + 'static>(err: &(dyn StdError + 'static), what: &str) {
    let source = err
        .source()
        .unwrap_or_else(|| panic!("{what}: source() is None, the wrapped error was erased"));
    assert!(
        source.downcast_ref::<T>().is_some(),
        "{what}: source() is not a {}",
        std::any::type_name::<T>()
    );
}

#[test]
fn group_normalization_errors_preserve_display_and_typed_sources() {
    use wacore::stanza::groups::actions_normalized::GroupActionParseError;
    use wacore::stanza::groups::create_normalized::CreateParseError;
    use wacore::stanza::groups::normalized::GroupParseError;
    use wacore::stanza::groups::suggestions_normalized::SuggestionParseError;

    let parse = GroupActionParseError::from(GroupParseError::Field("id"));
    assert_eq!(parse.to_string(), "missing or invalid id");
    assert_source_is::<GroupParseError>(&parse, "GroupActionParseError::Parse");

    let create = GroupActionParseError::from(CreateParseError::Field("subject"));
    assert_eq!(create.to_string(), "missing or invalid subject");
    assert_source_is::<CreateParseError>(&create, "GroupActionParseError::Create");

    let suggestion = GroupActionParseError::from(SuggestionParseError::Field("owner"));
    assert_eq!(suggestion.to_string(), "missing or invalid owner");
    assert_source_is::<SuggestionParseError>(&suggestion, "GroupActionParseError::Suggestion");

    let envelope = GroupParseError::Action(Box::new(create));
    assert_eq!(envelope.to_string(), "missing or invalid subject");
    assert_source_is::<Box<GroupActionParseError>>(&envelope, "GroupParseError::Action");
    assert_source_is::<CreateParseError>(envelope.source().unwrap(), "nested create error");
}

// ── Every wrapping variant keeps its typed source ───────────────────────────

/// One sample per public variant that wraps a typed error. Complements
/// [`surface_has_no_transparent_error_attribute`]: the scan proves the
/// attribute is right, this proves the resulting chain actually is.
#[test]
fn wrapping_variants_preserve_their_typed_source() {
    assert_source_is::<IqError>(&BlockingError::Iq(rejected(403)), "BlockingError::Iq");
    assert_source_is::<IqError>(&ContactError::Iq(rejected(403)), "ContactError::Iq");
    assert_source_is::<IqError>(&GroupError::Iq(rejected(403)), "GroupError::Iq");
    assert_source_is::<IqError>(&NewsletterError::Iq(rejected(403)), "NewsletterError::Iq");
    assert_source_is::<IqError>(&ProfileError::Iq(rejected(403)), "ProfileError::Iq");
    assert_source_is::<IqError>(&CommunityError::Iq(rejected(403)), "CommunityError::Iq");
    assert_source_is::<IqError>(&TcTokenError::Iq(rejected(403)), "TcTokenError::Iq");

    let mex = || MexError::Request(rejected(403));
    assert_source_is::<MexError>(&GroupError::Mex(mex()), "GroupError::Mex");
    assert_source_is::<MexError>(&CommunityError::Mex(mex()), "CommunityError::Mex");
    assert_source_is::<MexError>(&NewsletterError::Mex(mex()), "NewsletterError::Mex");

    let client = || ClientError::NotConnected;
    assert_source_is::<ClientError>(&PresenceError::Client(client()), "PresenceError::Client");
    assert_source_is::<ClientError>(&ChatStateError::Client(client()), "ChatStateError::Client");
    assert_source_is::<ClientError>(&ProfileError::Client(client()), "ProfileError::Client");
    assert_source_is::<ClientError>(
        &NewsletterError::Client(client()),
        "NewsletterError::Client",
    );
    assert_source_is::<ClientError>(
        &MediaReuploadError::Client(client().into()),
        "MediaReuploadError::Client",
    );
    assert_source_is::<ClientError>(
        &StanzaResponseError::Client(client()),
        "StanzaResponseError::Client",
    );
    assert_source_is::<ClientError>(&SendError::Client(client()), "SendError::Client");

    assert_source_is::<StoreError>(
        &TcTokenError::Store(StoreError::DeviceNotFound(1)),
        "TcTokenError::Store",
    );
    assert_source_is::<SendError>(&PollError::Send(SendError::NotLoggedIn), "PollError::Send");
    assert_source_is::<GroupError>(
        &CommunityError::Group(GroupError::DescriptionConflict),
        "CommunityError::Group",
    );
}

/// The core error is non-exhaustive, so the facade's fallback cannot be
/// reached with a currently constructible unknown variant. Guard the real
/// conversion arm structurally until a future core variant makes it runnable.
#[test]
fn iq_conversion_fallback_preserves_the_core_error_source() {
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/request.rs"))
            .expect("read request conversion");
    let file = syn::parse_file(&source).expect("parse request conversion");
    let _method = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Impl(item) => Some(item),
            _ => None,
        })
        .flat_map(|item| item.items.iter())
        .find_map(|item| match item {
            syn::ImplItem::Fn(method) if method.sig.ident == "from_response" => Some(method),
            _ => None,
        })
        .expect("find IqError::from_response");
    let body = &_method.block;
    let match_expr = body.stmts.iter().find_map(|statement| match statement {
        syn::Stmt::Expr(syn::Expr::Match(expr), _) => Some(expr),
        _ => None,
    });
    let match_expr = match_expr.expect("from_response must match the core error");
    let fallback = match_expr
        .arms
        .iter()
        .find(|arm| matches!(&arm.pat, syn::Pat::Ident(pattern) if pattern.ident == "other"))
        .expect("from_response must retain a fallback arm for the non-exhaustive core enum");
    let syn::Expr::Call(outer) = fallback.body.as_ref() else {
        panic!("fallback must construct the facade error");
    };
    let syn::Expr::Path(outer_path) = outer.func.as_ref() else {
        panic!("fallback must call a named facade variant");
    };
    assert_eq!(
        outer_path.path.segments.last().unwrap().ident,
        "Unclassified"
    );
    assert_eq!(outer.args.len(), 1);
    let syn::Expr::Path(source_path) = &outer.args[0] else {
        panic!("fallback must pass the captured core error directly");
    };
    assert_eq!(source_path.path.segments.last().unwrap().ident, "other");
}

// ── The reported symptom ────────────────────────────────────────────────────

/// Regression for the original report: a `403` from a group operation was
/// unrecoverable because `GroupError::Iq` erased the `IqError`.
#[test]
fn group_server_rejection_exposes_code_and_text() {
    let err = GroupError::Iq(rejected(403));

    let rejection = err
        .server_rejection()
        .expect("a server rejection is recoverable from a group error");
    assert_eq!(rejection.code, 403);
    assert_eq!(rejection.text, "forbidden");
    assert_eq!(rejection.error_type, Some("cancel"));

    // The same fact is reachable by hand, for a consumer that walks the chain
    // itself rather than using the trait.
    let source = StdError::source(&err).expect("source preserved");
    assert!(matches!(
        source.downcast_ref::<IqError>(),
        Some(IqError::ServerError { code: 403, .. })
    ));
}

/// The other half of the report: the `409` a group description update gets when
/// the `prev` token is stale.
#[test]
fn group_description_conflict_409_exposes_its_code() {
    let err = GroupError::Iq(IqError::ServerError {
        code: 409,
        text: "conflict".to_string(),
        error_type: None,
        backoff: None,
        response: rejection_stanza(409, "conflict"),
    });
    let rejection = err.server_rejection().expect("409 is recoverable");
    assert_eq!(rejection.code, 409);
    assert_eq!(rejection.error_type, None);
}

/// `Display` is unchanged by the switch away from `transparent`: it still
/// renders the wrapped error verbatim.
#[test]
fn wrapping_variants_render_the_wrapped_error_verbatim() {
    let inner = rejected(403);
    let rendered = inner.to_string();
    assert_eq!(GroupError::Iq(rejected(403)).to_string(), rendered);
    assert_eq!(ProfileError::Iq(rejected(403)).to_string(), rendered);
    assert_eq!(
        PresenceError::Client(ClientError::NotConnected).to_string(),
        ClientError::NotConnected.to_string()
    );
}

// ── Domain-agnostic recovery ────────────────────────────────────────────────

/// Goal: code written against one domain works for every other. The helper
/// below names no concrete error type.
fn code_of(err: &(dyn StdError + 'static)) -> Option<u16> {
    err.server_rejection().map(|r: ServerRejection<'_>| r.code)
}

#[test]
fn server_rejection_is_recovered_the_same_way_in_every_domain() {
    let domains: Vec<Box<dyn StdError>> = vec![
        Box::new(GroupError::Iq(rejected(403))),
        Box::new(NewsletterError::Iq(rejected(403))),
        Box::new(ProfileError::Iq(rejected(403))),
        Box::new(BlockingError::Iq(rejected(403))),
        Box::new(CommunityError::Iq(rejected(403))),
        Box::new(ContactError::Iq(rejected(403))),
        Box::new(TcTokenError::Iq(rejected(403))),
        // Nested two domains deep.
        Box::new(CommunityError::Group(GroupError::Iq(rejected(403)))),
        // Reached through the shared cross-crate carrier instead of an IqError.
        Box::new(GroupError::Internal(Box::new(ServerErrorCode {
            code: 403,
            text: "forbidden".to_string(),
            error_type: None,
            backoff: None,
        }))),
    ];
    for err in &domains {
        assert_eq!(code_of(err.as_ref()), Some(403), "failed for {err:?}");
    }
}

/// The same for a refused HTTP exchange. The helper names no concrete error
/// type either, so a caller handling a CDN status handles an upload one.
fn http_status_of(err: &(dyn StdError + 'static)) -> Option<u16> {
    err.http_status()
}

#[test]
fn http_status_is_recovered_wherever_it_comes_from() {
    // As the media paths build it: a message the caller can log, with the
    // status underneath as a typed node.
    let media = anyhow::Error::new(HttpStatusError { status: 429 })
        .context("Download failed with status: 429");
    let cause: &(dyn StdError + 'static) = media.as_ref();
    assert_eq!(http_status_of(cause), Some(429));

    // Nested one layer deeper, inside a domain error carrying the same anyhow.
    let nested = GroupError::Internal(
        anyhow::Error::new(HttpStatusError { status: 429 })
            .context("Upload failed 429")
            .into(),
    );
    assert_eq!(http_status_of(&nested), Some(429));

    // Reached directly, with no wrapping at all.
    assert_eq!(HttpStatusError { status: 503 }.http_status(), Some(503));
}

#[test]
fn timeout_is_recovered_across_domains() {
    assert!(GroupError::Iq(IqError::Timeout).is_timeout());
    assert!(ProfileError::Iq(IqError::Timeout).is_timeout());
    assert!(CommunityError::Group(GroupError::Iq(IqError::Timeout)).is_timeout());
    assert!(!GroupError::Iq(rejected(403)).is_timeout());
}

/// Connect and handshake run out of time without any `IqError` involved, and
/// the crate already tells those apart from every other connect failure.
#[test]
fn connect_and_handshake_timeouts_are_recovered_too() {
    let connect = ConnectError::Timeout {
        stage: ConnectStage::Socket,
        timeout: Duration::from_secs(10),
    };
    assert!(connect.is_timeout());
    assert!(HandshakeError::Timeout.is_timeout());
    // Reached through the wrapper as well.
    assert!(ConnectError::Handshake(HandshakeError::Timeout).is_timeout());

    // Neighbouring failures of the same flow are not timeouts.
    assert!(!ConnectError::AlreadyConnected.is_timeout());
    assert!(!HandshakeError::StreamClosed.is_timeout());
    assert!(!ConnectError::Handshake(HandshakeError::Disconnected).is_timeout());
}

#[test]
fn transport_loss_is_recovered_across_domains() {
    assert!(PresenceError::Client(ClientError::NotConnected).is_transport_unavailable());
    assert!(NewsletterError::Client(ClientError::NotConnected).is_transport_unavailable());
    assert!(GroupError::Iq(IqError::NotConnected).is_transport_unavailable());
    assert!(SendError::Client(ClientError::NotConnected).is_transport_unavailable());
    // A refusal is not a disconnection.
    assert!(!GroupError::Iq(rejected(403)).is_transport_unavailable());
}

#[test]
fn store_failure_is_recovered_across_domains() {
    let err = TcTokenError::Store(StoreError::DeviceNotFound(7));
    assert!(matches!(
        err.store_failure(),
        Some(StoreError::DeviceNotFound(7))
    ));
    assert!(GroupError::Iq(rejected(403)).store_failure().is_none());
}

/// A `wacore` error reaches the same answers, so the two `IqError` types are
/// not a distinction the consumer has to know about.
#[test]
fn the_wacore_iq_error_answers_identically() {
    let core = CoreIqError::ServerError {
        code: 401,
        text: "unauthorized".to_string(),
        error_type: None,
        backoff: Some(30),
    };
    let rejection = core.server_rejection().expect("recoverable");
    assert_eq!(rejection.code, 401);
    assert_eq!(rejection.backoff, Some(30));
    assert!(CoreIqError::Timeout.is_timeout());
    assert!(CoreIqError::NotConnected.is_transport_unavailable());
}

/// `Internal(Box<dyn StdError + Send + Sync>)` is not a dead end: the inner
/// error is exposed as `source()` and stays downcastable (and an `anyhow::Error`
/// converted with `.into()` stays walkable via `sources()`).
#[test]
fn internal_anyhow_still_exposes_its_head() {
    let err = GroupError::Internal(Box::new(rejected(403)));
    let source = StdError::source(&err).expect("inner error is exposed");
    assert!(source.downcast_ref::<IqError>().is_some());
    assert_eq!(code_of(&err), Some(403));

    let via_anyhow =
        GroupError::Internal(anyhow::Error::new(rejected(403)).context("wrapped").into());
    assert_eq!(code_of(&via_anyhow), Some(403));
}

// ── Required sender-key distribution ────────────────────────────────────────

fn distribution_send_error(
    cause: wacore::send::RequiredDistributionCause,
    stale: Vec<String>,
) -> SendError {
    let failure = wacore::send::RequiredSenderKeyDistributionError::new_for_test(cause, stale);
    SendError::from(wacore::send::GroupStanzaError::RequiredDistribution(
        wacore::error::BoxedErrorSource::new(failure),
    ))
}

/// A group or status refusal reaches callers as its own variant, not the
/// catch-all, and the typed failure with its stale list survives the
/// conversion. The fixture comes from the `test-util` constructor, so this
/// classification is exercisable without a live send.
#[test]
fn required_distribution_is_its_own_send_error_variant() {
    use wacore::send::{RequiredDistributionCause, RequiredSenderKeyDistributionError};

    let error = distribution_send_error(
        RequiredDistributionCause::PrimaryIncomplete {
            encrypted: 1,
            required: 2,
        },
        vec!["5511000000099".to_string()],
    );
    let SendError::RequiredSenderKeyDistribution(failure) = &error else {
        panic!("the refusal is its own variant, got {error:?}");
    };
    assert_eq!(failure.stale_device_users(), ["5511000000099"]);
    assert!(matches!(
        failure.cause(),
        RequiredDistributionCause::PrimaryIncomplete {
            encrypted: 1,
            required: 2
        }
    ));
    assert_source_is::<RequiredSenderKeyDistributionError>(
        &error,
        "SendError::RequiredSenderKeyDistribution",
    );
    assert_eq!(error.to_string(), "required sender-key distribution failed");
    let failure: &RequiredSenderKeyDistributionError = StdError::source(&error)
        .expect("the typed failure is the immediate source")
        .downcast_ref()
        .expect("the immediate source is the typed failure");
    assert_eq!(
        failure.to_string(),
        "required sender-key distribution failed"
    );
    let immediate = StdError::source(failure).expect("the cause stays immediate in the chain");
    assert!(
        matches!(
            immediate.downcast_ref::<RequiredDistributionCause>(),
            Some(RequiredDistributionCause::PrimaryIncomplete {
                encrypted: 1,
                required: 2
            })
        ),
        "with no concrete primary failure, the cause itself is the immediate source"
    );
    assert!(
        !error.is_transport_unavailable(),
        "a recipient refusal is not a transport loss"
    );
}

/// The combination a real primary refusal carries. The counts stay on the
/// cause while the concrete primary failure rides in the source chain, so
/// both halves are reachable from the one conversion.
#[test]
fn required_distribution_carries_counts_and_a_concrete_primary_source() {
    use wacore::libsignal::protocol::SignalProtocolError;
    use wacore::send::{
        DeviceEncryptionError, RequiredDistributionCause, RequiredSenderKeyDistributionError,
    };

    let failure = RequiredSenderKeyDistributionError::new_for_test_with_primary_source(
        RequiredDistributionCause::PrimaryIncomplete {
            encrypted: 0,
            required: 1,
        },
        vec!["5511000000099".to_string()],
        DeviceEncryptionError::Encrypt {
            address: "5511000000099:0".to_string(),
            source: SignalProtocolError::InvalidArgument("fixture".to_string()),
        },
    );
    let error = SendError::from(wacore::send::GroupStanzaError::RequiredDistribution(
        wacore::error::BoxedErrorSource::new(failure),
    ));
    let SendError::RequiredSenderKeyDistribution(failure) = &error else {
        panic!("the refusal is its own variant, got {error:?}");
    };
    assert!(matches!(
        failure.cause(),
        RequiredDistributionCause::PrimaryIncomplete {
            encrypted: 0,
            required: 1
        }
    ));
    assert_eq!(failure.stale_device_users(), ["5511000000099"]);
    assert_eq!(error.to_string(), "required sender-key distribution failed");
    assert_eq!(
        failure.to_string(),
        "required sender-key distribution failed"
    );
    let required: &RequiredSenderKeyDistributionError = StdError::source(&error)
        .expect("the typed failure is the immediate source")
        .downcast_ref()
        .expect("the immediate source is the typed failure");
    let immediate = required
        .source()
        .expect("the concrete primary failure stays immediate");
    assert!(
        matches!(
            immediate.downcast_ref::<DeviceEncryptionError>(),
            Some(DeviceEncryptionError::Encrypt { address, .. })
                if address == "5511000000099:0"
        ),
        "with a concrete primary failure, it is the immediate source, got {immediate}"
    );
    let device_error = error
        .sources()
        .find_map(|source| source.downcast_ref::<DeviceEncryptionError>())
        .expect("the concrete primary failure is in the chain");
    assert!(
        matches!(
            device_error,
            DeviceEncryptionError::Encrypt { address, .. }
                if address == "5511000000099:0"
        ),
        "the preserved failure names the primary device, got {device_error}"
    );
    assert!(
        error
            .sources()
            .any(|source| source.is::<SignalProtocolError>()),
        "the Signal failure under it stays reachable"
    );
}

/// The concrete cause under the refusal classifies the way the caller needs.
/// A 406 pre-key rejection reads as a server rejection with its code. A
/// Signal failure reads as the typed crypto error and as no server code.
#[test]
fn required_distribution_keeps_406_and_crypto_causes_classified() {
    use wacore::client::context::SendContextError;
    use wacore::libsignal::protocol::SignalProtocolError;
    use wacore::request::ServerErrorCode;
    use wacore::send::{DeviceEncryptionError, RequiredDistributionCause};

    let refused = distribution_send_error(
        RequiredDistributionCause::Device(wacore::error::BoxedErrorSource::new(
            DeviceEncryptionError::Resolver(SendContextError::Server(ServerErrorCode {
                code: 406,
                text: "not-acceptable".to_string(),
                error_type: None,
                backoff: None,
            })),
        )),
        vec!["5511000000099".to_string()],
    );
    assert!(matches!(
        refused,
        SendError::RequiredSenderKeyDistribution(_)
    ));
    assert_eq!(
        refused.server_rejection().map(|rejection| rejection.code),
        Some(406),
        "the 406 is a recipient prekey rejection, classified as one"
    );
    assert_eq!(
        refused.http_status(),
        None,
        "an IQ rejection is not an HTTP status such as a sender rate limit"
    );

    let crypto = distribution_send_error(
        RequiredDistributionCause::Device(wacore::error::BoxedErrorSource::new(
            DeviceEncryptionError::Encrypt {
                address: "5511000000099:0".to_string(),
                source: SignalProtocolError::InvalidArgument("fixture".to_string()),
            },
        )),
        Vec::new(),
    );
    assert!(matches!(
        crypto,
        SendError::RequiredSenderKeyDistribution(_)
    ));
    assert_eq!(crypto.server_rejection(), None);
    assert!(
        crypto
            .sources()
            .any(|source| source.is::<SignalProtocolError>()),
        "the crypto failure stays typed in the chain"
    );
    assert!(
        crypto
            .sources()
            .any(|source| source.is::<DeviceEncryptionError>()),
        "the device failure stays typed in the chain"
    );
}

/// The batch session-setup path keeps its cause and its server code through
/// the same conversion.
#[test]
fn required_distribution_keeps_the_session_setup_cause() {
    use wacore::client::context::SendContextError;
    use wacore::request::ServerErrorCode;
    use wacore::send::{RequiredDistributionCause, SessionSetupError};

    let error = distribution_send_error(
        RequiredDistributionCause::SessionSetup(wacore::error::BoxedErrorSource::new(
            SessionSetupError::Resolver(SendContextError::Server(ServerErrorCode {
                code: 503,
                text: "service-unavailable".to_string(),
                error_type: None,
                backoff: None,
            })),
        )),
        Vec::new(),
    );
    assert!(matches!(error, SendError::RequiredSenderKeyDistribution(_)));
    assert!(matches!(
        error
            .sources()
            .find_map(|source| source.downcast_ref::<RequiredDistributionCause>()),
        Some(RequiredDistributionCause::SessionSetup(_))
    ));
    assert_eq!(
        error.server_rejection().map(|rejection| rejection.code),
        Some(503)
    );
}

/// Only the distribution refusal leaves the catch-all. A DM with no
/// reachable device and a transport loss keep the variants and answers they
/// had before.
#[test]
fn dm_and_transport_conversions_keep_their_variants() {
    let dm = SendError::from(wacore::send::DmStanzaError::NoRecipient(
        wacore::send::NoRecipientDeviceError::Unresolved,
    ));
    assert!(matches!(dm, SendError::NoRecipientDevice(_)));
    assert_eq!(dm.server_rejection(), None);
    assert!(!dm.is_transport_unavailable());

    let transport = SendError::from(ClientError::NotConnected);
    assert!(matches!(
        transport,
        SendError::Client(ClientError::NotConnected)
    ));
    assert!(transport.is_transport_unavailable());

    let other = SendError::from(wacore::send::GroupStanzaError::GroupEncrypt(
        wacore::error::BoxedErrorSource::new(
            wacore::libsignal::protocol::SignalProtocolError::InvalidArgument(
                "fixture".to_string(),
            ),
        ),
    ));
    assert!(
        matches!(other, SendError::GroupStanza(_)),
        "non-distribution group failures stay typed as group stanza failures"
    );
}

/// The distribution variant carries the existing boxed source, one pointer,
/// so it fits under the payload the pre-existing variants already set. The
/// bound is the measured size on a 64-bit target.
#[cfg(target_pointer_width = "64")]
#[test]
fn send_error_layout_stays_bounded() {
    assert_eq!(
        size_of::<wacore::error::BoxedErrorSource<wacore::send::RequiredSenderKeyDistributionError>>(
        ),
        size_of::<usize>()
    );
    let size = size_of::<SendError>();
    assert!(size <= 80, "SendError is {size} bytes");
}

// ── Categories are recovered, never invented ────────────────────────────────

/// A MEX extension `code` is a GraphQL extension code, a different space from
/// the IQ `code` attribute. Reporting it as a server rejection would make the
/// number mean two things.
#[test]
fn mex_graphql_error_is_not_reported_as_a_server_rejection() {
    use whatsapp_rust::wacore::iq::{
        mex::{MexDoc, MexFatalError, MexQuerySpec},
        spec::IqSpec,
    };
    let spec = MexQuerySpec::new(
        MexDoc {
            name: "ConsumerQuery",
            id: "123456789",
        },
        &(),
    )
    .unwrap();
    let node = NodeBuilder::new("iq")
        .children([NodeBuilder::new("result")
            .bytes(br#"{"errors":[{"message":"denied","extensions":{"error_code":403}}]}"#.to_vec())
            .build()])
        .build();
    let parse = spec.parse_response(&node.as_node_ref()).unwrap_err();
    assert!(matches!(&parse, wacore::iq::mex::MexQueryError::Fatal(fatal) if fatal.code == 403));
    let err = GroupError::Mex(MexError::GraphQl {
        code: 403,
        message: "denied".to_string(),
        source: Box::new(IqError::ParseError(Box::new(parse))),
    });
    assert_eq!(err.server_rejection(), None);
    // It is still recoverable by type, just not under a category it does not
    // belong to.
    let source = StdError::source(&err).expect("source preserved");
    assert!(matches!(
        source.downcast_ref::<MexError>(),
        Some(MexError::GraphQl { code: 403, .. })
    ));
    let iq = source.source().unwrap().downcast_ref::<IqError>().unwrap();
    let fatal = iq
        .sources()
        .find_map(|cause| cause.downcast_ref::<MexFatalError>())
        .unwrap();
    assert_eq!(fatal.query, "ConsumerQuery");
    assert_eq!(fatal.message, "denied");
    // A real IQ refusal inside MEX remains a server rejection.
    assert_eq!(
        code_of(&GroupError::Mex(MexError::Request(rejected(403)))),
        Some(403)
    );
}

/// An IQ `code` and an HTTP status are different layers. A stanza the chat
/// server refused is not an HTTP exchange, and answering `http_status()` for it
/// would tell a caller a number while hiding which thing to retry.
#[test]
fn an_iq_rejection_is_not_reported_as_an_http_status() {
    let err = GroupError::Iq(rejected(403));
    assert_eq!(code_of(&err), Some(403), "still an IQ rejection");
    assert_eq!(err.http_status(), None);
}

/// And the converse: a CDN refusing a byte range is not the chat server
/// refusing a stanza, so it must not surface under `server_rejection`.
#[test]
fn an_http_status_is_not_reported_as_a_server_rejection() {
    let refused = HttpStatusError { status: 403 };
    assert_eq!(refused.http_status(), Some(403));
    assert_eq!(refused.server_rejection(), None);
}

/// Errors that carry none of the modelled facts answer `None`/`false` rather
/// than being forced into some bucket.
#[test]
fn errors_without_a_modelled_category_report_nothing() {
    let err = GroupError::InvalidRequest("empty invite code".to_string());
    assert_eq!(err.server_rejection(), None);
    assert_eq!(err.http_status(), None);
    assert!(!err.is_timeout());
    assert!(!err.is_transport_unavailable());
    assert!(err.store_failure().is_none());

    let conflict = GroupError::DescriptionConflict;
    assert_eq!(conflict.server_rejection(), None);
    assert!(!conflict.is_transport_unavailable());
}

// ── Chain access for facts the trait does not model ─────────────────────────

#[test]
fn sources_walks_the_whole_chain_nearest_first() {
    let err = CommunityError::Group(GroupError::Iq(rejected(403)));
    let chain: Vec<&(dyn StdError + 'static)> = err.sources().collect();
    assert_eq!(chain.len(), 3, "community -> group -> iq");
    assert!(chain[0].downcast_ref::<CommunityError>().is_some());
    assert!(chain[1].downcast_ref::<GroupError>().is_some());
    assert!(chain[2].downcast_ref::<IqError>().is_some());
}
