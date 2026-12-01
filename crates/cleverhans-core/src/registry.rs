//! The action/block registry — the closed, app-owned contract (spec §4),
//! with the views the model may be shown (§4.4) and the suggestion points a
//! frontend may name (§4.5).
//!
//! Both sides reference the registry; neither owns the other. Handlers,
//! dry-runs and view readers live here backend-side but never cross the
//! envelope.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::JsonMap;
use crate::error::{RegistryError, ValidationFailure};
use crate::seams::{
    ActionHandler, AsyncSlotBuilder, DryRunHandler, SlotBuilder, ToolDef, ViewReader,
};

/// Where a parameter's value comes from (spec §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamSource {
    /// Filled by the framework from the app context snapshot; never
    /// writable by the model.
    Context,
    /// Emitted by the model and validated against the schema.
    Utterance,
}

/// Value types for params and slots. Deliberately JSON-schema-lite; apps
/// needing richer validation do it in their handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    /// UTF-8 string.
    String,
    /// Whole number.
    Integer,
    /// Any JSON number.
    Number,
    /// Boolean.
    Boolean,
    /// One of a fixed set of strings.
    StringEnum(Vec<String>),
    /// Any JSON value; the app validates shape in its handler.
    Json,
}

impl ValueType {
    /// Checks a JSON value against this type.
    ///
    /// # Errors
    ///
    /// A human-readable mismatch description.
    pub fn check(&self, value: &serde_json::Value) -> Result<(), String> {
        let ok = match self {
            Self::String => value.is_string(),
            Self::Integer => value.is_i64() || value.is_u64(),
            Self::Number => value.is_number(),
            Self::Boolean => value.is_boolean(),
            Self::StringEnum(allowed) => value
                .as_str()
                .is_some_and(|s| allowed.iter().any(|a| a == s)),
            Self::Json => true,
        };
        if ok {
            Ok(())
        } else {
            Err(format!("expected {self:?}, got `{value}`"))
        }
    }

    /// The JSON Schema fragment the model sees for a value of this type: in
    /// a tool's parameter schema, and as the `value` parameter of a value
    /// suggestion point's tool (spec §4.5).
    #[must_use]
    pub fn json_schema(&self) -> serde_json::Value {
        match self {
            Self::String => json!({"type": "string"}),
            Self::Integer => json!({"type": "integer"}),
            Self::Number => json!({"type": "number"}),
            Self::Boolean => json!({"type": "boolean"}),
            Self::StringEnum(allowed) => json!({"type": "string", "enum": allowed}),
            Self::Json => json!({}),
        }
    }
}

/// One parameter of an action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamSpec {
    /// Parameter name.
    pub name: String,
    /// Model-facing description (utterance params only).
    #[serde(default)]
    pub description: String,
    /// Value type.
    #[serde(rename = "type")]
    pub ty: ValueType,
    /// Where the value comes from.
    pub source: ParamSource,
    /// Whether the param must be present.
    pub required: bool,
}

/// One slot of a block type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotSpec {
    /// Slot name.
    pub name: String,
    /// Value type.
    #[serde(rename = "type")]
    pub ty: ValueType,
    /// Whether the slot must be filled.
    pub required: bool,
}

/// A registered UI block type with its slot schema (spec §8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockDef {
    /// The closed-enum identifier the frontend routes on.
    pub block_type: String,
    /// Slot schema.
    pub slots: Vec<SlotSpec>,
}

impl BlockDef {
    /// Validates a slot map against this block's schema.
    ///
    /// # Errors
    ///
    /// [`ValidationFailure::InvalidSlot`] for missing required, unknown, or
    /// mistyped slots.
    pub fn check_slots(&self, slots: &JsonMap) -> Result<(), ValidationFailure> {
        for spec in &self.slots {
            match slots.get(&spec.name) {
                Some(value) => {
                    spec.ty
                        .check(value)
                        .map_err(|reason| ValidationFailure::InvalidSlot {
                            slot: spec.name.clone(),
                            reason,
                        })?;
                }
                None if spec.required => {
                    return Err(ValidationFailure::InvalidSlot {
                        slot: spec.name.clone(),
                        reason: "missing required slot".to_owned(),
                    });
                }
                None => {}
            }
        }
        if let Some(unknown) = slots
            .keys()
            .find(|k| !self.slots.iter().any(|s| &s.name == *k))
        {
            return Err(ValidationFailure::InvalidSlot {
                slot: unknown.clone(),
                reason: "unknown slot".to_owned(),
            });
        }
        Ok(())
    }
}

/// The wire-visible metadata of one action (spec §4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionDef {
    /// Inert, hand-authored, opaque key (spec §3).
    pub id: String,
    /// Intent-matching surface presented to the model.
    pub description: String,
    /// Parameter schema.
    pub params: Vec<ParamSpec>,
    /// Which registered block renders proposals for this action.
    pub block_type: String,
    /// Forces dry-run + explicit confirmation.
    pub mutates: bool,
    /// The app's own permission key for this entry, opaque to the
    /// framework. The authz resolver (spec §9.3) is handed the entry's
    /// `id`, not this key: an app that decides by key looks it up from the
    /// id in its registry.
    pub authz_key: String,
    /// Human-facing presentation for launchers/palettes (spec §4.3,
    /// non-normative). The agent never reads it; `description` above stays
    /// the model's intent-matching surface. Absent = the action has no
    /// palette presence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<DisplayDef>,
}

/// How an action presents to humans in a command palette or launcher —
/// the discoverability counterpart of `description` (which is written for
/// the model, not the user). Kept separate on purpose: the two texts
/// legitimately diverge ("Use when the user says to kick off…" vs "The full
/// flow: hardware, 1:1s, tools — tracked step by step").
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayDef {
    /// Short imperative label ("Generate onboarding brief").
    pub title: String,
    /// One-line human description of the outcome.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Extra match surface for palette search beyond the title's words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Optional grouping key (lifecycle stage, feature area) — apps define
    /// the vocabulary and ordering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Free-form badges the app renders (e.g. "ai" for LLM-backed actions).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// The wire-visible metadata of one view (spec §4.4): a named, read-only
/// projection of app data that the app computes for the principal and the
/// framework shows to the model. The reader that computes it is
/// backend-private ([`ViewReader`], attached at build).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewDef {
    /// Inert key (spec §3), unique across actions, views and suggestion
    /// points.
    pub id: String,
    /// Tells the model what the data is; shown to the model with the data.
    pub description: String,
    /// What the reader needs to know which data to compute. Every param is
    /// context-sourced (enforced at build): the model never parameterizes a
    /// read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamSpec>,
    /// The app's own permission key for this entry, opaque to the
    /// framework. The authz resolver (spec §9.3) is handed the entry's
    /// `id`, not this key: an app that decides by key looks it up from the
    /// id in its registry.
    pub authz_key: String,
}

