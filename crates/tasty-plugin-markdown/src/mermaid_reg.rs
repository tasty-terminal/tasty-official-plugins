//! 로컬 문서가 처음 Mermaid를 쓸 때만 번들을 보내고, 같은 화면을 다시 그릴 때는 주소를 쓴다.

use std::collections::HashMap;

use serde_json::json;

use crate::zoom::HostCall;

// 등록 계약의 정본은 tasty_plugin_protocol::webview_script다.
const SET_SCRIPT_METHOD: &str = "webview.set_script";
const MERMAID_SCRIPT_NAME: &str = "mermaid.min.js";

#[derive(Default)]
pub(crate) struct MermaidScripts {
    urls: HashMap<u32, String>,
    // 미지원 호스트 등에 문서를 열 때마다 번들을 다시 보내지 않는다.
    unavailable: bool,
}

impl MermaidScripts {
    pub(crate) fn resolve(
        &mut self,
        host: &impl HostCall,
        sid: u32,
        eligible: bool,
        needed: bool,
        source: &str,
    ) -> Option<String> {
        if !eligible {
            return None;
        }
        if !needed {
            self.reset(host, sid);
            return None;
        }
        if self.unavailable {
            return None;
        }
        if let Some(url) = self.urls.get(&sid) {
            return Some(url.clone());
        }

        let params = json!({"surface_id": sid, "name": MERMAID_SCRIPT_NAME, "source": source});
        match host.call(SET_SCRIPT_METHOD, params) {
            Ok(reply) => {
                if let Some(url) = reply["url"].as_str()
                    && safe_script_url(url)
                    && reply["bytes"].as_u64() == Some(source.len() as u64)
                {
                    self.urls.insert(sid, url.to_owned());
                    return Some(url.to_owned());
                }
                // 회신을 쓸 수 없어도 호스트에는 등록이 남았을 수 있다.
                unregister(host, sid);
                tracing::warn!(
                    "markdown surface {sid}: invalid {SET_SCRIPT_METHOD} reply, using inline Mermaid"
                );
            }
            Err(e) => {
                tracing::warn!(
                    "markdown surface {sid}: {SET_SCRIPT_METHOD} failed ({e}), using inline Mermaid"
                );
            }
        }
        self.unavailable = true;
        None
    }

    pub(crate) fn reset(&mut self, host: &impl HostCall, sid: u32) {
        if self.urls.remove(&sid).is_some() {
            unregister(host, sid);
        }
    }

    /// 화면을 닫으면 호스트가 함께 해제한다.
    pub(crate) fn forget(&mut self, sid: u32) {
        self.urls.remove(&sid);
    }
}

fn unregister(host: &impl HostCall, sid: u32) {
    let params = json!({"surface_id": sid, "name": MERMAID_SCRIPT_NAME, "source": null});
    if let Err(e) = host.call(SET_SCRIPT_METHOD, params) {
        tracing::debug!("markdown surface {sid}: failed to unregister Mermaid ({e})");
    }
}

