//! Drives one vector against the reference implementation.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use cleverhans_core::agent::Agent;
use cleverhans_core::envelope::ClientEvent;
use cleverhans_ws_core::FramePump;

use crate::fixture::{
    Fixture, Frame, Layer, ReadLog, ScriptedAgent, Step, Vector, VectorPrincipal, build_agent,
};
use crate::matcher::{Bindings, match_events, substitute};

/// Runs a vector; `Err` carries a report naming the failing step.
///
/// # Errors
///
/// Any expectation mismatch, decode failure, or execution-log divergence.
pub async fn run_vector(fixture: &Fixture, vector: &Vector) -> Result<(), String> {
    let step_result = match vector.layer {
        Layer::Agent => run_agent_layer(fixture, vector).await,
        Layer::Binding => run_binding_layer(fixture, vector).await,
    };
    step_result.map_err(|err| format!("vector `{}`: {err}", vector.name))
}

/// Drops non-normative events before matching: `done: false` chat deltas
/// (spec §6.3 — delta count is implementation detail) and any
/// vector-ignored types.
pub(crate) fn normalize(events: Vec<Value>, vector: &Vector) -> Vec<Value> {
    events
        .into_iter()
        .filter(|event| {
            let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
            if vector.ignore_types.iter().any(|ignored| ignored == ty) {
                return false;
            }
            vector.keep_deltas
                || !(ty == "chat_message" && event.get("done") == Some(&Value::Bool(false)))
        })
        .collect()
}

async fn run_agent_layer(fixture: &Fixture, vector: &Vector) -> Result<(), String> {
    let scripted = build_agent(fixture, vector);
    let agent = &scripted.agent;
    let mut session = cleverhans_core::agent::Session::new(VectorPrincipal);
    let mut bindings = Bindings::default();
    let mut buffer: Vec<Value> = Vec::new();

    for (index, step) in vector.steps.iter().enumerate() {
        match step {
            Step::Send(payload) => {
                let payload = substitute(payload, &bindings);
                let event: ClientEvent = serde_json::from_value(payload.clone())
                    .map_err(|err| format!("step {index}: send is not a ClientEvent: {err}"))?;
                let emitted = agent.handle(&mut session, event).await;
                for server_event in emitted {
                    buffer.push(
                        serde_json::to_value(&server_event)
                            .map_err(|err| format!("step {index}: encode: {err}"))?,
                    );
                }
            }
            Step::Expect(expected) => {
                let actual = normalize(std::mem::take(&mut buffer), vector);
                match_events(expected, &actual, &mut bindings)
                    .map_err(|err| format!("step {index}: {err}"))?;
            }
        }
    }
    if !normalize(std::mem::take(&mut buffer), vector).is_empty() {
        return Err("trailing events after the last expect".to_owned());
    }
    check_seams(vector, &scripted)
}

/// The transport a binding-layer vector runs over (`spec/vectors/README.md`,
/// "Binding layer"). The reference runner drives the frame pump directly; a
/// binding's own test suite implements this over its transport — the HTTP +
/// NDJSON binding maps each frame to one request — and runs the same
/// vectors with [`run_binding_vector`].
#[async_trait]
pub trait BindingDriver: Send {
    /// Delivers one frame, verbatim, and returns the server messages the
    /// binding answered it with, as JSON text, in order. A frame sent after
    /// the session ended is answered with none.
    ///
    /// # Errors
    ///
    /// A transport failure or an answer the binding's rules do not allow.
    async fn send_frame(&mut self, frame: &str) -> Result<Vec<String>, String>;

    /// Whether the session has ended (spec §6.3) by now.
    ///
    /// # Errors
    ///
    /// A transport failure.
    async fn session_ended(&mut self) -> Result<bool, String>;
}

/// [`BindingDriver`] over the frame pump itself.
struct PumpDriver {
    agent: Arc<Agent<VectorPrincipal>>,
    pump: FramePump<VectorPrincipal>,
}

#[async_trait]
impl BindingDriver for PumpDriver {
    async fn send_frame(&mut self, frame: &str) -> Result<Vec<String>, String> {
        let mut answers = Vec::new();
        self.pump
            .handle_frame(&self.agent, frame, &mut |json: String| {
                answers.push(json);
                true
            })
            .await;
        Ok(answers)
    }

