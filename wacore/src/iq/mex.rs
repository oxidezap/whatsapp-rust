//! MEX (Meta Exchange) GraphQL IQ specification.
//!
//! MEX is WhatsApp's GraphQL API for querying user data, contact information,
//! and other Meta-related services.
//!
//! Wire format:
//! ```xml
//! <!-- Request -->
//! <iq xmlns="w:mex" type="get" to="s.whatsapp.net" id="...">
//!   <query query_id="29829202653362039">{"variables":{...}}</query>
//! </iq>
//!
//! <!-- Response -->
//! <iq from="s.whatsapp.net" id="..." type="result">
//!   <result>{"data":{...},"errors":[...]}</result>
//! </iq>
//! ```
//!
//! Generated shapes and their construction policy live in
//! [`crate::iq::mex_operations`]. `VARIABLE_KEYS` lists declarations, not
//! requiredness; execution does not validate key presence.

use crate::iq::spec::IqSpec;
use crate::request::InfoQuery;
use log::warn;
use serde::de::{IgnoredAny, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use std::time::Duration;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Server};
use wacore_binary::{NodeContent, NodeContentRef, NodeRef};

/// MEX persisted-query descriptor. Pairing `name` with `id` lets diagnostics
/// surface a stable identifier when the numeric `id` rotates between WA Web
/// bundle releases. Built from a [`crate::iq::mex_operations`] module's
/// `NAME`/`DOC_ID` consts.
#[derive(Debug, Clone, Copy)]
pub struct MexDoc {
    pub name: &'static str,
    pub id: &'static str,
}

/// MEX GraphQL error extensions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MexErrorExtensions {
    pub error_code: Option<i32>,
    pub is_summary: Option<bool>,
    pub is_retryable: Option<bool>,
    pub severity: Option<String>,
}

/// MEX GraphQL error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MexGraphQLError {
    pub message: String,
    pub extensions: Option<MexErrorExtensions>,
}

impl MexGraphQLError {
    #[inline]
    pub fn error_code(&self) -> Option<i32> {
        self.extensions.as_ref()?.error_code
    }

    #[inline]
    pub fn is_summary(&self) -> bool {
        self.extensions
            .as_ref()
            .is_some_and(|ext| ext.is_summary == Some(true))
    }

    #[inline]
    pub fn has_error_code(&self) -> bool {
        self.error_code().is_some()
    }
}

/// Code reported for a fatal MEX error whose payload carried none.
const DEFAULT_MEX_ERROR_CODE: i32 = 500;

/// A GraphQL error the server marked fatal, raised as a typed error so the
/// code survives the trip: the IQ layer wraps this in `IqError::ParseError`,
/// which keeps the source, and a caller that cares about a particular code
/// (a MEX 404 is how the server says "nothing here") downcasts to it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("MEX fatal error (query={query}, code={code}): {message}")]
pub struct MexFatalError {
    pub query: &'static str,
    pub code: i32,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MexQueryError {
    #[error("Missing <result> node in MEX response")]
    MissingResult,
    #[error("MEX result node content is not binary or string")]
    InvalidContent,
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Fatal(#[from] MexFatalError),
}

/// MEX GraphQL response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MexResponse {
    pub data: Option<Value>,
    pub errors: Option<Vec<MexGraphQLError>>,
}

impl MexResponse {
    #[inline]
    pub fn has_data(&self) -> bool {
        self.data.is_some()
    }

    #[inline]
    pub fn has_errors(&self) -> bool {
        self.errors.as_ref().is_some_and(|e| !e.is_empty())
    }

