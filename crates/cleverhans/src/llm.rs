//! Provider bootstrap — from the environment ([`from_env`]) or from a
//! declarative spec ([`LlmSpec`]/[`build_llm`], the config-document encoding
//! shared by the FFI bindings and the standalone service).

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
use std::num::NonZeroU64;
use std::sync::Arc;
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
use std::time::Duration;

use cleverhans_core::seams::LlmProvider;
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
use cleverhans_core::timeouts::LlmTimeouts;

/// No usable provider configuration in the environment, or an unusable
/// value in it.
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct FromEnvError(FromEnvErrorKind);

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
#[derive(Debug, thiserror::Error)]
enum FromEnvErrorKind {
    /// None of the env vars the enabled features accept is set.
    #[error("no LLM provider configured: set {0}")]
    Missing(&'static str),
    /// A timeout env var is not a positive whole number of seconds.
    #[error("{name} must be a positive whole number of seconds, got `{value}`")]
    InvalidTimeout {
        /// The env var.
        name: &'static str,
        /// Its value.
        value: String,
    },
}

/// The deadline and idle timeout, in seconds, that override the provider
/// defaults when set. The connect timeout keeps its default.
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn timeouts(
    timeout_secs: Option<NonZeroU64>,
    idle_timeout_secs: Option<NonZeroU64>,
) -> LlmTimeouts {
    let mut timeouts = LlmTimeouts::default();
    if let Some(secs) = timeout_secs {
        timeouts.deadline = Duration::from_secs(secs.get());
    }
    if let Some(secs) = idle_timeout_secs {
        timeouts.idle = Duration::from_secs(secs.get());
    }
    timeouts
}

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn timeout_secs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    deserializer.deserialize_option(PositiveSecs("timeout_secs"))
}

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn idle_timeout_secs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    deserializer.deserialize_option(PositiveSecs("idle_timeout_secs"))
}

/// An optional timeout in whole seconds. Anything but a positive integer
/// (or null) is refused with a message that names the field.
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
struct PositiveSecs(&'static str);

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
impl<'de> serde::de::Visitor<'de> for PositiveSecs {
    type Value = Option<NonZeroU64>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "`{}` as a positive whole number of seconds",
            self.0
        )
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        NonZeroU64::new(value)
            .map(Some)
            .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Unsigned(value), &self))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
        u64::try_from(value)
            .ok()
            .and_then(NonZeroU64::new)
            .map(Some)
            .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Signed(value), &self))
    }
}

/// Reads `<prefix>_TIMEOUT_SECS` and `<prefix>_IDLE_TIMEOUT_SECS`.
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn timeouts_from_env(
    timeout_name: &'static str,
    idle_timeout_name: &'static str,
) -> Result<LlmTimeouts, FromEnvError> {
    Ok(timeouts(
        secs_from_env(timeout_name)?,
        secs_from_env(idle_timeout_name)?,
    ))
}

/// An unset variable is `None`; a set one must be a positive whole number
/// of seconds (ASCII digits only).
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn secs_from_env(name: &'static str) -> Result<Option<NonZeroU64>, FromEnvError> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(value)) => {
            Err(invalid_timeout(name, value.to_string_lossy().into_owned()))
        }
        Ok(value) => parse_secs(&value)
            .map(Some)
            .ok_or_else(|| invalid_timeout(name, value)),
    }
}

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn parse_secs(value: &str) -> Option<NonZeroU64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
fn invalid_timeout(name: &'static str, value: String) -> FromEnvError {
    FromEnvError(FromEnvErrorKind::InvalidTimeout { name, value })
}

