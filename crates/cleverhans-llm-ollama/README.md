# cleverhans-llm-ollama

`LlmProvider` implementation over a local Ollama daemon for
[CleverHans](https://github.com/2commits/cleverhans) — zero egress, no API
key. Usually consumed through the
[`cleverhans`](https://crates.io/crates/cleverhans) facade's `ollama`
feature, whose `llm::from_env()` bootstraps from `OLLAMA_MODEL` (+ optional
`OLLAMA_TIMEOUT_SECS`, `OLLAMA_IDLE_TIMEOUT_SECS`). `from_env` always talks
to the daemon on `http://localhost:11434`; set `OllamaConfig::base_url`, or
`base_url` in the `llm` spec, for another origin.

Timeouts (`OllamaConfig::timeouts`): a connect timeout (10 s), a deadline
for the whole completion from the request until the answer ends (60 s,
`OLLAMA_TIMEOUT_SECS`) and an idle timeout between two pieces of a streamed
answer (30 s, `OLLAMA_IDLE_TIMEOUT_SECS`). The env vars take a positive
whole number of seconds. A timeout that fires returns `LlmError::Timeout`,
which names the timeout and its length. A local model on slow hardware may
need a longer deadline.