/// One suggestion point (spec §4.5): a place where the frontend may ask for
/// a suggestion without a user utterance. Exactly one of
/// [`SuggestionDef::value`] and [`SuggestionDef::actions`] is set (enforced
/// at load and at build); [`SuggestionDef::yields`] reads which.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuggestionDef {
    /// Inert key (spec §3), unique across actions, views and suggestion
    /// points; the frontend names it in `RequestSuggestion`.
    pub id: String,
    /// The instruction to the model: what to suggest here. It takes the
    /// place of the user's utterance.
    pub description: String,
    /// Registered views read for a request, in order (spec §4.4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<String>,
    /// The point yields one value of this type.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub value: Option<ValueType>,
    /// The point yields proposals of these registered actions; not empty.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub actions: Option<Vec<String>>,
}

/// Reads an optional field that, when present, must not be `null` — the
/// registry schema does not allow `null` for `value` and `actions`, so the
/// loader refuses it too.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// What a suggestion point yields (spec §4.5), read from a
/// [`SuggestionDef`] by [`SuggestionDef::yields`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SuggestionYield<'a> {
    /// One value of this type.
    Value(&'a ValueType),
    /// Proposals of these registered actions.
    Actions(&'a [String]),
}

impl SuggestionDef {
    /// What the point yields.
    ///
    /// # Errors
    ///
    /// [`RegistryError::AmbiguousSuggestion`] when both or neither of
    /// `value` and `actions` are set, [`RegistryError::EmptySuggestionActions`]
    /// when `actions` is empty.
    pub fn yields(&self) -> Result<SuggestionYield<'_>, RegistryError> {
        match (&self.value, &self.actions) {
            (Some(ty), None) => Ok(SuggestionYield::Value(ty)),
            (None, Some(actions)) if actions.is_empty() => {
                Err(RegistryError::EmptySuggestionActions(self.id.clone()))
            }
            (None, Some(actions)) => Ok(SuggestionYield::Actions(actions)),
            _ => Err(RegistryError::AmbiguousSuggestion(self.id.clone())),
        }
    }
}

/// A registered view: wire-visible definition plus its backend-private
/// reader (spec §9.9).
pub struct ViewRegistration<P> {
    /// Wire-visible metadata.
    pub def: ViewDef,
    /// Computes the view's data under the principal.
    pub reader: Arc<dyn ViewReader<P>>,
}

/// A registered action: wire-visible definition plus backend-private
/// handlers that never cross the envelope.
pub struct ActionRegistration<P> {
    /// Wire-visible metadata.
    pub def: ActionDef,
    /// The app's execution path.
    pub handler: Arc<dyn ActionHandler<P>>,
    /// Preview computation; present iff `def.mutates` (enforced at build).
    pub dry_run: Option<Arc<dyn DryRunHandler<P>>>,
    /// Slot content builder; `None` renders empty slots. Fixed cards use
    /// [`static_slots`](crate::seams::static_slots); param-aware cards pass
    /// a closure (see [`SlotBuilder`]).
    pub slot_builder: Option<Arc<dyn SlotBuilder>>,
    /// Awaiting slot builder (§14.9 webhook and friends); mutually
    /// exclusive with `slot_builder` (enforced at build).
    pub async_slots: Option<Arc<dyn AsyncSlotBuilder<P>>>,
}

/// The closed action/block enumeration. Built once via [`RegistryBuilder`],
/// then read-only. `BTreeMap` keeps tool-list order deterministic for evals.
pub struct Registry<P> {
    actions: BTreeMap<String, ActionRegistration<P>>,
    blocks: BTreeMap<String, BlockDef>,
    views: BTreeMap<String, ViewRegistration<P>>,
    suggestions: BTreeMap<String, SuggestionDef>,
    context_params: BTreeMap<String, String>,
    schema_uri: Option<String>,
}

impl<P> Registry<P> {
    /// Starts an empty builder.
    #[must_use]
    pub fn builder() -> RegistryBuilder<P> {
        RegistryBuilder {
            actions: Vec::new(),
            blocks: Vec::new(),
            pending: Vec::new(),
            attachments: Vec::new(),
            views: Vec::new(),
            pending_views: Vec::new(),
            readers: Vec::new(),
            suggestions: Vec::new(),
            context_params: BTreeMap::new(),
            schema_uri: None,
        }
    }

    /// Looks up an action registration.
    #[must_use]
    pub fn action(&self, id: &str) -> Option<&ActionRegistration<P>> {
        self.actions.get(id)
    }

    /// Looks up a block definition.
    #[must_use]
    pub fn block(&self, block_type: &str) -> Option<&BlockDef> {
        self.blocks.get(block_type)
    }

    /// All registered action definitions, in deterministic (ID) order.
    /// Wire-visible metadata only — handlers stay private. This is the
    /// codegen input (spec §9: one source, three consumers).
    pub fn action_defs(&self) -> impl Iterator<Item = &ActionDef> {
        self.actions.values().map(|reg| &reg.def)
    }

    /// All registered block definitions, in deterministic order.
    pub fn block_defs(&self) -> impl Iterator<Item = &BlockDef> {
        self.blocks.values()
    }

    /// Looks up a view registration (spec §4.4).
    #[must_use]
    pub fn view(&self, id: &str) -> Option<&ViewRegistration<P>> {
        self.views.get(id)
    }

    /// All registered view definitions, in deterministic (ID) order.
    pub fn view_defs(&self) -> impl Iterator<Item = &ViewDef> {
        self.views.values().map(|reg| &reg.def)
    }