    /// Find a fatal error, matching WhatsApp Web's `parseFatalExtensionError`:
    /// 1. Error with `is_summary == true`
    /// 2. OR any error with an `error_code`
    /// 3. OR the first error (assigned code 500)
    pub fn fatal_error(&self) -> Option<&MexGraphQLError> {
        let errors = self.errors.as_ref()?;
        selected_fatal_index(
            errors,
            MexGraphQLError::is_summary,
            MexGraphQLError::has_error_code,
        )
        .map(|index| &errors[index])
    }
}

/// The one fatal selection rule both MEX parsers share, matching WhatsApp
/// Web's `parseFatalExtensionError`: summary first, then the first error
/// with a code, then the first error.
fn selected_fatal_index<T>(
    errors: &[T],
    is_summary: impl Fn(&T) -> bool,
    has_error_code: impl Fn(&T) -> bool,
) -> Option<usize> {
    if errors.is_empty() {
        return None;
    }
    errors
        .iter()
        .position(is_summary)
        .or_else(|| errors.iter().position(has_error_code))
        .or(Some(0))
}

/// Opt-in detailed form of [`MexQueryError`] for callers that need the
/// selected fatal error's retry hints. The original query error stays the
/// source, so its display and every typed downcast below it are unchanged,
/// and the plain [`MexQuerySpec`] keeps returning it directly. The hints
/// are `None` outside a fatal error, and on a fatal error they come only
/// from the error the selection rule picked.
#[derive(Debug, thiserror::Error)]
#[error("{inner}")]
#[non_exhaustive]
pub struct MexDetailedQueryError {
    #[source]
    inner: MexQueryError,
    backoff: Option<Duration>,
    retryable: Option<bool>,
}

impl MexDetailedQueryError {
    /// The original query error this wrapper carries.
    #[inline]
    pub fn query_error(&self) -> &MexQueryError {
        &self.inner
    }

    /// Server-directed retry delay from the selected fatal error, through
    /// a checked conversion. `None` when the server sent no usable
    /// `backoff_sec`.
    #[inline]
    pub fn backoff(&self) -> Option<Duration> {
        self.backoff
    }

    /// The server's `is_retryable` flag for the selected fatal error as
    /// sent. `None` when absent, distinct from an explicit `Some(false)`.
    #[inline]
    pub fn retryable(&self) -> Option<bool> {
        self.retryable
    }
}

fn detailed_query_error(inner: MexQueryError) -> MexDetailedQueryError {
    MexDetailedQueryError {
        inner,
        backoff: None,
        retryable: None,
    }
}

/// Checked conversion of the selected error's borrowed delay token.
/// Integer seconds stay exact at any magnitude a `Duration` can hold.
/// Floating point goes through `Duration::try_from_secs_f64`, with zero
/// filtered out. Anything else, including a number outside the float
/// range, carries no delay instead of failing the fatal error.
fn duration_from_raw_backoff(raw: Option<&RawValue>) -> Option<Duration> {
    let raw = raw?.get();
    if !raw.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    if let Ok(secs) = serde_json::from_str::<u64>(raw) {
        return (secs != 0).then(|| Duration::from_secs(secs));
    }
    serde_json::from_str::<f64>(raw)
        .ok()
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .filter(|duration| !duration.is_zero())
}

/// Wire decode shared by the plain and detailed MEX parsers. The public
/// response types keep their exact layouts, so the extra extension field
/// rides only here, where the detailed adapter can still see the hints
/// from the same single decode.
#[derive(Deserialize)]
struct RawMexResponse<'a> {
    data: Option<Value>,
    #[serde(bound(deserialize = "'a: 'de, 'de: 'a"))]
    errors: Option<Vec<RawMexGraphQLError<'a>>>,
}

#[derive(Deserialize)]
struct RawMexGraphQLError<'a> {
    message: String,
    #[serde(bound(deserialize = "'a: 'de, 'de: 'a"))]
    extensions: Option<RawMexErrorExtensions<'a>>,
}

struct RawMexErrorExtensions<'a> {
    error_code: Option<i32>,
    is_summary: Option<bool>,
    is_retryable: Option<bool>,
    backoff_sec: Option<&'a RawValue>,
}

