//! Declarative registry document (spec §4, non-normative serialization).
//!
//! The wire-visible registry data — everything except handlers and view
//! readers — can be authored as a versioned JSON document. The app loads
//! it, attaches handlers by action ID
//! ([`crate::registry::RegistryBuilder::attach`]) and readers by view ID
//! ([`crate::registry::RegistryBuilder::attach_reader`]), and builds; the same document is the codegen input and the interchange
//! format for conformance fixtures and non-Rust registry authors.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::envelope::Context;
use crate::error::RegistryError;
use crate::registry::{ActionDef, BlockDef, ParamSource, ParamSpec, SuggestionDef, ViewDef};
use crate::seams::ContextParamResolver;

/// A versioned, serializable registry document.
///
/// Deserializes with [`RegistrySchema::from_json`]; the inverse of
/// [`crate::registry::Registry::schema`] modulo handlers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySchema {
    /// The document's top-level `"$schema"` key: an optional URI reference
    /// of the JSON Schema that describes it (`spec/schemas/registry.json`),
    /// so editors validate and autocomplete the file. The framework never
    /// fetches or interprets it; it is carried through
    /// [`crate::registry::RegistryBuilder::from_schema`] and
    /// [`crate::registry::Registry::schema`] unchanged, so a loaded
    /// document exports as it was written.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_uri: Option<String>,
    /// Spec version the document targets; checked against
    /// [`crate::SPEC_VERSION`] by major.minor prefix, mirroring the `Init`
    /// handshake (§13).
    pub spec_version: String,
    /// Registered block types.
    pub blocks: Vec<BlockDef>,
    /// Registered action definitions.
    pub actions: Vec<ActionDef>,
    /// Registered views (spec §4.4). Each needs a reader attached
    /// ([`crate::registry::RegistryBuilder::attach_reader`]) before the
    /// registry builds. Omitted from the document when empty, so a document
    /// without views exports as it was written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ViewDef>,
    /// Registered suggestion points (spec §4.5). Omitted from the document
    /// when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<SuggestionDef>,
    /// Declarative context-param filling: param name → context path, one of
    /// `route`, `selected_record_id`, `view_type`, `params.<key>`, or
    /// `extensions.<key>`. The `<key>` part is a single **literal** map key
    /// (no nested traversal; a key may itself contain dots). Paths are
    /// validated at load ([`SchemaError::InvalidContextPath`]). Consumed by
    /// [`MappedContextResolver`]; apps with richer needs implement
    /// [`ContextParamResolver`] instead — in which case this mapping does
    /// not describe their behavior and should be left empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context_params: BTreeMap<String, String>,
}

/// Errors parsing a registry document.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    /// The document is not valid JSON for this schema.
    #[error("registry schema parse error: {0}")]
    Parse(#[from] serde_json::Error),
    /// The document targets a spec version this crate does not implement.
    #[error("registry schema speaks `{found}`, this crate implements `{supported}`")]
    UnsupportedVersion {
        /// Version named by the document.
        found: String,
        /// Version this crate implements.
        supported: &'static str,
    },
    /// A `context_params` entry names a path [`MappedContextResolver`] does
    /// not support — caught here so a typo'd mapping fails at load, not as
    /// an unresolvable param on every proposal.
    #[error(
        "context_params[`{param}`] = `{path}` is not a supported context path \
         (route | selected_record_id | view_type | params.<key> | extensions.<key>)"
    )]
    InvalidContextPath {
        /// The mapped parameter.
        param: String,
        /// The rejected path.
        path: String,
    },
    /// A context-sourced param has no `context_params` mapping — caught when
    /// the app opts into [`RegistrySchema::context_resolver`], so the gap
    /// surfaces at startup instead of as an unresolvable param on every
    /// proposal of that action or every read of that view.
    #[error(
        "`{id}` param `{param}` is context-sourced but has no context_params \
         mapping"
    )]
    UnmappedContextParam {
        /// The action or view whose param cannot be filled.
        id: String,
        /// The unmapped context-sourced param.
        param: String,
    },
    /// A suggestion point breaks a rule the registry schema also states:
    /// it sets both or neither of `value` and `actions`
    /// ([`RegistryError::AmbiguousSuggestion`]), or an empty `actions` list
    /// ([`RegistryError::EmptySuggestionActions`]).
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// The path grammar [`MappedContextResolver`] resolves: one of the fixed
/// context fields, or `params.`/`extensions.` followed by a non-empty
/// **literal** key (the remainder is not traversed further — a key may
/// itself contain dots).
fn context_path_is_valid(path: &str) -> bool {
    match path.split_once('.') {
        None => matches!(path, "route" | "selected_record_id" | "view_type"),
        Some(("params" | "extensions", key)) => !key.is_empty(),
        Some(_) => false,
    }
}

