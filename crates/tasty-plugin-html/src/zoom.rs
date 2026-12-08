//! 확대·축소 요청(`surface.zoom_requested`) 처리. 호스트는 zoomable kind에서 설정 값을 바꾸지 않고
//! 이 요청만 보낸다. 이 플러그인은 화면마다 임시 배율을 들고 `webview.set_zoom`으로 넘긴다.
//! 설정 값에는 쓰지 않는다. 임시 배율은 호스트의 그 화면 객체와 함께 없어진다(화면을 닫거나 다시
//! 만들면 설정 배율로 돌아간다). 주소 이동은 화면 객체를 바꾸지 않아 배율이 남는다.

use serde_json::{Value, json};
use tasty_plugin_sdk::{HostHandle, PluginError};

use crate::{HTML_KIND, HtmlPlugin, ZOOM_REQUESTED_EVENT};

/// 배율 하한(%). 호스트가 `webview.set_zoom` 값을 자르는 범위와 같다.
pub(crate) const ZOOM_MIN: f64 = 25.0;
/// 배율 상한(%). 호스트가 `webview.set_zoom` 값을 자르는 범위와 같다.
pub(crate) const ZOOM_MAX: f64 = 500.0;
/// 확대·축소 한 번의 단계(%p).
pub(crate) const ZOOM_STEP: f64 = 10.0;
/// 임시 배율도 요청의 현재 배율도 없을 때의 시작점(%).
pub(crate) const ZOOM_FALLBACK: f64 = 100.0;
/// 화면의 임시 배율을 호스트에 넘기는 메서드.
pub(crate) const SET_ZOOM_METHOD: &str = "webview.set_zoom";

/// 호스트 호출 추상화. 시험이 호출을 기록하는 대역을 끼울 수 있게 trait 뒤에 둔다.
pub(crate) trait HostCall {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError>;
}

impl HostCall for HostHandle {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        HostHandle::call(self, method, params)
    }
}

/// 요청이 가리키는 surface와 그 kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ZoomTarget<'a> {
    pub(crate) surface_id: u32,
    pub(crate) kind: &'a str,
}

/// payload의 `surface_id`(u32)·`kind`를 읽는다. 없거나 타입이 틀리면 `None`.
pub(crate) fn zoom_target(payload: &Value) -> Option<ZoomTarget<'_>> {
    Some(ZoomTarget {
        surface_id: u32::try_from(payload.get("surface_id")?.as_u64()?).ok()?,
        kind: payload.get("kind")?.as_str()?,
    })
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
    /// 호스트가 요청을 만들 때의 배율. 명시적 `null`이면 `None`이다. 시작점으로만 쓴다.
    pub(crate) current: Option<f64>,
}

/// payload의 `change`·`zoom`을 읽는다. `change`가 모르는 값이거나, `zoom` 키가 없거나 숫자·`null`이
/// 아니면 `None`.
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

/// 다음 임시 배율. `None`은 임시 배율을 놓는다는 뜻이다.
pub(crate) fn next_zoom(held: Option<f64>, request: ZoomRequest) -> Option<f64> {
    let start = || held.or(request.current).unwrap_or(ZOOM_FALLBACK);
    match request.change {
        ZoomChange::In => Some((start() + ZOOM_STEP).clamp(ZOOM_MIN, ZOOM_MAX)),
        ZoomChange::Out => Some((start() - ZOOM_STEP).clamp(ZOOM_MIN, ZOOM_MAX)),
        ZoomChange::Reset => None,
    }
}

/// `webview.set_zoom` 인자. `zoom` 키는 `null`이어도 넣는다(생략할 수 없다).
pub(crate) fn set_zoom_params(surface_id: u32, zoom: Option<f64>) -> Value {
    json!({ "surface_id": surface_id, "zoom": zoom })
}