/// Extensions decode by hand for one reason. The directed delay is
/// borrowed as a raw token, so an unusable number near the float range
/// limit cannot fail the whole response the way a typed number read
/// would, and a repeated delay key keeps the last value instead of
/// failing. Every other field keeps the derived behavior, strict types
/// and duplicate rejection included.
impl<'de> Deserialize<'de> for RawMexErrorExtensions<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            ErrorCode,
            IsSummary,
            IsRetryable,
            Severity,
            BackoffSec,
            #[serde(other)]
            Unknown,
        }

        struct ExtensionsVisitor;

        impl<'de> Visitor<'de> for ExtensionsVisitor {
            type Value = RawMexErrorExtensions<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map of MEX error extensions")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut error_code: Option<i32> = None;
                let mut is_summary: Option<bool> = None;
                let mut is_retryable: Option<bool> = None;
                let mut backoff_sec: Option<&'de RawValue> = None;
                let mut seen_error_code = false;
                let mut seen_is_summary = false;
                let mut seen_is_retryable = false;
                let mut seen_severity = false;
                while let Some(field) = map.next_key::<Field>()? {
                    match field {
                        Field::ErrorCode => {
                            if seen_error_code {
                                return Err(serde::de::Error::duplicate_field("error_code"));
                            }
                            seen_error_code = true;
                            error_code = map.next_value()?;
                        }
                        Field::IsSummary => {
                            if seen_is_summary {
                                return Err(serde::de::Error::duplicate_field("is_summary"));
                            }
                            seen_is_summary = true;
                            is_summary = map.next_value()?;
                        }
                        Field::IsRetryable => {
                            if seen_is_retryable {
                                return Err(serde::de::Error::duplicate_field("is_retryable"));
                            }
                            seen_is_retryable = true;
                            is_retryable = map.next_value()?;
                        }
                        Field::Severity => {
                            if seen_severity {
                                return Err(serde::de::Error::duplicate_field("severity"));
                            }
                            seen_severity = true;
                            // Validated for strictness, then dropped. No
                            // raw path reads it.
                            let _ = map.next_value::<Option<String>>()?;
                        }
                        Field::BackoffSec => {
                            backoff_sec = map.next_value()?;
                        }
                        Field::Unknown => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(RawMexErrorExtensions {
                    error_code,
                    is_summary,
                    is_retryable,
                    backoff_sec,
                })
            }
        }

        deserializer.deserialize_map(ExtensionsVisitor)
    }
}

fn parse_mex_response_detailed(
    doc: MexDoc,
    response: &NodeRef<'_>,
) -> Result<MexResponse, MexDetailedQueryError> {
    let result_node = response
        .get_optional_child("result")
        .ok_or_else(|| detailed_query_error(MexQueryError::MissingResult))?;

    // Handle both binary and string content from the server.
    let raw: RawMexResponse<'_> = match result_node.content.as_ref() {
        Some(NodeContentRef::Bytes(bytes)) => serde_json::from_slice(bytes)
            .map_err(|e| detailed_query_error(MexQueryError::Json(e)))?,
        Some(NodeContentRef::String(s)) => {
            serde_json::from_str(s).map_err(|e| detailed_query_error(MexQueryError::Json(e)))?
        }
        _ => {
            return Err(detailed_query_error(MexQueryError::InvalidContent));
        }
    };

    let fatal_index = raw.errors.as_ref().and_then(|errors| {
        selected_fatal_index(
            errors,
            |error| {
                error
                    .extensions
                    .as_ref()
                    .is_some_and(|ext| ext.is_summary == Some(true))
            },
            |error| {
                error
                    .extensions
                    .as_ref()
                    .is_some_and(|ext| ext.error_code.is_some())
            },
        )
    });
    match (raw.errors, fatal_index) {
        (Some(errors), Some(index)) => {
            let Some(fatal) = errors.into_iter().nth(index) else {
                return Err(detailed_query_error(MexQueryError::InvalidContent));
            };
            if looks_like_stale_persisted_query(&fatal.message) {
                warn!(
                    target: "Mex",
                    "MEX query '{}' (doc_id={}) looks like a stale persisted-query id: {}. \
                     Refresh wacore::iq::mex_operations from the latest WA Web bundle.",
                    doc.name, doc.id, fatal.message
                );
            }
            let code = fatal
                .extensions
                .as_ref()
                .and_then(|ext| ext.error_code)
                .unwrap_or(DEFAULT_MEX_ERROR_CODE);
            let backoff = duration_from_raw_backoff(
                fatal.extensions.as_ref().and_then(|ext| ext.backoff_sec),
            );
            let retryable = fatal.extensions.as_ref().and_then(|ext| ext.is_retryable);
            Err(MexDetailedQueryError {
                inner: MexFatalError {
                    query: doc.name,
                    code,
                    message: fatal.message,
                }
                .into(),
                backoff,
                retryable,
            })
        }
        // A nonempty error list always takes the fatal branch above, so a
        // response reaching here has no errors or an empty list.
        (errors, _) => Ok(MexResponse {
            data: raw.data,
            errors: errors.map(|_| Vec::new()),
        }),
    }
}