impl RegistrySchema {
    /// Parses and version-gates a registry document. Takes a string, not a
    /// path — file I/O stays with the caller (CLI, `include_str!`, FFI).
    ///
    /// # Errors
    ///
    /// [`SchemaError::Parse`] on malformed JSON or unknown fields;
    /// [`SchemaError::UnsupportedVersion`] when `spec_version` does not
    /// match this crate's major.minor prefix;
    /// [`SchemaError::InvalidContextPath`] for a `context_params` path
    /// outside the grammar; [`SchemaError::Registry`] for a suggestion point
    /// that does not set exactly one of `value` and a non-empty `actions`.
    ///
    /// Rules that need the whole contract (one ID namespace, references to
    /// registered views, actions and blocks, attached handlers and readers)
    /// are checked by [`crate::registry::RegistryBuilder::build`].
    pub fn from_json(json: &str) -> Result<Self, SchemaError> {
        let schema: Self = serde_json::from_str(json)?;
        if !crate::spec_version_compatible(&schema.spec_version) {
            return Err(SchemaError::UnsupportedVersion {
                found: schema.spec_version,
                supported: crate::SPEC_VERSION,
            });
        }
        for (param, path) in &schema.context_params {
            if !context_path_is_valid(path) {
                return Err(SchemaError::InvalidContextPath {
                    param: param.clone(),
                    path: path.clone(),
                });
            }
        }
        for suggestion in &schema.suggestions {
            suggestion.yields()?;
        }
        Ok(schema)
    }

    /// Canonical pretty-printed JSON (round-trip tests, freshness checks).
    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        let mut out = serde_json::to_string_pretty(self).unwrap_or_else(|_| String::new());
        out.push('\n');
        out
    }

    /// A [`ContextParamResolver`] over this document's `context_params`
    /// mapping, checked for coverage: every context-sourced param of every
    /// action and every view must have a mapping, since the mapped resolver
    /// is the only thing that will ever fill them. Apps with richer needs
    /// implement [`ContextParamResolver`] themselves and never call this.
    ///
    /// # Errors
    ///
    /// [`SchemaError::UnmappedContextParam`] naming the first uncovered
    /// param.
    pub fn context_resolver(&self) -> Result<MappedContextResolver, SchemaError> {
        let actions = self
            .actions
            .iter()
            .map(|action| (&action.id, &action.params));
        let views = self.views.iter().map(|view| (&view.id, &view.params));
        for (id, params) in actions.chain(views) {
            for param in params {
                if param.source == ParamSource::Context
                    && !self.context_params.contains_key(&param.name)
                {
                    return Err(SchemaError::UnmappedContextParam {
                        id: id.clone(),
                        param: param.name.clone(),
                    });
                }
            }
        }
        Ok(MappedContextResolver::new(self.context_params.clone()))
    }
}

/// Fills context-sourced params from a declarative param-name → context-path
/// table — the common case (spec §9.5) with zero app code. Supported paths
/// are exactly the [`RegistrySchema::context_params`] grammar; unmapped
/// params resolve to `None`, which validation reports as unresolvable.
pub struct MappedContextResolver {
    paths: BTreeMap<String, String>,
}

impl MappedContextResolver {
    /// Builds a resolver from a param → dotted-path table.
    #[must_use]
    pub fn new(paths: BTreeMap<String, String>) -> Self {
        Self { paths }
    }
}