    async fn session_ended(&mut self) -> Result<bool, String> {
        Ok(self.pump.is_closed())
    }
}

/// Runs a binding-layer vector over the transport `connect` builds around
/// the vector's scripted agent; `Err` carries a report naming the failing
/// check.
///
/// # Errors
///
/// The vector is not a binding-layer vector, the transport failed, or an
/// expectation does not hold.
pub async fn run_binding_vector<D, F>(
    fixture: &Fixture,
    vector: &Vector,
    connect: F,
) -> Result<(), String>
where
    D: BindingDriver,
    F: FnOnce(Arc<Agent<VectorPrincipal>>) -> D,
{
    let result = if vector.layer == Layer::Binding {
        run_binding_layer_over(fixture, vector, connect).await
    } else {
        Err("not a binding-layer vector".to_owned())
    };
    result.map_err(|err| format!("vector `{}`: {err}", vector.name))
}

async fn run_binding_layer(fixture: &Fixture, vector: &Vector) -> Result<(), String> {
    // Drive the same per-frame state machine the FFI bindings use;
    // run_session is a thin loop over it (covered by ws-core's own tests).
    run_binding_layer_over(fixture, vector, |agent| PumpDriver {
        agent,
        pump: FramePump::new(VectorPrincipal),
    })
    .await
}

async fn run_binding_layer_over<D, F>(
    fixture: &Fixture,
    vector: &Vector,
    connect: F,
) -> Result<(), String>
where
    D: BindingDriver,
    F: FnOnce(Arc<Agent<VectorPrincipal>>) -> D,
{
    let scripted = build_agent(fixture, vector);
    let mut driver = connect(Arc::clone(&scripted.agent));
    let mut raw_events: Vec<String> = Vec::new();
    for (index, frame) in vector.frames.iter().enumerate() {
        let frame = match frame {
            Frame::Json(value) => value.to_string(),
            Frame::Raw(raw) => raw.clone(),
        };
        // Frames after the end are still fed: a closed session must answer
        // none of them (spec §6.3), and the exact `expect` list proves it.
        let answers = driver
            .send_frame(&frame)
            .await
            .map_err(|err| format!("frame {index}: {err}"))?;
        raw_events.extend(answers);
    }
    let closed = driver.session_ended().await?;
    if vector.expect_close != closed {
        return Err(format!(
            "expect_close: expected closed = {}, session closed = {closed}",
            vector.expect_close,
        ));
    }
    let mut actual = Vec::new();
    for json in raw_events {
        actual
            .push(serde_json::from_str(&json).map_err(|err| format!("outbound not JSON: {err}"))?);
    }

    let actual = normalize(actual, vector);
    let mut bindings = Bindings::default();
    match_events(&vector.expect, &actual, &mut bindings)?;
    check_seams(vector, &scripted)
}

/// The checks after the last step: the model script, `expect_llm`,
/// `view_reads` and `executions`.
fn check_seams(vector: &Vector, scripted: &ScriptedAgent) -> Result<(), String> {
    scripted.llm.check(vector.expect_llm.as_deref())?;
    check_reads(vector, &scripted.reads)?;
    check_executions(vector, &scripted.executions)
}

fn check_reads(vector: &Vector, log: &ReadLog) -> Result<(), String> {
    let Some(expected) = &vector.view_reads else {
        return Ok(());
    };
    let actual = log.lock().expect("read log lock").clone();
    if *expected == actual {
        Ok(())
    } else {
        Err(format!(
            "view_reads diverge: expected {expected:?}, got {actual:?}"
        ))
    }
}

fn check_executions(vector: &Vector, log: &crate::fixture::ExecutionLog) -> Result<(), String> {
    let Some(expected) = &vector.executions else {
        return Ok(());
    };
    let actual = log.lock().expect("execution log lock").clone();
    if *expected == actual {
        Ok(())
    } else {
        Err(format!(
            "executions diverge: expected {expected:?}, got {actual:?}"
        ))
    }
}