#[derive(Serialize)]
struct MexPayload<'a, V> {
    variables: &'a V,
}

/// MEX GraphQL query IQ specification. The variables are serialized once at
/// construction straight into the wire payload — no intermediate
/// `serde_json::Value` tree — so a caller-side serialization error surfaces here
/// rather than as a malformed (empty) request later in `build_iq`.
#[derive(Debug, Clone)]
pub struct MexQuerySpec {
    pub doc: MexDoc,
    payload: Vec<u8>,
}

impl MexQuerySpec {
    pub fn new<V: Serialize>(doc: MexDoc, variables: &V) -> Result<Self, serde_json::Error> {
        let payload = serde_json::to_vec(&MexPayload { variables })?;
        Ok(Self { doc, payload })
    }
}

/// Heuristic match on substrings Relay/Mex use when a persisted-query id is
/// unknown to the server. Permissive on purpose: a false positive only adds
/// an extra hint to the warn line.
fn looks_like_stale_persisted_query(message: &str) -> bool {
    let msg = message.as_bytes();
    contains_ascii_ci(msg, b"doc_id")
        || contains_ascii_ci(msg, b"persistedquery")
        || contains_ascii_ci(msg, b"persisted query")
        || contains_ascii_ci(msg, b"document not found")
        || contains_ascii_ci(msg, b"unknown query")
}

/// Case-insensitive ASCII substring search. Avoids the `String` allocation
/// `str::to_lowercase` would do on every MEX failure.
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.iter().zip(needle).all(|(h, n)| h.eq_ignore_ascii_case(n)))
}

impl IqSpec for MexQuerySpec {
    type Response = MexResponse;
    type Error = MexQueryError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let query_node = NodeBuilder::new("query")
            .attr("query_id", self.doc.id)
            .bytes(self.payload.clone())
            .build();

        InfoQuery::get(
            "w:mex",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![query_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // The plain spec unwraps the detailed parse back to the original
        // query error, so its return type and layouts stay exactly as they
        // were. Only the detailed adapter exposes the retry hints.
        parse_mex_response_detailed(self.doc, response).map_err(|error| error.inner)
    }
}

/// Opt-in adapter over [`MexQuerySpec`] for client execute callers that
/// need the selected fatal error's retry hints. It sends the
/// same IQ and returns the same success response as the plain spec, and
/// parses through the same shared parser. The plain spec remains the
/// contract for direct callers.
#[derive(Debug, Clone)]
pub struct MexDetailedQuerySpec {
    inner: MexQuerySpec,
}

impl MexDetailedQuerySpec {
    pub fn new(spec: MexQuerySpec) -> Self {
        Self { inner: spec }
    }

    pub fn into_inner(self) -> MexQuerySpec {
        self.inner
    }