/// 호스트가 정하는 주소의 구조에는 의존하지 않고 HTML에 넣을 문자와 길이를 제한한다.
fn safe_script_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    url.len() <= 2048
        && !rest.is_empty()
        && !rest.starts_with('/')
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~:/-".contains(&b))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::render::MERMAID_JS_RAW;
    use serde_json::Value;
    use std::cell::RefCell;
    use tasty_plugin_sdk::PluginError;

    #[derive(Default)]
    pub(crate) struct ScriptHost {
        calls: RefCell<Vec<Value>>,
        next: RefCell<Option<Result<Value, PluginError>>>,
    }

    impl HostCall for ScriptHost {
        fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
            assert_eq!(method, "webview.set_script");
            let reply = self.next.take().unwrap_or_else(|| {
                Ok(match params["source"].as_str() {
                    Some(source) => json!({
                        "url": format!("http://host.invalid/{}", params["surface_id"]),
                        "bytes": source.len()
                    }),
                    None => json!({"removed": true}),
                })
            });
            self.calls.borrow_mut().push(params);
            reply
        }
    }

    impl ScriptHost {
        pub(crate) fn take(&self) -> Vec<Value> {
            self.calls.take()
        }
    }

    #[test]
    fn sends_the_original_bundle_once_per_surface_on_first_use() {
        let host = ScriptHost::default();
        let mut scripts = MermaidScripts::default();
        let mut resolve =
            |sid, eligible, needed| scripts.resolve(&host, sid, eligible, needed, MERMAID_JS_RAW);
        assert_eq!(resolve(1, true, false), None);
        assert_eq!(resolve(2, false, true), None);
        assert!(host.take().is_empty());
        for sid in [1, 2] {
            let url = resolve(sid, true, true);
            assert_eq!(url, Some(format!("http://host.invalid/{sid}")));
            assert_eq!(resolve(sid, true, true), url);
            assert_eq!(
                host.take(),
                [json!({
                    "surface_id": sid, "name": "mermaid.min.js", "source": MERMAID_JS_RAW
                })]
            );
        }
        assert_eq!(resolve(1, false, true), None);
        assert_eq!(
            resolve(1, true, true).as_deref(),
            Some("http://host.invalid/1")
        );
        assert!(host.take().is_empty());
    }

    #[test]
    fn removes_once_when_unused_or_reset_and_forgets_without_calling() {
        let mut scripts = MermaidScripts::default();
        let host = ScriptHost::default();
        let remove = json!({"surface_id": 7, "name": "mermaid.min.js", "source": null});
        for reset in [false, true] {
            assert!(scripts.resolve(&host, 7, true, true, "js").is_some());
            assert_eq!(host.take().len(), 1);
            for _ in 0..2 {
                if reset {
                    scripts.reset(&host, 7);
                } else {
                    assert_eq!(scripts.resolve(&host, 7, true, false, "js"), None);
                }
            }
            assert_eq!(host.take(), std::slice::from_ref(&remove));
        }
        assert!(scripts.resolve(&host, 7, true, true, "js").is_some());
        scripts.forget(7);
        scripts.reset(&host, 7);
        assert_eq!(host.take().len(), 1);
        assert!(scripts.urls.is_empty());
    }

    #[test]
    fn any_registration_failure_disables_retries_across_surfaces() {
        let refused = |code| PluginError::HostCall {
            method: SET_SCRIPT_METHOD.to_owned(),
            message: "unsupported".to_owned(),
            code: Some(code),
        };
        for reply in [
            Err(refused(-32000)),
            Err(refused(-32001)),
            Err(PluginError::HostCallTimeout {
                method: SET_SCRIPT_METHOD.to_owned(),
                timeout: std::time::Duration::from_secs(5),
            }),
            Err(PluginError::HostClosed),
            Ok(json!({"bytes": 3})),
            Ok(json!({"url": 12, "bytes": 3})),
            Ok(json!({"url": "javascript:bad", "bytes": 3})),
            Ok(json!({"url": "http://host.invalid/js"})),
            Ok(json!({"url": "http://host.invalid/js", "bytes": 1})),
        ] {
            let mut scripts = MermaidScripts::default();
            let host = ScriptHost::default();
            let invalid_reply = reply.is_ok();
            host.next.replace(Some(reply));
            for sid in [1, 1, 2] {
                assert_eq!(scripts.resolve(&host, sid, true, true, "문"), None);
            }
            assert!(scripts.unavailable);
            let mut expected =
                vec![json!({"surface_id": 1, "name": "mermaid.min.js", "source": "문"})];
            if invalid_reply {
                expected.push(json!({"surface_id": 1, "name": "mermaid.min.js", "source": null}));
            }
            assert_eq!(host.take(), expected);
        }
    }

    #[test]
    fn permits_only_bounded_http_script_references() {
        assert!(safe_script_url(
            "http://r1-0123456789abcdef0123456789abcdef.tasty-host-document.invalid/mermaid.min.js"
        ));
        assert!(safe_script_url("https://host.invalid:443/a_b/~js"));
        for bad in [
            "",
            "http://",
            "https:///x",
            "javascript:bad",
            "data:text/javascript,bad",
        ] {
            assert!(!safe_script_url(bad));
        }
        for c in ['"', '\'', '<', '>', '&', ' ', '\\', '\n', '한'] {
            assert!(!safe_script_url(&format!("https://host.invalid/{c}")));
        }
        let prefix = "https://host.invalid/";
        let max = format!("{prefix}{}", "x".repeat(2048 - prefix.len()));
        assert!(safe_script_url(&max));
        assert!(!safe_script_url(&format!("{max}x")));
    }
}
