use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub struct SocketRequest {
    pub verb: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Deserialize)]
pub struct AuthPayload {
    pub user: String,
    #[serde(default)]
    pub service: String,
    #[serde(default = "default_true")]
    pub flash_capable: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct PrewarmPayload {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EnrollPayload {
    pub user: String,
    #[serde(default = "default_captures")]
    pub captures: usize,
}

fn default_captures() -> usize {
    5
}

#[derive(Debug, Deserialize)]
pub struct UserPayload {
    pub user: String,
}

#[derive(Debug, Deserialize)]
pub struct SetAttentionPayload {
    pub user: String,
    pub require_attention: bool,
}

#[derive(Debug, Deserialize)]
pub struct SetIrPayload {
    pub user: String,
    pub use_ir: bool,
}

#[derive(Debug, Deserialize)]
pub struct LockStatePayload {
    pub locked: bool,
}

#[derive(Debug, Deserialize)]
pub struct DisplayReadyPayload {
    pub ready: bool,
}

#[derive(Debug, Deserialize)]
pub struct SkipNextAuthPayload {
    pub user: String,
    #[serde(default = "default_skip_ttl_ms")]
    pub ttl_ms: u64,
}

fn default_skip_ttl_ms() -> u64 {
    2000
}

#[derive(Debug, Deserialize)]
pub struct FlashAckPayload {
    pub challenge_id: u64,
    pub step_idx: usize,
    #[serde(default)]
    #[allow(dead_code)]
    pub ts_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct AuthSuccessPayload {
    pub outcome: &'static str,
    pub user: String,
    pub similarity: f32,
    pub pad_score: f32,
    pub flash_verified: bool,
    pub frames: usize,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuthFailurePayload {
    pub outcome: &'static str,
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pad_score: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pad_threshold: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<usize>,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ApiResponse<T: Serialize> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<T>,
}

impl<T: Serialize> ApiResponse<T> {
    pub fn success(payload: T) -> Self {
        Self {
            ok: true,
            error: None,
            payload: Some(payload),
        }
    }

    pub fn failure_with_payload(error: impl Into<String>, payload: T) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
            payload: Some(payload),
        }
    }
}

pub fn error_json(err: &str) -> String {
    serde_json::to_string(&ApiResponse::<Value> {
        ok: false,
        error: Some(err.to_string()),
        payload: None,
    })
    .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialization_error\"}".to_string())
}

pub fn ok_json<T: Serialize>(payload: T) -> String {
    serde_json::to_string(&ApiResponse::success(payload))
        .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialization_error\"}".to_string())
}

#[derive(Debug, Serialize)]
struct UiStateEvent<'a> {
    event: &'static str,
    state: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

pub fn ui_state_event_detail(state: &str, detail: Option<&str>) -> String {
    serde_json::to_string(&UiStateEvent {
        event: "state",
        state,
        detail,
    })
    .unwrap_or_else(|_| "{\"event\":\"state\",\"state\":\"idle\"}".to_string())
}

#[allow(dead_code)]
pub fn ui_state_event(state: &str) -> String {
    ui_state_event_detail(state, None)
}

pub fn ui_flash_challenge_event(challenge: &face_core::liveness_flash::FlashChallenge) -> String {
    serde_json::json!({
        "event": "flash_challenge",
        "challenge_id": challenge.challenge_id,
        "steps": challenge.steps,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_state_event_omits_detail_when_none_and_includes_when_some() {
        let plain = ui_state_event("idle");
        let v_plain: Value = serde_json::from_str(&plain).unwrap();
        assert_eq!(v_plain["event"], "state");
        assert_eq!(v_plain["state"], "idle");
        assert!(v_plain.get("detail").is_none());

        let detailed = ui_state_event_detail("scanning", Some("eyes_closed"));
        let v_det: Value = serde_json::from_str(&detailed).unwrap();
        assert_eq!(v_det["event"], "state");
        assert_eq!(v_det["state"], "scanning");
        assert_eq!(v_det["detail"], "eyes_closed");
    }
}