    pub fn doc(&self) -> MexDoc {
        self.inner.doc
    }
}

impl IqSpec for MexDetailedQuerySpec {
    type Response = MexResponse;
    type Error = MexDetailedQueryError;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.inner.build_iq()
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        parse_mex_response_detailed(self.inner.doc, response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_DOC: MexDoc = MexDoc {
        name: "WAWebMexTestQuery",
        id: "29829202653362039",
    };

    #[test]
    fn test_mex_query_spec_build_iq() {
        let spec = MexQuerySpec::new(
            TEST_DOC,
            &json!({
                "input": {"query_input": [{"jid": "1234@s.whatsapp.net"}]},
                "include_username": true
            }),
        )
        .expect("serialize test variables");
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "w:mex");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);
        assert!(iq.content.is_some());

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "query");
            assert!(
                nodes[0]
                    .attrs
                    .get("query_id")
                    .is_some_and(|s| s == TEST_DOC.id)
            );
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_mex_response_deserialization() {
        let json_str = r#"{
            "data": {
                "xwa2_fetch_wa_users": [
                    {"jid": "1234567890@s.whatsapp.net", "country_code": "1"}
                ]
            }
        }"#;

        let response: MexResponse = serde_json::from_str(json_str).unwrap();
        assert!(response.has_data());
        assert!(!response.has_errors());
        assert!(response.fatal_error().is_none());
    }

    #[test]
    fn test_mex_response_with_fatal_error() {
        let json_str = r#"{
            "data": null,
            "errors": [
                {
                    "message": "Fatal server error",
                    "extensions": {
                        "error_code": 500,
                        "is_summary": true,
                        "severity": "CRITICAL"
                    }
                }
            ]
        }"#;

        let response: MexResponse = serde_json::from_str(json_str).unwrap();
        assert!(!response.has_data());
        assert!(response.has_errors());

        let fatal = response.fatal_error();
        assert!(fatal.is_some());

        let fatal = fatal.unwrap();
        assert_eq!(fatal.message, "Fatal server error");
        assert_eq!(fatal.error_code(), Some(500));
        assert!(fatal.is_summary());
    }

    #[test]
    fn test_mex_graphql_error_methods() {
        let error = MexGraphQLError {
            message: "Test error".to_string(),
            extensions: Some(MexErrorExtensions {
                error_code: Some(404),
                is_summary: Some(false),
                is_retryable: Some(true),
                severity: Some("WARNING".to_string()),
            }),
        };

        assert_eq!(error.error_code(), Some(404));
        assert!(!error.is_summary());
    }

    #[test]
    fn test_stale_persisted_query_heuristic() {
        assert!(looks_like_stale_persisted_query(
            "PersistedQuery `doc_id` 1234 not found"
        ));
        assert!(looks_like_stale_persisted_query(
            "Persisted query not registered"
        ));
        assert!(looks_like_stale_persisted_query("PersistedQueryNotFound"));
        assert!(looks_like_stale_persisted_query(
            "Document not found for id"
        ));
        assert!(looks_like_stale_persisted_query("Unknown query identifier"));
        assert!(!looks_like_stale_persisted_query("Group does not exist"));
    }

    /// The whole point of the typed error: a fatal GraphQL code has to survive
    /// `parse_response`, because the IQ layer erases everything else about it
    /// and a caller reads a MEX 404 as "nothing here" rather than as a failure.
    #[test]
    fn a_fatal_graphql_code_survives_parse_response() {
        let spec = MexQuerySpec::new(TEST_DOC, &json!({})).expect("serialize test variables");
        let payload = json!({
            "data": null,
            "errors": [{
                "message": "no username",
                "extensions": {"error_code": 404, "is_retryable": false, "severity": "CRITICAL"}
            }]
        })
        .to_string();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("result")
                .bytes(payload.into_bytes())
                .build()])
            .build();

        let error = spec
            .parse_response(&response.as_node_ref())
            .expect_err("a fatal error must fail the parse");
        let MexQueryError::Fatal(fatal) = error else {
            panic!("the fatal error keeps its type")
        };
        assert_eq!(fatal.code, 404);
        assert_eq!(fatal.query, TEST_DOC.name);
    }

    fn detailed_error_from_errors(errors: Value) -> MexDetailedQueryError {
        let spec = MexDetailedQuerySpec::new(
            MexQuerySpec::new(TEST_DOC, &json!({})).expect("serialize test variables"),
        );
        let payload = json!({"data": null, "errors": errors}).to_string();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("result")
                .bytes(payload.into_bytes())
                .build()])
            .build();
        spec.parse_response(&response.as_node_ref())
            .expect_err("a fatal error must fail the parse")
    }

    fn detailed_fatal_code(error: &MexDetailedQueryError) -> i32 {
        let MexQueryError::Fatal(fatal) = error.query_error() else {
            panic!("the detailed error wraps the original fatal variant")
        };
        fatal.code
    }

    /// Web passes `is_retryable` through untouched and converts only a
    /// finite positive `backoff_sec` to a delay. The checked conversion here
    /// keeps sub-millisecond and fractional delays exact instead of
    /// shortening them to whole milliseconds.
    #[test]
    fn detailed_hints_follow_checked_conversion() {
        use std::time::Duration;

        let cases: [(Value, Option<Duration>, Option<bool>); 4] = [
            (
                json!({"error_code": 429, "backoff_sec": 30, "is_retryable": true}),
                Some(Duration::from_secs(30)),
                Some(true),
            ),
            (
                json!({"error_code": 429, "backoff_sec": 1.0009, "is_retryable": false}),
                Some(Duration::from_micros(1_000_900)),
                Some(false),
            ),
            (
                json!({"error_code": 429, "backoff_sec": 0.0001}),
                Some(Duration::from_micros(100)),
                None,
            ),
            (
                json!({"error_code": 429, "backoff_sec": 9_999_999_999_i64}),
                Some(Duration::from_secs(9_999_999_999)),
                None,
            ),
        ];
        for (extensions, backoff, retryable) in cases {
            let error = detailed_error_from_errors(json!([{
                "message": "slow down",
                "extensions": extensions
            }]));
            assert_eq!(detailed_fatal_code(&error), 429);
            assert_eq!(error.backoff(), backoff, "extensions={extensions}");
            assert_eq!(error.retryable(), retryable, "extensions={extensions}");
        }

        // Absent, zero and negative delays carry no delay. Explicit false
        // stays distinct from absent for the retryable flag.
        for (extensions, retryable) in [
            (json!({"error_code": 500}), None),
            (json!({"error_code": 500, "backoff_sec": 0}), None),
            (json!({"error_code": 500, "backoff_sec": -5}), None),
            (
                json!({"error_code": 500, "backoff_sec": 0, "is_retryable": false}),
                Some(false),
            ),
        ] {
            let error = detailed_error_from_errors(json!([{
                "message": "broken",
                "extensions": extensions
            }]));
            assert_eq!(error.backoff(), None, "extensions={extensions}");
            assert_eq!(error.retryable(), retryable, "extensions={extensions}");
        }

        // A delay the duration cannot represent is dropped, never wrapped,
        // and the fatal code still survives.
        let error = detailed_error_from_errors(json!([{
            "message": "slow down",
            "extensions": {"error_code": 429, "backoff_sec": 1e30, "is_retryable": false}
        }]));
        assert_eq!(detailed_fatal_code(&error), 429);
        assert_eq!(error.backoff(), None);
        assert_eq!(error.retryable(), Some(false));

        // Malformed directed delays are ignored instead of failing the
        // whole response, matching Web's finite-number guard.
        for backoff_sec in [
            json!("30"),
            json!(true),
            json!(null),
            json!({"sec": 30}),
            json!([30]),
        ] {
            let error = detailed_error_from_errors(json!([{
                "message": "slow down",
                "extensions": {"error_code": 429, "backoff_sec": backoff_sec}
            }]));
            assert_eq!(detailed_fatal_code(&error), 429);
            assert_eq!(error.backoff(), None, "backoff_sec={backoff_sec}");
        }
    }

    #[test]
    fn detailed_hints_come_from_the_selected_error_only() {
        use std::time::Duration;

        let error = detailed_error_from_errors(json!([
            {
                "message": "other",
                "extensions": {"error_code": 403, "backoff_sec": 99, "is_retryable": true}
            },
            {
                "message": "summary",
                "extensions": {"error_code": 429, "is_summary": true, "backoff_sec": 7, "is_retryable": false}
            }
        ]));
        assert_eq!(detailed_fatal_code(&error), 429);
        assert_eq!(error.backoff(), Some(Duration::from_secs(7)));
        assert_eq!(error.retryable(), Some(false));

        let error = detailed_error_from_errors(json!([
            {
                "message": "first plain",
                "extensions": {"backoff_sec": 4, "is_retryable": true}
            },
            {
                "message": "second plain",
                "extensions": {"backoff_sec": 8, "is_retryable": false}
            }
        ]));
        assert_eq!(detailed_fatal_code(&error), 500);
        assert_eq!(error.backoff(), Some(Duration::from_secs(4)));
        assert_eq!(error.retryable(), Some(true));
    }

    fn detailed_error_from_literal(payload: &str) -> MexDetailedQueryError {
        let spec = MexDetailedQuerySpec::new(
            MexQuerySpec::new(TEST_DOC, &json!({})).expect("serialize test variables"),
        );
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("result")
                .bytes(payload.as_bytes().to_vec())
                .build()])
            .build();
        spec.parse_response(&response.as_node_ref())
            .expect_err("a fatal error must fail the parse")
    }

    fn plain_error_from_literal(payload: &str) -> MexQueryError {
        let spec = MexQuerySpec::new(TEST_DOC, &json!({})).expect("serialize test variables");
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("result")
                .bytes(payload.as_bytes().to_vec())
                .build()])
            .build();
        spec.parse_response(&response.as_node_ref())
            .expect_err("a fatal error must fail the parse")
    }

    /// Literal bytes, not a built value tree. A directed delay the number
    /// parser cannot represent must not turn an otherwise valid fatal into
    /// a plain JSON failure on either spec. The plain spec used to ignore
    /// this field outright, so its fatal survived.
    #[test]
    fn huge_unusable_delay_keeps_the_fatal_code_on_both_specs() {
        let payload = r#"{"data":null,"errors":[{"message":"slow down","extensions":{"error_code":429,"is_retryable":false,"backoff_sec":1e999}}]}"#;
        let detailed = detailed_error_from_literal(payload);
        assert_eq!(detailed_fatal_code(&detailed), 429);
        assert_eq!(detailed.backoff(), None);
        assert_eq!(detailed.retryable(), Some(false));

        let plain = plain_error_from_literal(payload);
        let MexQueryError::Fatal(fatal) = plain else {
            panic!("the plain spec keeps its fatal on an unusable delay")
        };
        assert_eq!(fatal.code, 429);
        assert_eq!(fatal.message, "slow down");
    }

    #[test]
    fn huge_delay_on_unselected_sibling_keeps_selected_hints() {
        use std::time::Duration;

        let payload = r#"{"data":null,"errors":[{"message":"other","extensions":{"error_code":403,"backoff_sec":1e999}},{"message":"summary","extensions":{"error_code":429,"is_summary":true,"backoff_sec":7,"is_retryable":false}}]}"#;
        let detailed = detailed_error_from_literal(payload);
        assert_eq!(detailed_fatal_code(&detailed), 429);
        assert_eq!(detailed.backoff(), Some(Duration::from_secs(7)));
        assert_eq!(detailed.retryable(), Some(false));
    }

    /// A duplicated delay key was an ignored unknown field for the plain
    /// spec, so it cannot fail the decode now. The last value wins, as in
    /// Web's JSON parse.
    #[test]
    fn duplicate_backoff_sec_keeps_the_fatal_and_last_delay_wins() {
        use std::time::Duration;

        let payload = r#"{"data":null,"errors":[{"message":"slow down","extensions":{"error_code":429,"backoff_sec":1,"backoff_sec":30,"is_retryable":true}}]}"#;
        let detailed = detailed_error_from_literal(payload);
        assert_eq!(detailed_fatal_code(&detailed), 429);
        assert_eq!(detailed.backoff(), Some(Duration::from_secs(30)));
        assert_eq!(detailed.retryable(), Some(true));
        assert!(matches!(
            plain_error_from_literal(payload),
            MexQueryError::Fatal(fatal) if fatal.code == 429
        ));
    }

    /// Only the delay key is lenient about repeats. The original fields
    /// keep the derived strictness, including when the first value is
    /// null, while a single null in each field still decodes.
    #[test]
    fn original_extension_fields_keep_strict_duplicate_and_null_rules() {
        for payload in [
            r#"{"data":null,"errors":[{"message":"x","extensions":{"error_code":429,"is_retryable":false,"is_retryable":true}}]}"#,
            r#"{"data":null,"errors":[{"message":"x","extensions":{"error_code":null,"error_code":429}}]}"#,
            r#"{"data":null,"errors":[{"message":"x","extensions":{"error_code":429,"severity":null,"severity":"WARNING"}}]}"#,
            r#"{"data":null,"errors":[{"message":"x","extensions":{"error_code":429,"is_retryable":"false"}}]}"#,
        ] {
            assert!(
                matches!(plain_error_from_literal(payload), MexQueryError::Json(_)),
                "payload={payload}"
            );
            assert!(
                matches!(
                    detailed_error_from_literal(payload).query_error(),
                    MexQueryError::Json(_)
                ),
                "payload={payload}"
            );
        }

        let payload = r#"{"data":null,"errors":[{"message":"x","extensions":{"error_code":null,"is_summary":null,"is_retryable":null,"severity":null,"backoff_sec":null}}]}"#;
        let detailed = detailed_error_from_literal(payload);
        assert_eq!(detailed_fatal_code(&detailed), 500);
        assert_eq!(detailed.backoff(), None);
        assert_eq!(detailed.retryable(), None);
        assert!(matches!(
            plain_error_from_literal(payload),
            MexQueryError::Fatal(fatal) if fatal.code == 500
        ));
    }

    #[test]
    fn integer_delays_keep_exact_seconds() {
        use std::time::Duration;

        for (literal, expected) in [
            ("9007199254740993", 9_007_199_254_740_993_u64),
            ("18446744073709551615", u64::MAX),
        ] {
            let payload = format!(
                r#"{{"data":null,"errors":[{{"message":"slow down","extensions":{{"error_code":429,"backoff_sec":{literal}}}}}]}}"#
            );
            let detailed = detailed_error_from_literal(&payload);
            assert_eq!(detailed_fatal_code(&detailed), 429);
            assert_eq!(
                detailed.backoff(),
                Some(Duration::from_secs(expected)),
                "backoff_sec={literal}"
            );
        }
    }

    /// The detailed wrapper keeps the original fatal as its source and
    /// renders the same message, and the plain spec still returns the
    /// original error with its original literal shape.
    #[test]
    fn detailed_wrapper_keeps_the_original_fatal_and_display() {
        use std::error::Error as _;

        let errors = json!([{
            "message": "denied",
            "extensions": {"error_code": 403}
        }]);
        let expected = MexFatalError {
            query: TEST_DOC.name,
            code: 403,
            message: "denied".to_string(),
        };

        let detailed = detailed_error_from_errors(errors.clone());
        assert_eq!(detailed.backoff(), None);
        assert_eq!(detailed.retryable(), None);
        assert_eq!(detailed.to_string(), detailed.query_error().to_string());
        let source = detailed.source().expect("original error is the source");
        let MexQueryError::Fatal(fatal) = source.downcast_ref::<MexQueryError>().unwrap() else {
            panic!("source is the original fatal variant")
        };
        assert_eq!(fatal.query, expected.query);
        assert_eq!(fatal.code, expected.code);
        assert_eq!(fatal.message, expected.message);

        let plain_spec = MexQuerySpec::new(TEST_DOC, &json!({})).expect("serialize test variables");
        let payload = json!({"data": null, "errors": errors}).to_string();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("result")
                .bytes(payload.into_bytes())
                .build()])
            .build();
        let plain = plain_spec
            .parse_response(&response.as_node_ref())
            .expect_err("a fatal error must fail the parse");
        assert_eq!(plain.to_string(), detailed.to_string());
        let MexQueryError::Fatal(fatal) = plain else {
            panic!("the plain spec keeps its original error")
        };
        assert_eq!(fatal, expected);
    }
}