/// Declarative LLM provider selection, deserialized from a host config
/// object (`{"provider": "anthropic" | "ollama" | "openai" | "scripted",
/// ...}`). Each variant exists only when its feature is enabled; `scripted`
/// (feature `test-util`) powers conformance and smoke tests without an API
/// key. The HTTP providers take two optional timeouts in whole seconds,
/// `timeout_secs` (deadline of a whole completion, default 60) and
/// `idle_timeout_secs` (longest wait for the next piece of a streamed
/// answer, default 30); zero is refused.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum LlmSpec {
    /// Anthropic Messages API (feature `anthropic`).
    #[cfg(feature = "anthropic")]
    Anthropic {
        /// API key — the agent's only credential (spec §12.1).
        api_key: String,
        /// Model ID override.
        #[serde(default)]
        model: Option<String>,
        /// Deadline of a whole completion in seconds (default 60).
        #[serde(default, deserialize_with = "timeout_secs")]
        timeout_secs: Option<NonZeroU64>,
        /// Idle timeout of a streamed answer in seconds (default 30).
        #[serde(default, deserialize_with = "idle_timeout_secs")]
        idle_timeout_secs: Option<NonZeroU64>,
    },
    /// Local Ollama daemon, zero egress (feature `ollama`).
    #[cfg(feature = "ollama")]
    Ollama {
        /// Model name known to the daemon.
        model: String,
        /// Daemon origin override.
        #[serde(default)]
        base_url: Option<String>,
        /// Deadline of a whole completion in seconds (default 60).
        #[serde(default, deserialize_with = "timeout_secs")]
        timeout_secs: Option<NonZeroU64>,
        /// Idle timeout of a streamed answer in seconds (default 30).
        #[serde(default, deserialize_with = "idle_timeout_secs")]
        idle_timeout_secs: Option<NonZeroU64>,
    },
    /// OpenAI-compatible Chat Completions server — vLLM, SGLang, NIM,
    /// Ollama's `/v1`, hosted compatible APIs (feature `openai`). Tagged
    /// `"openai"`, not `"open_ai"`.
    #[cfg(feature = "openai")]
    #[serde(rename = "openai")]
    OpenAi {
        /// Model name as the server knows it.
        model: String,
        /// API base including the version path, e.g.
        /// `http://localhost:8000/v1`. Required: no default server.
        base_url: String,
        /// Bearer key; local servers often need none.
        #[serde(default)]
        api_key: Option<String>,
        /// Deadline of a whole completion in seconds (default 60).
        #[serde(default, deserialize_with = "timeout_secs")]
        timeout_secs: Option<NonZeroU64>,
        /// Idle timeout of a streamed answer in seconds (default 30).
        #[serde(default, deserialize_with = "idle_timeout_secs")]
        idle_timeout_secs: Option<NonZeroU64>,
    },
    /// Deterministic scripted output (feature `test-util`): one item list
    /// per LLM invocation, same encoding as the conformance vector format.
    #[cfg(feature = "test-util")]
    Scripted {
        /// The scripted turns.
        script: Vec<Vec<cleverhans_core::declarative::LlmItem>>,
    },
}

/// Builds a provider from a spec.
#[must_use]
pub fn build_llm(spec: LlmSpec) -> Arc<dyn LlmProvider> {
    match spec {
        #[cfg(feature = "anthropic")]
        LlmSpec::Anthropic {
            api_key,
            model,
            timeout_secs,
            idle_timeout_secs,
        } => {
            let mut config = cleverhans_llm_anthropic::AnthropicConfig::new(api_key);
            if let Some(model) = model {
                config.model = model;
            }
            config.timeouts = timeouts(timeout_secs, idle_timeout_secs);
            Arc::new(cleverhans_llm_anthropic::AnthropicProvider::new(config))
        }
        #[cfg(feature = "ollama")]
        LlmSpec::Ollama {
            model,
            base_url,
            timeout_secs,
            idle_timeout_secs,
        } => {
            let mut config = cleverhans_llm_ollama::OllamaConfig::new(model);
            if let Some(base_url) = base_url {
                config.base_url = base_url;
            }
            config.timeouts = timeouts(timeout_secs, idle_timeout_secs);
            Arc::new(cleverhans_llm_ollama::OllamaProvider::new(config))
        }
        #[cfg(feature = "openai")]
        LlmSpec::OpenAi {
            model,
            base_url,
            api_key,
            timeout_secs,
            idle_timeout_secs,
        } => {
            let mut config = cleverhans_llm_openai::OpenAiConfig::new(base_url, model);
            config.api_key = api_key;
            config.timeouts = timeouts(timeout_secs, idle_timeout_secs);
            Arc::new(cleverhans_llm_openai::OpenAiProvider::new(config))
        }
        #[cfg(feature = "test-util")]
        LlmSpec::Scripted { script } => Arc::new(cleverhans_core::test_util::ScriptedLlm::new(
            script
                .into_iter()
                .map(|turn| turn.into_iter().map(Into::into).collect::<Vec<_>>()),
        )),
    }
}