    /// Whether the registry declares at least one view.
    #[must_use]
    pub fn has_views(&self) -> bool {
        !self.views.is_empty()
    }

    /// Looks up a suggestion point (spec §4.5).
    #[must_use]
    pub fn suggestion(&self, id: &str) -> Option<&SuggestionDef> {
        self.suggestions.get(id)
    }

    /// All registered suggestion points, in deterministic (ID) order.
    pub fn suggestion_defs(&self) -> impl Iterator<Item = &SuggestionDef> {
        self.suggestions.values()
    }

    /// The wire-visible registry as a versioned document — ID-sorted,
    /// `spec_version` = [`crate::SPEC_VERSION`]. The inverse of
    /// [`RegistryBuilder::from_schema`] modulo handlers: a `"$schema"`
    /// reference the loaded document carried is exported unchanged.
    #[must_use]
    pub fn schema(&self) -> crate::schema::RegistrySchema {
        crate::schema::RegistrySchema {
            schema_uri: self.schema_uri.clone(),
            spec_version: crate::SPEC_VERSION.to_owned(),
            blocks: self.blocks.values().cloned().collect(),
            actions: self.actions.values().map(|reg| reg.def.clone()).collect(),
            views: self.views.values().map(|reg| reg.def.clone()).collect(),
            suggestions: self.suggestions.values().cloned().collect(),
            context_params: self.context_params.clone(),
        }
    }

    /// The registry's actions as model-facing tool definitions. Only
    /// utterance-sourced params are exposed — the model never sees
    /// context-sourced ones (spec §4.1). Views are never tools: the model
    /// cannot request a read (spec §4.4).
    #[must_use]
    pub fn tool_defs(&self) -> Vec<ToolDef> {
        self.actions
            .values()
            .map(|reg| action_tool_def(&reg.def))
            .collect()
    }

    /// The tool definitions of the named actions only, in the order given;
    /// an ID that is not a registered action is skipped. What an action
    /// suggestion point offers the model (spec §4.5).
    #[must_use]
    pub fn tool_defs_for(&self, action_ids: &[String]) -> Vec<ToolDef> {
        action_ids
            .iter()
            .filter_map(|id| self.actions.get(id))
            .map(|reg| action_tool_def(&reg.def))
            .collect()
    }
}

