# cleverhans-llm-anthropic

`LlmProvider` implementation over the Anthropic Messages API (streaming) for
[CleverHans](https://github.com/2commits/cleverhans). Usually consumed through
the [`cleverhans`](https://crates.io/crates/cleverhans) facade's `anthropic`
feature, whose `llm::from_env()` bootstraps from `ANTHROPIC_API_KEY` (+
optional `ANTHROPIC_MODEL`, `ANTHROPIC_TIMEOUT_SECS`,
`ANTHROPIC_IDLE_TIMEOUT_SECS`).

`AnthropicConfig::new(api_key)` with public `model` / `base_url` /
`max_tokens` / `timeouts` fields for direct construction (gateways, custom
endpoints).

Timeouts (`AnthropicConfig::timeouts`): a connect timeout (10 s), a deadline
for the whole completion from the request until the answer ends (60 s,
`ANTHROPIC_TIMEOUT_SECS`) and an idle timeout between two pieces of a
streamed answer (30 s, `ANTHROPIC_IDLE_TIMEOUT_SECS`). The env vars take a
positive whole number of seconds. A timeout that fires returns
`LlmError::Timeout`, which names the timeout and its length.