/// Picks an [`LlmProvider`] from the environment, first match wins:
///
/// 1. `OLLAMA_MODEL` (feature `ollama`) — local daemon, zero egress
/// 2. `OPENAI_BASE_URL` and `OPENAI_MODEL`, both set (feature `openai`) —
///    an OpenAI-compatible server such as vLLM, with `OPENAI_API_KEY`
///    optionally sent as a bearer key. `OPENAI_API_KEY` alone never selects
///    this provider: there is no default server.
/// 3. `ANTHROPIC_API_KEY` (feature `anthropic`), with `ANTHROPIC_MODEL`
///    optionally overriding the default model
///
/// The chosen provider also reads two optional timeouts in whole seconds:
/// `<PROVIDER>_TIMEOUT_SECS`, the deadline of a whole completion (default
/// 60), and `<PROVIDER>_IDLE_TIMEOUT_SECS`, the longest wait for the next
/// piece of a streamed answer (default 30) — `OLLAMA_`, `OPENAI_` or
/// `ANTHROPIC_`.
///
/// # Errors
///
/// [`FromEnvError`] naming the env vars the enabled features accept, when
/// none of them is set, or naming a timeout env var of the chosen provider
/// whose value is not a positive whole number.
#[cfg(any(feature = "anthropic", feature = "ollama", feature = "openai"))]
pub fn from_env() -> Result<Arc<dyn LlmProvider>, FromEnvError> {
    #[cfg(feature = "ollama")]
    if let Ok(model) = std::env::var("OLLAMA_MODEL") {
        let mut config = cleverhans_llm_ollama::OllamaConfig::new(model);
        config.timeouts = timeouts_from_env("OLLAMA_TIMEOUT_SECS", "OLLAMA_IDLE_TIMEOUT_SECS")?;
        tracing::info!(
            provider = "ollama",
            model = config.model.as_str(),
            "llm from env"
        );
        return Ok(Arc::new(cleverhans_llm_ollama::OllamaProvider::new(config)));
    }
    #[cfg(feature = "openai")]
    if let (Ok(base_url), Ok(model)) = (
        std::env::var("OPENAI_BASE_URL"),
        std::env::var("OPENAI_MODEL"),
    ) {
        tracing::info!(provider = "openai", model = model.as_str(), "llm from env");
        let mut config = cleverhans_llm_openai::OpenAiConfig::new(base_url, model);
        config.api_key = std::env::var("OPENAI_API_KEY").ok();
        config.timeouts = timeouts_from_env("OPENAI_TIMEOUT_SECS", "OPENAI_IDLE_TIMEOUT_SECS")?;
        return Ok(Arc::new(cleverhans_llm_openai::OpenAiProvider::new(config)));
    }
    #[cfg(feature = "anthropic")]
    if let Ok(api_key) = std::env::var("ANTHROPIC_API_KEY") {
        let mut config = cleverhans_llm_anthropic::AnthropicConfig::new(api_key);
        if let Ok(model) = std::env::var("ANTHROPIC_MODEL") {
            config.model = model;
        }
        config.timeouts =
            timeouts_from_env("ANTHROPIC_TIMEOUT_SECS", "ANTHROPIC_IDLE_TIMEOUT_SECS")?;
        tracing::info!(
            provider = "anthropic",
            model = config.model.as_str(),
            "llm from env"
        );
        return Ok(Arc::new(cleverhans_llm_anthropic::AnthropicProvider::new(
            config,
        )));
    }
    Err(FromEnvError(FromEnvErrorKind::Missing(
        match (
            cfg!(feature = "ollama"),
            cfg!(feature = "openai"),
            cfg!(feature = "anthropic"),
        ) {
            (true, true, true) => {
                "OLLAMA_MODEL, OPENAI_BASE_URL + OPENAI_MODEL, or ANTHROPIC_API_KEY"
            }
            (true, true, false) => "OLLAMA_MODEL or OPENAI_BASE_URL + OPENAI_MODEL",
            (true, false, true) => "OLLAMA_MODEL or ANTHROPIC_API_KEY",
            (true, false, false) => "OLLAMA_MODEL",
            (false, true, true) => "OPENAI_BASE_URL + OPENAI_MODEL or ANTHROPIC_API_KEY",
            (false, true, false) => "OPENAI_BASE_URL + OPENAI_MODEL",
            (false, false, _) => "ANTHROPIC_API_KEY",
        },
    )))
}

#[cfg(all(test, feature = "openai"))]
mod tests {
    use serde_json::json;

    use super::*;

    mod openai_spec {
        use super::*;

        #[test]
        fn deserializes_from_the_openai_tag() {
            let spec: LlmSpec = serde_json::from_value(json!({
                "provider": "openai",
                "model": "Qwen/Qwen3-32B",
                "base_url": "http://localhost:8000/v1",
            }))
            .expect("valid spec");

            assert!(matches!(
                spec,
                LlmSpec::OpenAi { ref model, ref base_url, api_key: None, .. }
                    if model == "Qwen/Qwen3-32B" && base_url == "http://localhost:8000/v1"
            ));
        }