fn action_tool_def(def: &ActionDef) -> ToolDef {
    let mut properties = JsonMap::new();
    let mut required = Vec::new();
    for param in def
        .params
        .iter()
        .filter(|p| p.source == ParamSource::Utterance)
    {
        let mut schema = param.ty.json_schema();
        if let Some(obj) = schema.as_object_mut() {
            obj.insert("description".to_owned(), json!(param.description));
        }
        properties.insert(param.name.clone(), schema);
        if param.required {
            required.push(param.name.clone());
        }
    }
    ToolDef {
        name: def.id.clone(),
        description: def.description.clone(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
    }
}

/// Accumulates registrations, then validates the whole contract at
/// [`RegistryBuilder::build`].
pub struct RegistryBuilder<P> {
    actions: Vec<ActionRegistration<P>>,
    blocks: Vec<BlockDef>,
    pending: Vec<ActionDef>,
    attachments: Vec<Attachment<P>>,
    views: Vec<ViewRegistration<P>>,
    pending_views: Vec<ViewDef>,
    readers: Vec<(String, Arc<dyn ViewReader<P>>)>,
    suggestions: Vec<SuggestionDef>,
    context_params: BTreeMap<String, String>,
    schema_uri: Option<String>,
}

struct Attachment<P> {
    id: String,
    /// `None` only for a [`RegistryBuilder::bind`] that never set a handler
    /// — reported as [`RegistryError::MissingHandler`] at build.
    handler: Option<Arc<dyn ActionHandler<P>>>,
    dry_run: Option<Arc<dyn DryRunHandler<P>>>,
    slot_builder: Option<Arc<dyn SlotBuilder>>,
    async_slots: Option<Arc<dyn AsyncSlotBuilder<P>>>,
}

/// Accumulates one action's handlers for [`RegistryBuilder::bind`].
pub struct ActionBinding<P> {
    handler: Option<Arc<dyn ActionHandler<P>>>,
    dry_run: Option<Arc<dyn DryRunHandler<P>>>,
    slot_builder: Option<Arc<dyn SlotBuilder>>,
    async_slots: Option<Arc<dyn AsyncSlotBuilder<P>>>,
}

impl<P> ActionBinding<P> {
    /// The app's execution path — required.
    #[must_use]
    pub fn handler(mut self, handler: impl ActionHandler<P> + 'static) -> Self {
        self.handler = Some(Arc::new(handler));
        self
    }

    /// The side-effect-free preview — required iff the action mutates.
    #[must_use]
    pub fn dry_run(mut self, dry_run: impl DryRunHandler<P> + 'static) -> Self {
        self.dry_run = Some(Arc::new(dry_run));
        self
    }

    /// Slot content from params/preview; omit to render empty slots.
    #[must_use]
    pub fn slots(mut self, slot_builder: impl SlotBuilder + 'static) -> Self {
        self.slot_builder = Some(Arc::new(slot_builder));
        self
    }

    /// Fixed slot content — [`ActionBinding::slots`] over
    /// [`static_slots`](crate::seams::static_slots).
    #[must_use]
    pub fn static_slots(self, slots: JsonMap) -> Self {
        self.slots(crate::seams::static_slots(slots))
    }

    /// Awaiting slot content (§14.9 webhook, template services). Mutually
    /// exclusive with [`ActionBinding::slots`] — build fails on both.
    #[must_use]
    pub fn async_slots(mut self, builder: impl AsyncSlotBuilder<P> + 'static) -> Self {
        self.async_slots = Some(Arc::new(builder));
        self
    }
}

impl<P> RegistryBuilder<P> {
    /// Seeds a builder from a declarative document (spec §4): blocks are
    /// registered, action defs stay pending until [`RegistryBuilder::attach`]
    /// binds their handlers. Mixing with programmatic
    /// [`RegistryBuilder::block`]/[`RegistryBuilder::action`] calls is fine.
    #[must_use]
    pub fn from_schema(schema: crate::schema::RegistrySchema) -> Self {
        let mut builder = Registry::builder();
        builder.blocks = schema.blocks;
        builder.pending = schema.actions;
        builder.pending_views = schema.views;
        builder.suggestions = schema.suggestions;
        builder.context_params = schema.context_params;
        builder.schema_uri = schema.schema_uri;
        builder
    }

    /// Binds handlers to a pending schema def by action ID. Infallible here;
    /// unknown, duplicate, or never-attached IDs are reported at
    /// [`RegistryBuilder::build`]. [`RegistryBuilder::bind`] is the named,
    /// unwrapped form of the same registration.
    #[must_use]
    pub fn attach(
        mut self,
        id: impl Into<String>,
        handler: Arc<dyn ActionHandler<P>>,
        dry_run: Option<Arc<dyn DryRunHandler<P>>>,
        slot_builder: Option<Arc<dyn SlotBuilder>>,
    ) -> Self {
        self.attachments.push(Attachment {
            id: id.into(),
            handler: Some(handler),
            dry_run,
            slot_builder,
            async_slots: None,
        });
        self
    }

    /// [`RegistryBuilder::attach`] with named setters instead of positional
    /// `Option<Arc<...>>` slots. Each setter takes any impl — closure,
    /// struct, or an already-`Arc`'d handler (e.g. from
    /// [`typed_handler`](crate::seams::typed_handler)) — so registrations
    /// carry no `Some(Arc::new(...))` wrapping. A binding without
    /// [`ActionBinding::handler`] fails [`RegistryBuilder::build`] with
    /// [`RegistryError::MissingHandler`].
    ///
    /// ```
    /// use cleverhans_core::envelope::DryRunPreview;
    /// use cleverhans_core::error::HandlerError;
    /// use cleverhans_core::registry::Registry;
    /// use cleverhans_core::schema::RegistrySchema;
    /// use cleverhans_core::{JsonMap, slots};
    /// # let schema = RegistrySchema {
    /// #     schema_uri: None,
    /// #     spec_version: cleverhans_core::SPEC_VERSION.to_owned(),
    /// #     blocks: vec![cleverhans_core::registry::BlockDef {
    /// #         block_type: "confirm".to_owned(), slots: vec![] }],
    /// #     actions: vec![cleverhans_core::registry::ActionDef {
    /// #         id: "doc.publish".to_owned(), description: "publish".to_owned(),
    /// #         params: vec![], block_type: "confirm".to_owned(),
    /// #         mutates: true, authz_key: "doc.publish".to_owned(), display: None }],
    /// #     views: vec![],
    /// #     suggestions: vec![],
    /// #     context_params: Default::default(),
    /// # };
    ///
    /// #[derive(Clone)]
    /// struct User;
    ///
    /// let registry = cleverhans_core::registry::RegistryBuilder::<User>::from_schema(schema)
    ///     .bind("doc.publish", |action| {
    ///         action
    ///             .handler(|params: JsonMap, _: User| async move {
    ///                 Ok(serde_json::Value::Object(params))
    ///             })
    ///             .dry_run(|_: JsonMap, _: User| async move {
    ///                 Ok(DryRunPreview::default())
    ///             })
    ///             .static_slots(slots! {})
    ///     })
    ///     .build()
    ///     .expect("valid registry");
    /// ```
    #[must_use]
    pub fn bind(
        mut self,
        id: impl Into<String>,
        configure: impl FnOnce(ActionBinding<P>) -> ActionBinding<P>,
    ) -> Self {
        let binding = configure(ActionBinding {
            handler: None,
            dry_run: None,
            slot_builder: None,
            async_slots: None,
        });
        self.attachments.push(Attachment {
            id: id.into(),
            handler: binding.handler,
            dry_run: binding.dry_run,
            slot_builder: binding.slot_builder,
            async_slots: binding.async_slots,
        });
        self
    }

    /// Attaches the reader of a schema-declared view by view ID (spec §9.9)
    /// — the [`RegistryBuilder::attach`] of views. Takes any impl: an async
    /// closure, a struct, or an `Arc<dyn ViewReader<P>>`. Infallible here; a
    /// reader for an undeclared view, a second reader, and a view left
    /// without one are reported at [`RegistryBuilder::build`].
    ///
    /// ```
    /// use cleverhans_core::JsonMap;
    /// use cleverhans_core::registry::{RegistryBuilder, ViewDef};
    /// use cleverhans_core::schema::RegistrySchema;
    ///
    /// #[derive(Clone)]
    /// struct User;
    ///
    /// let schema = RegistrySchema {
    ///     schema_uri: None,
    ///     spec_version: cleverhans_core::SPEC_VERSION.to_owned(),
    ///     blocks: vec![],
    ///     actions: vec![],
    ///     views: vec![ViewDef {
    ///         id: "note.open".to_owned(),
    ///         description: "The note the user has open: title and text".to_owned(),
    ///         params: vec![],
    ///         authz_key: "note.read".to_owned(),
    ///     }],
    ///     suggestions: vec![],
    ///     context_params: Default::default(),
    /// };
    ///
    /// let registry = RegistryBuilder::<User>::from_schema(schema)
    ///     .attach_reader("note.open", |_params: JsonMap, _user: User| async move {
    ///         Ok(serde_json::json!({ "title": "Weekly notes", "text": "Plan the review." }))
    ///     })
    ///     .build()
    ///     .expect("valid registry");
    /// assert!(registry.view("note.open").is_some());
    /// ```
    #[must_use]
    pub fn attach_reader(
        mut self,
        id: impl Into<String>,
        reader: impl ViewReader<P> + 'static,
    ) -> Self {
        self.readers.push((id.into(), Arc::new(reader)));
        self
    }

    /// Registers a view with its reader — the programmatic counterpart of a
    /// schema-declared view plus [`RegistryBuilder::attach_reader`].
    #[must_use]
    pub fn view(mut self, def: ViewDef, reader: impl ViewReader<P> + 'static) -> Self {
        self.views.push(ViewRegistration {
            def,
            reader: Arc::new(reader),
        });
        self
    }

    /// Registers a suggestion point (spec §4.5).
    #[must_use]
    pub fn suggestion(mut self, def: SuggestionDef) -> Self {
        self.suggestions.push(def);
        self
    }

    /// Declares a context-param mapping (param name → context path) for the
    /// exported document ([`Registry::schema`]) and for
    /// [`crate::schema::MappedContextResolver`]. Programmatically-built
    /// registries use this so their exported schema carries the same mapping
    /// a declarative author would write.
    #[must_use]
    pub fn context_param(mut self, param: impl Into<String>, path: impl Into<String>) -> Self {
        self.context_params.insert(param.into(), path.into());
        self
    }

    /// Registers a block type.
    #[must_use]
    pub fn block(mut self, def: BlockDef) -> Self {
        self.blocks.push(def);
        self
    }

    /// Registers an action with its handlers.
    #[must_use]
    pub fn action(
        mut self,
        def: ActionDef,
        handler: Arc<dyn ActionHandler<P>>,
        dry_run: Option<Arc<dyn DryRunHandler<P>>>,
        slot_builder: Option<Arc<dyn SlotBuilder>>,
    ) -> Self {
        self.actions.push(ActionRegistration {
            def,
            handler,
            dry_run,
            slot_builder,
            async_slots: None,
        });
        self
    }

    /// Validates and freezes the registry.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] on duplicate IDs, references to unregistered block
    /// types, mutating actions without a dry-run handler, schema defs left
    /// without handlers ([`RegistryBuilder::attach`]) or readers
    /// ([`RegistryBuilder::attach_reader`]), view params that are not
    /// context-sourced, or suggestion points that name unregistered views or
    /// actions or do not yield exactly one kind of thing.
    pub fn build(mut self) -> Result<Registry<P>, RegistryError> {
        // Resolve attachments against pending schema defs first, so the
        // invariant checks below (incl. mutates ⇒ dry_run) cover both the
        // programmatic and the declarative path.
        for attachment in self.attachments {
            let Some(at) = self.pending.iter().position(|def| def.id == attachment.id) else {
                let attached_before = self.actions.iter().any(|reg| reg.def.id == attachment.id);
                return Err(if attached_before {
                    RegistryError::DuplicateAttachment(attachment.id)
                } else {
                    RegistryError::UnknownAttachment(attachment.id)
                });
            };
            let Some(handler) = attachment.handler else {
                return Err(RegistryError::MissingHandler(attachment.id));
            };
            if attachment.slot_builder.is_some() && attachment.async_slots.is_some() {
                return Err(RegistryError::ConflictingSlotBuilders(attachment.id));
            }
            self.actions.push(ActionRegistration {
                def: self.pending.remove(at),
                handler,
                dry_run: attachment.dry_run,
                slot_builder: attachment.slot_builder,
                async_slots: attachment.async_slots,
            });
        }
        if let Some(def) = self.pending.first() {
            return Err(RegistryError::UnattachedAction(def.id.clone()));
        }
        let mut blocks = BTreeMap::new();
        for def in self.blocks {
            let block_type = def.block_type.clone();
            if blocks.insert(block_type.clone(), def).is_some() {
                return Err(RegistryError::DuplicateBlock(block_type));
            }
        }
        let mut actions = BTreeMap::new();
        for reg in self.actions {
            let id = reg.def.id.clone();
            if !blocks.contains_key(&reg.def.block_type) {
                return Err(RegistryError::UnknownBlockType {
                    action_id: id,
                    block_type: reg.def.block_type.clone(),
                });
            }
            if reg.def.mutates && reg.dry_run.is_none() {
                return Err(RegistryError::MissingDryRun(id));
            }
            if !reg.def.mutates && reg.dry_run.is_some() {
                return Err(RegistryError::UnexpectedDryRun(id));
            }
            if actions.insert(id.clone(), reg).is_some() {
                return Err(RegistryError::DuplicateAction(id));
            }
        }
        let views = attach_readers(self.views, self.pending_views, self.readers)?;
        let mut suggestions = BTreeMap::new();
        for def in self.suggestions {
            let id = def.id.clone();
            if suggestions.insert(id.clone(), def).is_some() {
                return Err(RegistryError::DuplicateId(id));
            }
        }
        check_reads(
            actions.values().map(|reg| &reg.def),
            views.values().map(|reg| &reg.def),
            suggestions.values(),
        )?;
        Ok(Registry {
            actions,
            blocks,
            views,
            suggestions,
            context_params: self.context_params,
            schema_uri: self.schema_uri,
        })
    }
}

/// Pairs schema-declared views with their attached readers and merges them
/// with programmatically registered views, one per ID.
fn attach_readers<P>(
    registered: Vec<ViewRegistration<P>>,
    mut pending: Vec<ViewDef>,
    readers: Vec<(String, Arc<dyn ViewReader<P>>)>,
) -> Result<BTreeMap<String, ViewRegistration<P>>, RegistryError> {
    let mut views = BTreeMap::new();
    for reg in registered {
        let id = reg.def.id.clone();
        if views.insert(id.clone(), reg).is_some() {
            return Err(RegistryError::DuplicateId(id));
        }
    }
    for (id, reader) in readers {
        let Some(at) = pending.iter().position(|def| def.id == id) else {
            return Err(if views.contains_key(&id) {
                RegistryError::DuplicateReader(id)
            } else {
                RegistryError::UnknownReader(id)
            });
        };
        let def = pending.remove(at);
        if views.contains_key(&def.id) {
            return Err(RegistryError::DuplicateId(def.id));
        }
        views.insert(def.id.clone(), ViewRegistration { def, reader });
    }
    if let Some(def) = pending.first() {
        return Err(RegistryError::UnattachedView(def.id.clone()));
    }
    Ok(views)
}

/// The registry rules for views and suggestion points (spec §4.4, §4.5)
/// that need the whole contract: one ID namespace across actions, views
/// and suggestion points; context-sourced view params only; suggestion
/// points that yield exactly one kind of thing and name only registered
/// views and actions.
fn check_reads<'a>(
    actions: impl Iterator<Item = &'a ActionDef>,
    views: impl Iterator<Item = &'a ViewDef>,
    suggestions: impl Iterator<Item = &'a SuggestionDef>,
) -> Result<(), RegistryError> {
    let actions: BTreeMap<&str, &ActionDef> = actions.map(|def| (def.id.as_str(), def)).collect();
    let mut views_by_id = BTreeMap::new();
    for def in views {
        if actions.contains_key(def.id.as_str()) {
            return Err(RegistryError::DuplicateId(def.id.clone()));
        }
        if let Some(param) = def.params.iter().find(|p| p.source != ParamSource::Context) {
            return Err(RegistryError::ViewParamNotContext {
                view: def.id.clone(),
                param: param.name.clone(),
            });
        }
        views_by_id.insert(def.id.as_str(), def);
    }
    for def in suggestions {
        if actions.contains_key(def.id.as_str()) || views_by_id.contains_key(def.id.as_str()) {
            return Err(RegistryError::DuplicateId(def.id.clone()));
        }
        if let SuggestionYield::Actions(ids) = def.yields()?
            && let Some(unknown) = ids.iter().find(|id| !actions.contains_key(id.as_str()))
        {
            return Err(RegistryError::UnknownSuggestionAction {
                suggestion: def.id.clone(),
                action: unknown.clone(),
            });
        }
        if let Some(unknown) = def
            .views
            .iter()
            .find(|id| !views_by_id.contains_key(id.as_str()))
        {
            return Err(RegistryError::UnknownSuggestionView {
                suggestion: def.id.clone(),
                view: unknown.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::HandlerError;
    use async_trait::async_trait;

    struct NoopHandler;

    #[async_trait]
    impl ActionHandler<()> for NoopHandler {
        async fn execute(
            &self,
            _params: &JsonMap,
            _principal: &(),
        ) -> Result<serde_json::Value, HandlerError> {
            Ok(serde_json::Value::Null)
        }
    }

    fn confirm_block() -> BlockDef {
        BlockDef {
            block_type: "confirm".to_owned(),
            slots: vec![SlotSpec {
                name: "title".to_owned(),
                ty: ValueType::String,
                required: true,
            }],
        }
    }

    fn action(id: &str, mutates: bool) -> ActionDef {
        ActionDef {
            id: id.to_owned(),
            description: "test action".to_owned(),
            params: vec![
                ParamSpec {
                    name: "recordId".to_owned(),
                    description: String::new(),
                    ty: ValueType::String,
                    source: ParamSource::Context,
                    required: true,
                },
                ParamSpec {
                    name: "country".to_owned(),
                    description: "ISO country code".to_owned(),
                    ty: ValueType::String,
                    source: ParamSource::Utterance,
                    required: true,
                },
            ],
            block_type: "confirm".to_owned(),
            mutates,
            authz_key: "test".to_owned(),
            display: None,
        }
    }

    mod build {
        use super::*;

        #[test]
        fn rejects_both_sync_and_async_slot_builders() {
            struct NullSlots;

            #[async_trait]
            impl crate::seams::AsyncSlotBuilder<()> for NullSlots {
                async fn build_slots(
                    &self,
                    _params: &JsonMap,
                    _principal: &(),
                    _preview: Option<&crate::envelope::DryRunPreview>,
                ) -> Result<JsonMap, HandlerError> {
                    Ok(JsonMap::new())
                }
            }

            let schema = crate::schema::RegistrySchema {
                schema_uri: None,
                spec_version: crate::SPEC_VERSION.to_owned(),
                blocks: vec![confirm_block()],
                actions: vec![action("a.b", false)],
                views: vec![],
                suggestions: vec![],
                context_params: [("recordId".to_owned(), "selected_record_id".to_owned())].into(),
            };
            let result = RegistryBuilder::<()>::from_schema(schema)
                .bind("a.b", |binding| {
                    binding
                        .handler(NoopHandler)
                        .static_slots(JsonMap::new())
                        .async_slots(NullSlots)
                })
                .build();

            assert!(
                matches!(result, Err(RegistryError::ConflictingSlotBuilders(id)) if id == "a.b")
            );
        }

        #[test]
        fn rejects_duplicate_action_ids() {
            let result = Registry::<()>::builder()
                .block(confirm_block())
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .build();

            assert!(matches!(result, Err(RegistryError::DuplicateAction(id)) if id == "a.b"));
        }

        #[test]
        fn rejects_unregistered_block_type() {
            let result = Registry::<()>::builder()
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .build();

            assert!(matches!(
                result,
                Err(RegistryError::UnknownBlockType { .. })
            ));
        }

        #[test]
        fn rejects_mutating_action_without_dry_run() {
            let result = Registry::<()>::builder()
                .block(confirm_block())
                .action(action("a.b", true), Arc::new(NoopHandler), None, None)
                .build();

            assert!(matches!(result, Err(RegistryError::MissingDryRun(id)) if id == "a.b"));
        }
    }

    mod schema_path {
        use super::*;
        use crate::schema::RegistrySchema;

        pub(super) fn schema() -> RegistrySchema {
            RegistrySchema {
                schema_uri: Some("../../spec/schemas/registry.json".to_owned()),
                spec_version: crate::SPEC_VERSION.to_owned(),
                blocks: vec![confirm_block()],
                actions: vec![action("a.b", true)],
                views: vec![],
                suggestions: vec![],
                context_params: std::collections::BTreeMap::from([(
                    "recordId".to_owned(),
                    "selected_record_id".to_owned(),
                )]),
            }
        }

        pub(super) struct NoopDryRun;

        #[async_trait]
        impl DryRunHandler<()> for NoopDryRun {
            async fn dry_run(
                &self,
                _params: &JsonMap,
                _principal: &(),
            ) -> Result<crate::envelope::DryRunPreview, HandlerError> {
                Ok(crate::envelope::DryRunPreview::default())
            }
        }

        #[test]
        fn attached_schema_builds_and_round_trips() {
            let registry = RegistryBuilder::from_schema(schema())
                .attach(
                    "a.b",
                    Arc::new(NoopHandler),
                    Some(Arc::new(NoopDryRun)),
                    None,
                )
                .build()
                .expect("valid registry");

            assert_eq!(registry.schema(), schema());
        }

        #[test]
        fn unattached_def_fails_build() {
            let result = RegistryBuilder::<()>::from_schema(schema()).build();

            assert!(matches!(result, Err(RegistryError::UnattachedAction(id)) if id == "a.b"));
        }

        #[test]
        fn attach_for_undeclared_action_fails_build() {
            let result = RegistryBuilder::from_schema(schema())
                .attach(
                    "a.b",
                    Arc::new(NoopHandler),
                    Some(Arc::new(NoopDryRun)),
                    None,
                )
                .attach("no.such", Arc::new(NoopHandler), None, None)
                .build();

            assert!(matches!(result, Err(RegistryError::UnknownAttachment(id)) if id == "no.such"));
        }

        #[test]
        fn double_attach_fails_build() {
            let result = RegistryBuilder::from_schema(schema())
                .attach(
                    "a.b",
                    Arc::new(NoopHandler),
                    Some(Arc::new(NoopDryRun)),
                    None,
                )
                .attach(
                    "a.b",
                    Arc::new(NoopHandler),
                    Some(Arc::new(NoopDryRun)),
                    None,
                )
                .build();

            assert!(matches!(result, Err(RegistryError::DuplicateAttachment(id)) if id == "a.b"));
        }

        #[test]
        fn mutates_invariant_covers_schema_path() {
            let result = RegistryBuilder::from_schema(schema())
                .attach("a.b", Arc::new(NoopHandler), None, None)
                .build();

            assert!(matches!(result, Err(RegistryError::MissingDryRun(id)) if id == "a.b"));
        }
    }

    mod bind {
        use super::*;

        #[test]
        fn binds_impls_without_wrapping() {
            let registry = RegistryBuilder::from_schema(schema_path::schema())
                .bind("a.b", |action| {
                    action
                        .handler(NoopHandler)
                        .dry_run(schema_path::NoopDryRun)
                        .static_slots(crate::slots! { "title": "ok" })
                })
                .build()
                .expect("valid registry");

            assert!(registry.action("a.b").is_some());
        }

        #[test]
        fn arc_handlers_pass_through() {
            let handler: Arc<dyn ActionHandler<()>> = Arc::new(NoopHandler);
            let dry_run: Arc<dyn DryRunHandler<()>> = Arc::new(schema_path::NoopDryRun);

            let result = RegistryBuilder::from_schema(schema_path::schema())
                .bind("a.b", |action| action.handler(handler).dry_run(dry_run))
                .build();

            assert!(result.is_ok());
        }

        #[test]
        fn binding_without_handler_fails_build() {
            let result = RegistryBuilder::<()>::from_schema(schema_path::schema())
                .bind("a.b", |action| {
                    action.static_slots(crate::slots! { "title": "no handler" })
                })
                .build();

            assert!(matches!(result, Err(RegistryError::MissingHandler(id)) if id == "a.b"));
        }
    }

    mod views_and_suggestions {
        use super::*;
        use crate::schema::RegistrySchema;

        fn note_view(id: &str) -> ViewDef {
            ViewDef {
                id: id.to_owned(),
                description: "The note the user has open".to_owned(),
                params: vec![ParamSpec {
                    name: "recordId".to_owned(),
                    description: String::new(),
                    ty: ValueType::String,
                    source: ParamSource::Context,
                    required: true,
                }],
                authz_key: "note.read".to_owned(),
            }
        }

        fn value_point(id: &str, views: &[&str]) -> SuggestionDef {
            SuggestionDef {
                id: id.to_owned(),
                description: "Suggest a title".to_owned(),
                views: views.iter().map(|v| (*v).to_owned()).collect(),
                value: Some(ValueType::String),
                actions: None,
            }
        }

        fn action_point(id: &str, actions: &[&str]) -> SuggestionDef {
            SuggestionDef {
                id: id.to_owned(),
                description: "Suggest a fix".to_owned(),
                views: Vec::new(),
                value: None,
                actions: Some(actions.iter().map(|a| (*a).to_owned()).collect()),
            }
        }

        fn reader() -> impl ViewReader<()> {
            |_: JsonMap, (): ()| async { Ok(serde_json::json!({ "title": "Weekly notes" })) }
        }

        fn schema(views: Vec<ViewDef>, suggestions: Vec<SuggestionDef>) -> RegistrySchema {
            RegistrySchema {
                schema_uri: None,
                spec_version: crate::SPEC_VERSION.to_owned(),
                blocks: vec![confirm_block()],
                actions: vec![action("a.b", false)],
                views,
                suggestions,
                context_params: BTreeMap::new(),
            }
        }

        fn build(
            views: Vec<ViewDef>,
            suggestions: Vec<SuggestionDef>,
            readers: &[&str],
        ) -> Result<Registry<()>, RegistryError> {
            readers
                .iter()
                .fold(
                    RegistryBuilder::from_schema(schema(views, suggestions)),
                    |builder, id| builder.attach_reader(*id, reader()),
                )
                .attach("a.b", Arc::new(NoopHandler), None, None)
                .build()
        }

        #[test]
        fn a_document_with_views_and_suggestions_round_trips_through_the_registry() {
            let document = schema(
                vec![note_view("note.open")],
                vec![
                    value_point("note.title.suggest", &["note.open"]),
                    action_point("note.fix.suggest", &["a.b"]),
                ],
            );

            let registry = build(
                document.views.clone(),
                document.suggestions.clone(),
                &["note.open"],
            )
            .expect("valid registry");

            let mut expected = document;
            // Exported ID-sorted, like actions.
            expected.suggestions.sort_by(|a, b| a.id.cmp(&b.id));
            assert_eq!(registry.schema(), expected);
        }

        #[test]
        fn views_never_appear_in_the_tool_list() {
            let registry = build(vec![note_view("note.open")], vec![], &["note.open"])
                .expect("valid registry");

            let names: Vec<String> = registry.tool_defs().into_iter().map(|t| t.name).collect();

            assert_eq!(names, vec!["a.b".to_owned()]);
        }

        #[test]
        fn a_programmatic_view_and_suggestion_point_build() {
            let registry = Registry::<()>::builder()
                .block(confirm_block())
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .view(note_view("note.open"), reader())
                .suggestion(value_point("note.title.suggest", &["note.open"]))
                .build()
                .expect("valid registry");

            assert!(registry.has_views());
            assert!(registry.suggestion("note.title.suggest").is_some());
        }

        #[test]
        fn an_id_shared_by_an_action_and_a_view_fails_build() {
            let result = build(vec![note_view("a.b")], vec![], &["a.b"]);

            assert!(matches!(result, Err(RegistryError::DuplicateId(id)) if id == "a.b"));
        }

        #[test]
        fn an_id_shared_by_a_view_and_a_suggestion_point_fails_build() {
            let result = build(
                vec![note_view("note.open")],
                vec![value_point("note.open", &[])],
                &["note.open"],
            );

            assert!(matches!(result, Err(RegistryError::DuplicateId(id)) if id == "note.open"));
        }

        #[test]
        fn an_id_shared_by_an_action_and_a_suggestion_point_fails_build() {
            let result = build(vec![], vec![value_point("a.b", &[])], &[]);

            assert!(matches!(result, Err(RegistryError::DuplicateId(id)) if id == "a.b"));
        }

        #[test]
        fn two_suggestion_points_with_one_id_fail_build() {
            let result = build(
                vec![],
                vec![value_point("s.1", &[]), action_point("s.1", &["a.b"])],
                &[],
            );

            assert!(matches!(result, Err(RegistryError::DuplicateId(id)) if id == "s.1"));
        }

        #[test]
        fn a_view_param_that_is_not_context_sourced_fails_build() {
            let mut view = note_view("note.open");
            view.params[0].source = ParamSource::Utterance;

            let result = build(vec![view], vec![], &["note.open"]);

            assert!(matches!(
                result,
                Err(RegistryError::ViewParamNotContext { view, param })
                    if view == "note.open" && param == "recordId"
            ));
        }

        #[test]
        fn a_declared_view_without_a_reader_fails_build() {
            let result = build(vec![note_view("note.open")], vec![], &[]);

            assert!(matches!(result, Err(RegistryError::UnattachedView(id)) if id == "note.open"));
        }

        #[test]
        fn a_reader_for_an_undeclared_view_fails_build() {
            let result = build(vec![], vec![], &["note.open"]);

            assert!(matches!(result, Err(RegistryError::UnknownReader(id)) if id == "note.open"));
        }

        #[test]
        fn a_second_reader_for_one_view_fails_build() {
            let result = build(
                vec![note_view("note.open")],
                vec![],
                &["note.open", "note.open"],
            );

            assert!(matches!(result, Err(RegistryError::DuplicateReader(id)) if id == "note.open"));
        }

        #[test]
        fn a_suggestion_point_naming_an_unregistered_view_fails_build() {
            let result = build(vec![], vec![value_point("s.1", &["no.such"])], &[]);

            assert!(matches!(
                result,
                Err(RegistryError::UnknownSuggestionView { suggestion, view })
                    if suggestion == "s.1" && view == "no.such"
            ));
        }

        #[test]
        fn a_suggestion_point_naming_an_unregistered_action_fails_build() {
            let result = build(vec![], vec![action_point("s.1", &["no.such"])], &[]);

            assert!(matches!(
                result,
                Err(RegistryError::UnknownSuggestionAction { suggestion, action })
                    if suggestion == "s.1" && action == "no.such"
            ));
        }

        #[test]
        fn a_suggestion_point_naming_a_view_as_an_action_fails_build() {
            let result = build(
                vec![note_view("note.open")],
                vec![action_point("s.1", &["note.open"])],
                &["note.open"],
            );

            assert!(matches!(
                result,
                Err(RegistryError::UnknownSuggestionAction { action, .. }) if action == "note.open"
            ));
        }

        #[test]
        fn a_suggestion_point_with_both_value_and_actions_fails_build() {
            let mut point = value_point("s.1", &[]);
            point.actions = Some(vec!["a.b".to_owned()]);

            let result = build(vec![], vec![point], &[]);

            assert!(matches!(result, Err(RegistryError::AmbiguousSuggestion(id)) if id == "s.1"));
        }

        #[test]
        fn a_suggestion_point_with_neither_value_nor_actions_fails_build() {
            let mut point = value_point("s.1", &[]);
            point.value = None;

            let result = build(vec![], vec![point], &[]);

            assert!(matches!(result, Err(RegistryError::AmbiguousSuggestion(id)) if id == "s.1"));
        }

        #[test]
        fn a_suggestion_point_with_an_empty_action_list_fails_build() {
            let result = build(vec![], vec![action_point("s.1", &[])], &[]);

            assert!(
                matches!(result, Err(RegistryError::EmptySuggestionActions(id)) if id == "s.1")
            );
        }

        #[test]
        fn tool_defs_for_lists_only_the_named_actions_in_order() {
            let registry = Registry::<()>::builder()
                .block(confirm_block())
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .action(action("c.d", false), Arc::new(NoopHandler), None, None)
                .build()
                .expect("valid registry");

            let names: Vec<String> = registry
                .tool_defs_for(&["c.d".to_owned(), "no.such".to_owned()])
                .into_iter()
                .map(|tool| tool.name)
                .collect();

            assert_eq!(names, vec!["c.d".to_owned()]);
        }
    }

    mod tool_defs {
        use super::*;

        #[test]
        fn exposes_only_utterance_params() {
            let registry = Registry::<()>::builder()
                .block(confirm_block())
                .action(action("a.b", false), Arc::new(NoopHandler), None, None)
                .build()
                .expect("valid registry");

            let tools = registry.tool_defs();

            let properties = tools[0].parameters["properties"]
                .as_object()
                .expect("object schema");
            assert!(
                properties.contains_key("country") && !properties.contains_key("recordId"),
                "context param leaked into tool schema: {properties:?}"
            );
        }
    }

    mod check_slots {
        use super::*;

        #[test]
        fn rejects_missing_required_slot() {
            let result = confirm_block().check_slots(&JsonMap::new());

            assert!(matches!(
                result,
                Err(ValidationFailure::InvalidSlot { slot, .. }) if slot == "title"
            ));
        }

        #[test]
        fn rejects_unknown_slot() {
            let mut slots = JsonMap::new();
            slots.insert("title".to_owned(), serde_json::json!("ok"));
            slots.insert("bogus".to_owned(), serde_json::json!(1));

            let result = confirm_block().check_slots(&slots);

            assert!(matches!(
                result,
                Err(ValidationFailure::InvalidSlot { slot, .. }) if slot == "bogus"
            ));
        }
    }
}