impl HtmlPlugin {
    /// `surface.zoom_requested` — 이 플러그인이 연 html 화면의 임시 배율을 바꾼다.
    pub(crate) fn on_zoom_requested(&mut self, payload: &Value) {
        let Some(host) = self.host.clone() else {
            tracing::warn!("html: {ZOOM_REQUESTED_EVENT} before host handle ready — dropping");
            return;
        };
        self.apply_zoom_request(&host, payload);
    }

    /// 요청을 반영한다. 요청은 구독한 플러그인 모두에게 오므로 이 플러그인이 만든 html 화면(로컬과
    /// mirror)일 때만 받는다. 호스트가 `webview.set_zoom`을 받아들였을 때만 임시 배율을 바꾼다.
    pub(crate) fn apply_zoom_request(&mut self, host: &impl HostCall, payload: &Value) {
        let Some(target) = zoom_target(payload) else {
            tracing::warn!("html: malformed {ZOOM_REQUESTED_EVENT} event");
            return;
        };
        let id = target.surface_id;
        if target.kind != HTML_KIND || !(self.local.contains(&id) || self.mirrors.contains(&id)) {
            return;
        }
        let Some(request) = zoom_request(payload) else {
            tracing::warn!("html surface {id}: malformed {ZOOM_REQUESTED_EVENT} change or zoom");
            return;
        };
        let next = next_zoom(self.temp_zoom.get(&id).copied(), request);
        match host.call(SET_ZOOM_METHOD, set_zoom_params(id, next)) {
            Ok(_) => match next {
                Some(zoom) => {
                    self.temp_zoom.insert(id, zoom);
                }
                None => {
                    self.temp_zoom.remove(&id);
                }
            },
            Err(e) => tracing::warn!(
                "html surface {id}: {SET_ZOOM_METHOD} failed — keeping the zoom: {e}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::path::PathBuf;

    use tasty_plugin_sdk::{Plugin, SurfaceCreateCtx, SurfaceRestoreCtx};

    use super::*;
    use crate::subscribed_events;

    /// 대역 호스트가 메서드 이름으로 만드는 오류.
    type HostFailure = fn(&str) -> PluginError;

    /// 호스트 호출을 순서대로 적는 대역. `fail`이 있으면 호출을 적은 뒤 그 오류를 돌려준다.
    #[derive(Default)]
    struct ZoomHost {
        calls: RefCell<Vec<(String, Value)>>,
        fail: Cell<Option<HostFailure>>,
    }

    impl HostCall for ZoomHost {
        fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
            self.calls
                .borrow_mut()
                .push((method.to_string(), params.clone()));
            if let Some(fail) = self.fail.get() {
                return Err(fail(method));
            }
            Ok(json!({ "zoom": params["zoom"] }))
        }
    }

    impl ZoomHost {
        fn take(&self) -> Vec<(String, Value)> {
            std::mem::take(&mut *self.calls.borrow_mut())
        }

        /// 지금까지 보낸 `webview.set_zoom`의 (surface, zoom)을 꺼낸다. 다른 메서드가 섞이면 실패한다.
        fn take_zooms(&self) -> Vec<(u64, Value)> {
            self.take()
                .into_iter()
                .map(|(method, params)| {
                    assert_eq!(method, "webview.set_zoom", "{params}");
                    (
                        params["surface_id"].as_u64().unwrap(),
                        params["zoom"].clone(),
                    )
                })
                .collect()
        }
    }

    fn set_zoom_refused(method: &str) -> PluginError {
        PluginError::HostCall {
            method: method.to_string(),
            message: "mock: refused".to_string(),
            code: Some(-32602),
        }
    }

    fn set_zoom_timed_out(method: &str) -> PluginError {
        PluginError::HostCallTimeout {
            method: method.to_string(),
            timeout: std::time::Duration::from_secs(5),
        }
    }

    fn set_zoom_host_closed(_: &str) -> PluginError {
        PluginError::HostClosed
    }

    fn zoom_req(surface_id: u32, change: &str, zoom: Value) -> Value {
        json!({
            "surface_id": surface_id,
            "kind": "html",
            "change": change,
            "trigger": "shortcut",
            "zoom": zoom,
        })
    }

    fn create_local(p: &mut HtmlPlugin, id: u32) {
        let _ = p.create_surface(SurfaceCreateCtx {
            surface_id: id,
            kind: "html".into(),
            cwd: None,
            params: json!({ "surface_id": id, "kind": "html", "params": {} }),
        });
        assert!(p.local.contains(&id));
    }

    fn restore_local(p: &mut HtmlPlugin, id: u32) {
        let _ = p.restore_surface(SurfaceRestoreCtx {
            surface_id: id,
            kind: "html".into(),
            data: json!({}),
        });
        assert!(p.local.contains(&id));
    }

    fn mirror_entry() -> Value {
        json!({
            "html_entry": true,
            "source": { "kind": "file", "path": "/server/entry.html", "url": "file:///server/entry.html" },
        })
    }

    fn create_mirror(p: &mut HtmlPlugin, id: u32) {
        let _ = p.create_surface(SurfaceCreateCtx {
            surface_id: id,
            kind: "html".into(),
            cwd: None,
            params: json!({ "params": { "remote": mirror_entry(), "display_name": "entry" } }),
        });
        assert!(p.mirrors.contains(&id));
    }

    fn restore_mirror(p: &mut HtmlPlugin, id: u32) {
        let _ = p.restore_surface(SurfaceRestoreCtx {
            surface_id: id,
            kind: "html".into(),
            data: json!({ "display_name": "entry", "remote": mirror_entry() }),
        });
        assert!(p.mirrors.contains(&id));
    }

    /// 로컬 화면 `ids`를 가진 플러그인. 호스트 핸들은 없다(요청은 대역 호스트로 직접 넣는다).
    fn html_plugin(ids: &[u32]) -> HtmlPlugin {
        let mut p = HtmlPlugin::default();
        for id in ids {
            create_local(&mut p, *id);
        }
        p
    }

    /// 요청은 그 화면의 임시 배율에 누적되고 payload 배율은 시작점으로만 쓴다. 다른 화면에는 영향이 없다.
    /// 플러그인이 부르는 호스트 메서드는 `webview.set_zoom`뿐이다(설정 호출 0건).
    #[test]
    fn zoom_requests_accumulate_per_surface_and_only_call_set_zoom() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2]);
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
        let calls = host.take();
        let settings_calls = calls.iter().filter(|(m, _)| m.contains("settings")).count();
        let set_zoom_calls = calls
            .iter()
            .filter(|(m, _)| m == "webview.set_zoom")
            .count();
        assert_eq!((settings_calls, set_zoom_calls), (0, 3), "{calls:?}");
        assert_eq!(
            calls,
            [
                (
                    "webview.set_zoom".to_string(),
                    json!({ "surface_id": 1, "zoom": 110.0 })
                ),
                (
                    "webview.set_zoom".to_string(),
                    json!({ "surface_id": 1, "zoom": 120.0 })
                ),
                (
                    "webview.set_zoom".to_string(),
                    json!({ "surface_id": 2, "zoom": 90.0 })
                ),
            ]
        );
        assert_eq!(p.temp_zoom, HashMap::from([(1, 120.0), (2, 90.0)]));
    }

    /// 되돌리기는 `null`을 보내고 임시 배율을 놓는다. 그 뒤 요청은 그 요청의 payload 배율에서 시작한다:
    /// 설정 배율이 담겼으면 거기서, 되돌리기 전에 만들어져 옛 배율이 담겼으면 그 값에서.
    #[test]
    fn a_reset_drops_the_zoom_and_the_next_request_starts_from_its_payload() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2]);
        p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(140.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(150.0)));
        assert_eq!(
            host.take_zooms(),
            [(2, json!(90.0)), (1, json!(150.0)), (1, Value::Null)]
        );
        assert_eq!(
            p.temp_zoom,
            HashMap::from([(2, 90.0)]),
            "다른 화면은 그대로"
        );

        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, json!(110.0))]);

        p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(110.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(150.0)));
        assert_eq!(host.take_zooms(), [(1, Value::Null), (1, json!(160.0))]);
        assert_eq!(p.temp_zoom[&1], 160.0);

        // 임시 배율이 없는 화면의 되돌리기도 `null`을 보낸다(플러그인 재시작 뒤 호스트가 든 값을 놓게 한다).
        p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(160.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, Value::Null), (1, Value::Null)]);
        assert!(!p.temp_zoom.contains_key(&1));
    }

    /// 배율은 25..=500에서 멈추고, 범위 밖 payload 배율도 그 안으로 자른다.
    #[test]
    fn zoom_stops_at_the_webview_range() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2, 3, 4]);
        for _ in 0..45 {
            p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        }
        let sent = host.take_zooms();
        assert_eq!(sent.len(), 45);
        assert_eq!(sent[39], (1, json!(500.0)));
        assert_eq!(sent[44], (1, json!(500.0)));
        assert_eq!(p.temp_zoom[&1], 500.0);
        p.apply_zoom_request(&host, &zoom_req(1, "out", json!(500.0)));
        assert_eq!(host.take_zooms(), [(1, json!(490.0))]);

        for _ in 0..12 {
            p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
        }
        let sent = host.take_zooms();
        assert_eq!(sent[6], (2, json!(30.0)));
        assert_eq!(sent[7], (2, json!(25.0)));
        assert_eq!(sent[11], (2, json!(25.0)));
        assert_eq!(p.temp_zoom[&2], 25.0);

        p.apply_zoom_request(&host, &zoom_req(3, "in", json!(600.0)));
        p.apply_zoom_request(&host, &zoom_req(4, "out", json!(10.0)));
        assert_eq!(host.take_zooms(), [(3, json!(500.0)), (4, json!(25.0))]);
    }

    /// payload 배율이 `null`이면 임시 배율이 없는 화면만 100에서 시작한다. 임시 배율이 있으면 그 값에서 잇는다.
    #[test]
    fn a_null_payload_zoom_starts_from_100_only_without_a_held_zoom() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2]);
        p.apply_zoom_request(&host, &zoom_req(1, "in", Value::Null));
        p.apply_zoom_request(&host, &zoom_req(2, "out", Value::Null));
        assert_eq!(host.take_zooms(), [(1, json!(110.0)), (2, json!(90.0))]);
        p.apply_zoom_request(&host, &zoom_req(1, "in", Value::Null));
        p.apply_zoom_request(&host, &zoom_req(2, "out", Value::Null));
        assert_eq!(host.take_zooms(), [(1, json!(120.0)), (2, json!(80.0))]);
    }

    /// 다른 kind·이 플러그인이 만들지 않은 surface·깨진 요청은 호출도 상태 변화도 없다.
    #[test]
    fn foreign_or_malformed_zoom_requests_are_ignored() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1]);
        for payload in &[
            json!({ "surface_id": 1, "kind": "markdown", "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
            zoom_req(9, "in", json!(100.0)),
            zoom_req(1, "sideways", json!(100.0)),
            json!({ "kind": "html", "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
            json!({ "surface_id": u64::from(u32::MAX) + 1, "kind": "html", "change": "in", "zoom": 100.0 }),
            json!({ "surface_id": 1, "kind": 7, "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
            json!({ "surface_id": 1, "kind": "html", "trigger": "shortcut", "zoom": 100.0 }),
            json!({ "surface_id": 1, "kind": "html", "change": "in", "trigger": "shortcut" }),
            zoom_req(1, "in", json!("100")),
        ] {
            p.apply_zoom_request(&host, payload);
            assert!(host.take().is_empty(), "{payload}");
            assert!(p.temp_zoom.is_empty(), "{payload}");
        }
        // 대조: 같은 화면의 올바른 요청은 호출 하나를 낸다. 모르는 trigger 값은 계산에 쓰지 않는다.
        p.apply_zoom_request(
            &host,
            &json!({ "surface_id": 1, "kind": "html", "change": "in", "trigger": "gesture", "zoom": 100.0 }),
        );
        assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
    }

    /// mirror 화면도 로컬 화면과 같은 규칙으로 바뀌고, 서로 영향을 주지 않는다.
    #[test]
    fn a_mirror_surface_follows_the_same_rule() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1]);
        create_mirror(&mut p, 2);
        p.apply_zoom_request(&host, &zoom_req(2, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(2, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "out", json!(100.0)));
        assert_eq!(
            host.take_zooms(),
            [(2, json!(110.0)), (2, json!(120.0)), (1, json!(90.0))]
        );
        p.apply_zoom_request(&host, &zoom_req(2, "reset", json!(120.0)));
        assert_eq!(host.take_zooms(), [(2, Value::Null)]);
        assert_eq!(p.temp_zoom, HashMap::from([(1, 90.0)]));
    }

    /// 호스트가 `webview.set_zoom`을 받아들이지 않으면(거절·응답 시간 초과·연결 종료) 임시 배율은 그대로다.
    /// 다음 요청은 같은 값부터 다시 계산한다. 되돌리기가 실패해도 임시 배율이 남는다.
    #[test]
    fn a_failed_set_zoom_keeps_the_temporary_zoom() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2]);
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
        for fail in [
            set_zoom_refused as HostFailure,
            set_zoom_timed_out,
            set_zoom_host_closed,
        ] {
            host.fail.set(Some(fail));
            p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
            p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(110.0)));
            // 임시 배율이 없던 화면은 실패 뒤에도 없다.
            p.apply_zoom_request(&host, &zoom_req(2, "in", json!(100.0)));
            assert_eq!(
                host.take_zooms(),
                [(1, json!(120.0)), (1, Value::Null), (2, json!(110.0))]
            );
            assert_eq!(p.temp_zoom, HashMap::from([(1, 110.0)]));
            host.fail.set(None);
        }
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, json!(120.0))]);
        assert_eq!(p.temp_zoom[&1], 120.0);
    }

    /// `html.open`은 화면 객체를 바꾸지 않으므로 임시 배율이 남는다. mirror 화면의 거절도 값을 건드리지 않는다.
    #[test]
    fn html_open_keeps_the_temporary_zoom() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1]);
        create_mirror(&mut p, 2);
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
        let held = HashMap::from([(1, 110.0), (2, 90.0)]);
        assert_eq!(p.temp_zoom, held);
        host.take();

        let reply = p
            .open(
                &host,
                &json!({ "url": "https://example.com/a", "surface": 1 }),
            )
            .expect("local open");
        assert_eq!(reply["surface_id"], 1);
        assert_eq!(
            host.take(),
            [(
                "webview.set_url".to_string(),
                json!({ "surface_id": 1, "url": "https://example.com/a" })
            )]
        );
        assert!(
            p.open(
                &host,
                &json!({ "url": "https://example.com/a", "surface": 2 })
            )
            .is_err()
        );
        assert!(host.take().is_empty());
        assert_eq!(p.temp_zoom, held);

        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, json!(120.0))]);
    }

    /// 임시 배율은 화면과 함께 없어진다. 닫힌 화면의 요청은 무시하고, 같은 id로 다시 만든 화면은
    /// 요청의 payload 배율에서 시작한다.
    #[test]
    fn the_temporary_zoom_dies_with_its_surface() {
        let host = ZoomHost::default();
        let mut p = html_plugin(&[1, 2]);
        create_mirror(&mut p, 3);
        for id in [1, 2, 3] {
            p.apply_zoom_request(&host, &zoom_req(id, "in", json!(120.0)));
        }
        host.take();
        p.destroy_surface(1);
        p.destroy_surface(3);
        assert_eq!(p.temp_zoom, HashMap::from([(2, 130.0)]));
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(3, "in", json!(100.0)));
        assert!(host.take().is_empty());

        create_local(&mut p, 1);
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
    }

    /// `destroy_surface` 없이 같은 id로 생성·복원이 다시 오면 앞 화면의 임시 배율을 잇지 않는다.
    #[test]
    fn a_surface_made_again_without_destroy_starts_over() {
        let remake: [fn(&mut HtmlPlugin, u32); 4] =
            [create_local, restore_local, create_mirror, restore_mirror];
        for (i, again) in remake.into_iter().enumerate() {
            let host = ZoomHost::default();
            let mut p = html_plugin(&[1, 2]);
            p.apply_zoom_request(&host, &zoom_req(1, "in", json!(120.0)));
            p.apply_zoom_request(&host, &zoom_req(2, "in", json!(120.0)));
            assert_eq!(p.temp_zoom, HashMap::from([(1, 130.0), (2, 130.0)]));
            host.take();

            again(&mut p, 1);
            assert_eq!(p.temp_zoom, HashMap::from([(2, 130.0)]), "case {i}");
            p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
            assert_eq!(host.take_zooms(), [(1, json!(110.0))], "case {i}");
        }
    }

    /// 플러그인 프로세스가 다시 뜨면 임시 배율은 비어 있다. 화면이 다시 등록되기 전의 요청은 버리고,
    /// 등록된 뒤의 요청은 payload 배율(호스트가 든 값)에서 잇는다.
    #[test]
    fn a_restarted_plugin_continues_from_the_payload_zoom() {
        let host = ZoomHost::default();
        let mut p = HtmlPlugin::default();
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(130.0)));
        p.apply_zoom_request(&host, &zoom_req(2, "in", json!(70.0)));
        assert!(host.take().is_empty());
        assert!(p.temp_zoom.is_empty());

        restore_local(&mut p, 1);
        restore_mirror(&mut p, 2);
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(130.0)));
        p.apply_zoom_request(&host, &zoom_req(2, "out", json!(70.0)));
        assert_eq!(host.take_zooms(), [(1, json!(140.0)), (2, json!(60.0))]);
        assert_eq!(p.temp_zoom, HashMap::from([(1, 140.0), (2, 60.0)]));
    }

    /// 호스트 핸들을 받기 전(on_start 전)의 요청은 무시한다.
    #[test]
    fn a_zoom_request_before_start_is_dropped() {
        let mut p = html_plugin(&[1]);
        p.on_zoom_requested(&zoom_req(1, "in", json!(100.0)));
        assert!(p.temp_zoom.is_empty());
    }

    /// `webview.set_zoom` 인자에는 `zoom` 키가 null이어도 들어간다.
    #[test]
    fn set_zoom_params_always_carry_the_zoom_key() {
        assert_eq!(
            set_zoom_params(3, Some(110.0)),
            json!({ "surface_id": 3, "zoom": 110.0 })
        );
        let reset = set_zoom_params(3, None);
        assert_eq!(reset, json!({ "surface_id": 3, "zoom": null }));
        assert!(reset.as_object().unwrap().contains_key("zoom"));
    }

    /// 실행 중 구독 목록과 매니페스트 `event_subscribe`가 같고, zoom 요청이 둘 다에 있다.
    #[test]
    fn runtime_subscriptions_match_the_manifest() {
        let m = tasty_plugin_manifest::Manifest::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")))
            .expect("manifest");
        let mut declared: Vec<&str> = m.event_subscribe.iter().map(String::as_str).collect();
        let mut subscribed = subscribed_events().to_vec();
        declared.sort_unstable();
        subscribed.sort_unstable();
        assert_eq!(subscribed, declared);
        assert!(subscribed.contains(&"surface.zoom_requested"));
    }

    /// 플러그인이 자르는 범위가 호스트가 `webview.set_zoom` 값을 자르는 범위와 같다.
    #[test]
    fn zoom_range_matches_the_host_webview_range() {
        assert_eq!(
            (ZOOM_MIN, ZOOM_MAX),
            (
                tasty_plugin_manifest::WEBVIEW_ZOOM_MIN,
                tasty_plugin_manifest::WEBVIEW_ZOOM_MAX
            )
        );
    }
}