        #[test]
        fn carries_an_optional_api_key() {
            let spec: LlmSpec = serde_json::from_value(json!({
                "provider": "openai",
                "model": "m",
                "base_url": "https://llm.internal/v1",
                "api_key": "sk-local",
            }))
            .expect("valid spec");

            assert!(
                matches!(spec, LlmSpec::OpenAi { api_key: Some(ref key), .. } if key == "sk-local")
            );
        }

        #[test]
        fn requires_a_base_url_and_rejects_the_snake_case_tag() {
            let no_base_url =
                serde_json::from_value::<LlmSpec>(json!({"provider": "openai", "model": "m"}));
            let snake_case = serde_json::from_value::<LlmSpec>(json!({
                "provider": "open_ai", "model": "m", "base_url": "http://localhost:8000/v1",
            }));

            assert!(no_base_url.is_err());
            assert!(snake_case.is_err());
        }

        #[test]
        fn builds_a_provider_without_network() {
            let _provider = build_llm(LlmSpec::OpenAi {
                model: "m".to_owned(),
                base_url: "http://localhost:8000/v1".to_owned(),
                api_key: None,
                timeout_secs: None,
                idle_timeout_secs: None,
            });
        }

        #[test]
        fn carries_optional_timeouts_in_seconds() {
            let spec: LlmSpec = serde_json::from_value(json!({
                "provider": "openai",
                "model": "m",
                "base_url": "http://localhost:8000/v1",
                "timeout_secs": 45,
                "idle_timeout_secs": 10,
            }))
            .expect("valid spec");

            assert!(matches!(
                spec,
                LlmSpec::OpenAi { timeout_secs: Some(t), idle_timeout_secs: Some(i), .. }
                    if t.get() == 45 && i.get() == 10
            ));
        }

        #[test]
        fn a_null_timeout_keeps_the_default() {
            let spec: LlmSpec = serde_json::from_value(json!({
                "provider": "openai",
                "model": "m",
                "base_url": "http://localhost:8000/v1",
                "timeout_secs": null,
            }))
            .expect("valid spec");

            assert!(matches!(
                spec,
                LlmSpec::OpenAi {
                    timeout_secs: None,
                    idle_timeout_secs: None,
                    ..
                }
            ));
        }

        #[test]
        fn refuses_a_timeout_that_is_not_a_positive_whole_number() {
            for bad in [json!(0), json!(-5), json!(1.5), json!("30")] {
                for field in ["timeout_secs", "idle_timeout_secs"] {
                    let mut spec = json!({
                        "provider": "openai",
                        "model": "m",
                        "base_url": "http://localhost:8000/v1",
                    });
                    spec[field] = bad.clone();

                    let err = serde_json::from_value::<LlmSpec>(spec)
                        .expect_err(&format!("{field} = {bad} was accepted"));

                    assert!(
                        err.to_string()
                            .contains(&format!("`{field}` as a positive whole number of seconds")),
                        "got {err}"
                    );
                }
            }
        }
    }

    mod timeouts {
        use super::*;

        #[test]
        fn unset_values_keep_the_defaults() {
            assert_eq!(timeouts(None, None), LlmTimeouts::default());
        }

        #[test]
        fn set_values_override_deadline_and_idle_only() {
            let timeouts = timeouts(NonZeroU64::new(90), NonZeroU64::new(15));

            assert_eq!(timeouts.deadline, Duration::from_secs(90));
            assert_eq!(timeouts.idle, Duration::from_secs(15));
            assert_eq!(timeouts.connect, LlmTimeouts::default().connect);
        }

        #[test]
        fn env_values_must_be_positive_whole_numbers() {
            for good in ["1", "60", "007"] {
                assert!(parse_secs(good).is_some(), "{good} was refused");
            }
            for bad in [
                "",
                "0",
                "00",
                "-5",
                "+5",
                "1.5",
                " 30",
                "30s",
                "abc",
                "99999999999999999999",
            ] {
                assert!(parse_secs(bad).is_none(), "{bad:?} was accepted");
            }
        }

        #[test]
        fn the_error_names_the_variable_and_its_value() {
            let err = invalid_timeout("OPENAI_TIMEOUT_SECS", "0".to_owned());

            assert_eq!(
                err.to_string(),
                "OPENAI_TIMEOUT_SECS must be a positive whole number of seconds, got `0`"
            );
        }
    }
}