impl ContextParamResolver for MappedContextResolver {
    fn resolve(
        &self,
        _action_id: &str,
        param: &ParamSpec,
        context: &Context,
    ) -> Option<serde_json::Value> {
        let path = self.paths.get(&param.name)?;
        match path.split_once('.') {
            None => match path.as_str() {
                "route" => Some(serde_json::Value::String(context.route.clone())),
                "selected_record_id" => context
                    .selected_record_id
                    .clone()
                    .map(serde_json::Value::String),
                "view_type" => context.view_type.clone().map(serde_json::Value::String),
                _ => None,
            },
            Some(("params", key)) => context.params.get(key).cloned(),
            Some(("extensions", key)) => context.extensions.get(key).cloned(),
            Some(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ValueType;

    fn document() -> String {
        serde_json::json!({
            "spec_version": "0.1",
            "blocks": [
                {
                    "block_type": "confirm",
                    "slots": [
                        { "name": "title", "type": "string", "required": true }
                    ]
                }
            ],
            "actions": [
                {
                    "id": "record.remove",
                    "description": "Remove the selected record",
                    "params": [
                        { "name": "recordId", "type": "string",
                          "source": "context", "required": true }
                    ],
                    "block_type": "confirm",
                    "mutates": true,
                    "authz_key": "record.remove"
                }
            ],
            "context_params": { "recordId": "selected_record_id" }
        })
        .to_string()
    }

    #[test]
    fn round_trips_through_json() {
        let schema = RegistrySchema::from_json(&document()).expect("valid document");

        let reparsed =
            RegistrySchema::from_json(&schema.to_json_pretty()).expect("canonical JSON is valid");

        assert_eq!(schema, reparsed);
    }

    #[test]
    fn carries_a_schema_reference_through_and_writes_it_first() {
        let doc = document().replacen('{', r#"{"$schema": "../spec/schemas/registry.json","#, 1);

        let schema = RegistrySchema::from_json(&doc).expect("valid document");
        let json = schema.to_json_pretty();

        assert_eq!(
            schema.schema_uri.as_deref(),
            Some("../spec/schemas/registry.json")
        );
        assert!(
            json.starts_with("{\n  \"$schema\": \"../spec/schemas/registry.json\",\n"),
            "`$schema` must serialize first: {json}"
        );
    }

    #[test]
    fn omits_an_absent_schema_reference() {
        let schema = RegistrySchema::from_json(&document()).expect("valid document");

        assert!(!schema.to_json_pretty().contains("$schema"));
    }

    #[test]
    fn defaults_param_description_to_empty() {
        let schema = RegistrySchema::from_json(&document()).expect("valid document");

        assert_eq!(schema.actions[0].params[0].description, "");
    }

    #[test]
    fn rejects_unknown_fields() {
        let doc = document().replace("\"mutates\"", "\"mutatess\"");

        assert!(matches!(
            RegistrySchema::from_json(&doc),
            Err(SchemaError::Parse(_))
        ));
    }

    #[test]
    fn rejects_unsupported_version() {
        let doc = document().replace("\"0.1\"", "\"9.9\"");

        assert!(matches!(
            RegistrySchema::from_json(&doc),
            Err(SchemaError::UnsupportedVersion { found, .. }) if found == "9.9"
        ));
    }

    #[test]
    fn accepts_draft_suffixed_version() {
        let doc = document().replace("\"0.1\"", "\"0.1.0-draft\"");

        assert!(RegistrySchema::from_json(&doc).is_ok());
    }

    #[test]
    fn rejects_prefix_lookalike_versions() {
        for lookalike in ["0.10", "0.10.0", "0.1x"] {
            let doc = document().replace("\"0.1\"", &format!("\"{lookalike}\""));

            assert!(
                matches!(
                    RegistrySchema::from_json(&doc),
                    Err(SchemaError::UnsupportedVersion { .. })
                ),
                "`{lookalike}` must not pass the 0.1 gate"
            );
        }
    }

    #[test]
    fn rejects_unsupported_context_paths() {
        for bad in [
            "selected_record",
            "selected_record_id.foo",
            "params.",
            "para.x",
        ] {
            let doc = document().replace("\"selected_record_id\"", &format!("\"{bad}\""));

            assert!(
                matches!(
                    RegistrySchema::from_json(&doc),
                    Err(SchemaError::InvalidContextPath { .. })
                ),
                "path `{bad}` must be rejected at load"
            );
        }
    }

    mod views_and_suggestions {
        use super::*;
        use crate::error::RegistryError;

        fn with(extra: serde_json::Value) -> String {
            let mut doc: serde_json::Value =
                serde_json::from_str(&document()).expect("base document");
            for (key, value) in extra.as_object().expect("object") {
                doc[key] = value.clone();
            }
            doc.to_string()
        }

        fn view() -> serde_json::Value {
            serde_json::json!({
                "id": "record.summary",
                "description": "The selected record",
                "params": [{ "name": "recordId", "type": "string",
                             "source": "context", "required": true }],
                "authz_key": "record.read"
            })
        }

        #[test]
        fn a_document_without_views_or_suggestions_writes_neither_key() {
            let schema = RegistrySchema::from_json(&document()).expect("valid document");
            let json = schema.to_json_pretty();

            assert!(!json.contains("\"views\"") && !json.contains("\"suggestions\""));
        }

        #[test]
        fn views_and_suggestions_round_trip_through_json() {
            let doc = with(serde_json::json!({
                "views": [view()],
                "suggestions": [
                    { "id": "record.title.suggest", "description": "Suggest a title",
                      "views": ["record.summary"], "value": "string" },
                    { "id": "record.fix.suggest", "description": "Suggest a fix",
                      "actions": ["record.remove"] }
                ]
            }));

            let schema = RegistrySchema::from_json(&doc).expect("valid document");
            let reparsed = RegistrySchema::from_json(&schema.to_json_pretty()).expect("canonical");

            assert_eq!(schema, reparsed);
            assert_eq!(schema.views.len(), 1);
            assert_eq!(schema.suggestions.len(), 2);
        }

        #[test]
        fn a_suggestion_point_with_both_value_and_actions_does_not_load() {
            let doc = with(serde_json::json!({ "suggestions": [
                { "id": "s.1", "description": "d", "value": "string",
                  "actions": ["record.remove"] }
            ]}));

            assert!(matches!(
                RegistrySchema::from_json(&doc),
                Err(SchemaError::Registry(RegistryError::AmbiguousSuggestion(id))) if id == "s.1"
            ));
        }

        #[test]
        fn a_suggestion_point_with_neither_value_nor_actions_does_not_load() {
            let doc = with(serde_json::json!({ "suggestions": [
                { "id": "s.1", "description": "d" }
            ]}));

            assert!(matches!(
                RegistrySchema::from_json(&doc),
                Err(SchemaError::Registry(RegistryError::AmbiguousSuggestion(id))) if id == "s.1"
            ));
        }

        #[test]
        fn a_suggestion_point_with_an_empty_action_list_does_not_load() {
            let doc = with(serde_json::json!({ "suggestions": [
                { "id": "s.1", "description": "d", "actions": [] }
            ]}));

            assert!(matches!(
                RegistrySchema::from_json(&doc),
                Err(SchemaError::Registry(RegistryError::EmptySuggestionActions(id)))
                    if id == "s.1"
            ));
        }

        #[test]
        fn a_null_value_does_not_load() {
            let doc = with(serde_json::json!({ "suggestions": [
                { "id": "s.1", "description": "d", "value": null, "actions": ["record.remove"] }
            ]}));

            assert!(matches!(
                RegistrySchema::from_json(&doc),
                Err(SchemaError::Parse(_))
            ));
        }

        #[test]
        fn the_checked_resolver_covers_view_params() {
            let mut schema =
                RegistrySchema::from_json(&with(serde_json::json!({ "views": [view()] })))
                    .expect("valid document");
            schema.actions.clear();
            assert!(schema.context_resolver().is_ok());

            schema.context_params.clear();

            assert!(matches!(
                schema.context_resolver(),
                Err(SchemaError::UnmappedContextParam { id, param })
                    if id == "record.summary" && param == "recordId"
            ));
        }
    }

    mod checked_resolver {
        use super::*;

        #[test]
        fn covers_every_context_param() {
            let schema = RegistrySchema::from_json(&document()).expect("valid document");

            assert!(schema.context_resolver().is_ok());
        }

        #[test]
        fn reports_unmapped_context_param_at_startup() {
            let mut schema = RegistrySchema::from_json(&document()).expect("valid document");
            schema.context_params.clear();

            assert!(matches!(
                schema.context_resolver(),
                Err(SchemaError::UnmappedContextParam { id, param })
                    if id == "record.remove" && param == "recordId"
            ));
        }
    }

    mod mapped_resolver {
        use super::*;

        fn param(name: &str) -> ParamSpec {
            ParamSpec {
                name: name.to_owned(),
                description: String::new(),
                ty: ValueType::String,
                source: ParamSource::Context,
                required: true,
            }
        }

        fn resolver() -> MappedContextResolver {
            MappedContextResolver::new(BTreeMap::from([
                ("recordId".to_owned(), "selected_record_id".to_owned()),
                ("where".to_owned(), "route".to_owned()),
                ("filter".to_owned(), "params.filter".to_owned()),
                ("tenant".to_owned(), "extensions.tenant".to_owned()),
            ]))
        }

        fn context() -> Context {
            Context {
                route: "/records/r-1".to_owned(),
                params: crate::slots! { "filter": "active" },
                selected_record_id: Some("r-1".to_owned()),
                view_type: None,
                extensions: crate::slots! { "tenant": "acme" },
                views: Vec::new(),
            }
        }

        #[test]
        fn resolves_each_path_kind() {
            let (resolver, context) = (resolver(), context());

            let get = |name: &str| resolver.resolve("a.b", &param(name), &context);

            assert_eq!(get("recordId"), Some("r-1".into()));
            assert_eq!(get("where"), Some("/records/r-1".into()));
            assert_eq!(get("filter"), Some("active".into()));
            assert_eq!(get("tenant"), Some("acme".into()));
        }

        #[test]
        fn unmapped_or_absent_params_resolve_to_none() {
            let resolver = resolver();
            let mut context = context();
            context.selected_record_id = None;

            assert_eq!(resolver.resolve("a.b", &param("recordId"), &context), None);
            assert_eq!(resolver.resolve("a.b", &param("unmapped"), &context), None);
        }
    }
}
