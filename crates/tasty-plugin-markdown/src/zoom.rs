//! 확대·축소 요청(`surface.zoom_requested`) 처리. host 는 zoomable kind 에서 설정 값을 바꾸지 않고
//! 이 요청만 보낸다. 이 plugin 은 문서마다 임시 배율을 [`crate::MdDoc`] 에 들고 `webview.set_zoom` 으로
//! 넘긴다. 설정 값에는 쓰지 않는다. 임시 배율은 host 의 그 화면 객체와 함께 없어진다(문서를 닫거나
//! 다른 문서로 이동하면 설정 배율로 돌아간다).

use serde_json::{Value, json};
use tasty_plugin_sdk::{HostHandle, PluginError};

use crate::refresh::surface_target;
use crate::{MarkdownPlugin, ZOOM_REQUESTED_EVENT};

/// 배율 하한(%). host 가 `webview.set_zoom` 값을 자르는 범위와 같다.
pub(crate) const ZOOM_MIN: f64 = 25.0;
/// 배율 상한(%). host 가 `webview.set_zoom` 값을 자르는 범위와 같다.
pub(crate) const ZOOM_MAX: f64 = 500.0;
/// 확대·축소 한 번의 단계(%p).
pub(crate) const ZOOM_STEP: f64 = 10.0;
/// 임시 배율도 요청의 현재 배율도 없을 때의 시작점(%).
pub(crate) const ZOOM_FALLBACK: f64 = 100.0;
/// 화면의 임시 배율을 host 에 넘기는 메서드.
pub(crate) const SET_ZOOM_METHOD: &str = "webview.set_zoom";

/// host 호출 추상화. 시험이 호출을 기록하는 대역을 끼울 수 있게 trait 뒤에 둔다.
pub(crate) trait HostCall {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError>;
}

impl HostCall for HostHandle {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        HostHandle::call(self, method, params)
    }
}

/// 요청한 배율 변화.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoomChange {
    In,
    Out,
    /// 임시 배율을 놓고 설정 배율로 돌아간다.
    Reset,
}

/// 확대·축소 요청 한 건.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ZoomRequest {
    pub(crate) change: ZoomChange,
    /// host 가 요청을 만들 때의 배율. 명시적 `null` 이면 `None` 이다. 시작점으로만 쓴다.
    pub(crate) current: Option<f64>,
}

/// payload 의 `change`·`zoom` 을 읽는다. `change` 가 모르는 값이거나, `zoom` 키가 없거나 숫자·`null`
/// 이 아니면 `None`.
pub(crate) fn zoom_request(payload: &Value) -> Option<ZoomRequest> {
    let change = match payload.get("change")?.as_str()? {
        "in" => ZoomChange::In,
        "out" => ZoomChange::Out,
        "reset" => ZoomChange::Reset,
        _ => return None,
    };
    let current = match payload.get("zoom")? {
        Value::Null => None,
        v => Some(v.as_f64()?),
    };
    Some(ZoomRequest { change, current })
}

/// 다음 임시 배율. `None` 은 임시 배율을 놓는다는 뜻이다.
pub(crate) fn next_zoom(held: Option<f64>, request: ZoomRequest) -> Option<f64> {
    let start = || held.or(request.current).unwrap_or(ZOOM_FALLBACK);
    match request.change {
        ZoomChange::In => Some((start() + ZOOM_STEP).clamp(ZOOM_MIN, ZOOM_MAX)),
        ZoomChange::Out => Some((start() - ZOOM_STEP).clamp(ZOOM_MIN, ZOOM_MAX)),
        ZoomChange::Reset => None,
    }
}

/// `webview.set_zoom` 인자. `zoom` 키는 `null` 이어도 넣는다(생략할 수 없다).
pub(crate) fn set_zoom_params(surface_id: u32, zoom: Option<f64>) -> Value {
    json!({ "surface_id": surface_id, "zoom": zoom })
}

impl MarkdownPlugin {
    /// `surface.zoom_requested` — 이 plugin 이 연 markdown 문서의 임시 배율을 바꾼다.
    pub(crate) fn on_zoom_requested(&mut self, payload: &Value) {
        let Some(host) = self.host.clone() else {
            tracing::warn!("markdown: {ZOOM_REQUESTED_EVENT} before host handle ready — dropping");
            return;
        };
        self.apply_zoom_request(&host, payload);
    }

    /// 요청을 반영한다. host 가 `webview.set_zoom` 을 받아들였을 때만 임시 배율을 바꾼다.
    pub(crate) fn apply_zoom_request(&mut self, host: &impl HostCall, payload: &Value) {
        let Some(target) = surface_target(payload) else {
            tracing::warn!("markdown: malformed {ZOOM_REQUESTED_EVENT} event");
            return;
        };
        if target.kind != "markdown" {
            return;
        }
        let Some(doc) = self.docs.get_mut(&target.surface_id) else {
            return;
        };
        let Some(request) = zoom_request(payload) else {
            tracing::warn!(
                "markdown surface {}: malformed {ZOOM_REQUESTED_EVENT} change or zoom",
                target.surface_id
            );
            return;
        };
        let next = next_zoom(doc.temp_zoom, request);
        match host.call(SET_ZOOM_METHOD, set_zoom_params(target.surface_id, next)) {
            Ok(_) => doc.temp_zoom = next,
            Err(e) => tracing::warn!(
                "markdown surface {}: {SET_ZOOM_METHOD} failed — keeping the zoom: {e}",
                target.surface_id
            ),
        }
    }
}
