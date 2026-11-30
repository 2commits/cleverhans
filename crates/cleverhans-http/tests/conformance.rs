//! Runs the binding-layer vectors of `spec/vectors/cases/` through the
//! HTTP and NDJSON binding, one request per frame (the mapping is
//! documented in `spec/vectors/README.md`, "Binding layer"). A vector
//! marked `"bindings": {"http": "skip"}` is reported as skipped, with its
//! reason.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use cleverhans_conformance::fixture::Layer;
use cleverhans_conformance::{BindingDriver, Fixture, Vector, VectorPrincipal, run_binding_vector};
use cleverhans_core::agent::Agent;
use cleverhans_http::{HttpBinding, NDJSON, PrincipalExtractor};

/// Why a vector cannot map onto this binding. Every vector marked
/// `"http": "skip"` must have an entry, and every entry must be marked.
const SKIPPED: &[(&str, &str)] = &[(
    "unknown_type_before_init_ignored",
    "a session opens only with a request whose body is an Init: the message of an unknown \
     type before it has no session to be ignored in, and is answered with init_required",
)];

/// A message of a type no binding knows: ignored by an open session
/// (spec §13), so asking with it changes nothing.
const PROBE: &str = r#"{"type":"conformance_probe"}"#;

struct VectorUser;

impl PrincipalExtractor<VectorPrincipal> for VectorUser {
    fn extract(&self, _: &HeaderMap) -> Result<VectorPrincipal, StatusCode> {
        Ok(VectorPrincipal)
    }
}

/// Where the vector's session stands.
enum Stage {
    /// No session yet: the next frame goes to `POST /sessions`.
    Opening,
    /// The session is open under this ID.
    Open(String),
    /// The session ended (a non-recoverable error, or `404`); later frames
    /// have no session to go to and get no answer.
    Ended,
}

struct HttpDriver {
    router: Router,
    stage: Stage,
}

impl HttpDriver {
    fn new(agent: Arc<Agent<VectorPrincipal>>) -> Self {
        Self {
            router: HttpBinding::new(agent, Arc::new(VectorUser), |_: &VectorPrincipal| {
                "vector-user".to_owned()
            })
            .router("/agent"),
            stage: Stage::Opening,
        }
    }

    async fn post(
        &self,
        path: &str,
        body: &str,
    ) -> Result<(StatusCode, Option<String>, String), String> {
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .map_err(|err| err.to_string())?;
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .map_err(|err| err.to_string())?;
        let status = response.status();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|err| err.to_string())?
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).map_err(|err| err.to_string())?;
        Ok((status, content_type, text))
    }
}

fn is_unrecoverable(error: &Value) -> bool {
    error["type"] == json!("error") && error["recoverable"] == json!(false)
}

#[async_trait]
impl BindingDriver for HttpDriver {
    async fn send_frame(&mut self, frame: &str) -> Result<Vec<String>, String> {
        match &self.stage {
            Stage::Ended => Ok(Vec::new()),
            Stage::Opening => {
                let (status, _, body) = self.post("/agent/sessions", frame).await?;
                match status {
                    StatusCode::CREATED => {
                        let created: Value =
                            serde_json::from_str(&body).map_err(|err| err.to_string())?;
                        let id = created["session_id"]
                            .as_str()
                            .ok_or("201 without a session_id")?;
                        self.stage = Stage::Open(id.to_owned());
                        Ok(Vec::new())
                    }
                    StatusCode::BAD_REQUEST => {
                        let error: Value =
                            serde_json::from_str(&body).map_err(|err| err.to_string())?;
                        if is_unrecoverable(&error) {
                            self.stage = Stage::Ended;
                        }
                        Ok(vec![body])
                    }
                    other => Err(format!("create answered {other}")),
                }
            }
            Stage::Open(id) => {
                let path = format!("/agent/sessions/{id}/events");
                let (status, content_type, body) = self.post(&path, frame).await?;
                match status {
                    StatusCode::OK => {
                        if content_type.as_deref() != Some(NDJSON) {
                            return Err(format!("200 with content type {content_type:?}"));
                        }
                        let lines: Vec<String> = body.lines().map(str::to_owned).collect();
                        for line in &lines {
                            let message: Value =
                                serde_json::from_str(line).map_err(|err| err.to_string())?;
                            if is_unrecoverable(&message) {
                                self.stage = Stage::Ended;
                            }
                        }
                        Ok(lines)
                    }
                    StatusCode::NOT_FOUND => {
                        self.stage = Stage::Ended;
                        Ok(Vec::new())
                    }
                    other => Err(format!("send answered {other}")),
                }
            }
        }
    }

    /// Asks the binding itself: an open session answers the probe with
    /// `200`, an ended one with `404`.
    async fn session_ended(&mut self) -> Result<bool, String> {
        let id = match &self.stage {
            Stage::Opening => return Ok(false),
            Stage::Ended => None,
            Stage::Open(id) => Some(id.clone()),
        };
        let Some(id) = id else {
            return Ok(true);
        };
        let (status, _, body) = self
            .post(&format!("/agent/sessions/{id}/events"), PROBE)
            .await?;
        match status {
            StatusCode::OK if body.is_empty() => Ok(false),
            StatusCode::NOT_FOUND => Ok(true),
            other => Err(format!("probe answered {other} {body:?}")),
        }
    }
}

fn load<T: serde::de::DeserializeOwned>(sub: &str) -> Vec<(String, T)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../spec/vectors/{sub}"));
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_stem()
                .expect("file stem")
                .to_string_lossy()
                .into_owned();
            let json = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
            let value = serde_json::from_str(&json)
                .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()));
            (name, value)
        })
        .collect()
}

#[tokio::test]
async fn every_binding_vector_passes_over_http() {
    let fixtures: BTreeMap<String, Fixture> = load::<Fixture>("fixtures")
        .into_iter()
        .map(|(_, fixture)| (fixture.name.clone(), fixture))
        .collect();
    let vectors: Vec<(String, Vector)> = load::<Vector>("cases")
        .into_iter()
        .filter(|(_, vector)| vector.layer == Layer::Binding)
        .collect();
    assert!(!vectors.is_empty(), "no binding vectors found");

    let mut report = Vec::new();
    let mut failures = 0usize;
    let mut ran = 0usize;
    for (file, vector) in &vectors {
        let marked = vector.bindings.get("http").is_some_and(|d| d == "skip");
        let reason = SKIPPED
            .iter()
            .find(|(name, _)| name == file)
            .map(|(_, reason)| *reason);
        match (marked, reason) {
            (true, Some(reason)) => {
                report.push(format!("[SKIP] {file}: {reason}"));
                continue;
            }
            (true, None) => panic!("{file} is marked http: skip without a reason in SKIPPED"),
            (false, Some(_)) => panic!("{file} has a reason in SKIPPED but is not marked"),
            (false, None) => {}
        }
        let fixture = fixtures
            .get(&vector.fixture)
            .unwrap_or_else(|| panic!("{file} names unknown fixture {}", vector.fixture));
        ran += 1;
        match run_binding_vector(fixture, vector, HttpDriver::new).await {
            Ok(()) => report.push(format!("[PASS] {file}")),
            Err(err) => {
                failures += 1;
                report.push(format!("[FAIL] {file}: {err}"));
            }
        }
    }
    println!("{}", report.join("\n"));
    assert!(
        failures == 0,
        "{failures}/{ran} binding vectors failed over HTTP:\n{}",
        report.join("\n")
    );
    assert!(ran > 0, "every binding vector was skipped");
}
