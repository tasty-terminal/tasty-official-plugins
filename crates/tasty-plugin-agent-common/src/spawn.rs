//! Workflow 새 세션의 options와 직접 호출의 인자가 같은 검증 경로를 사용하게 한다.

use serde_json::Value;
use tasty_plugin_sdk::IpcMethodError;

/// 실행 방식이나 권한을 정하는 IPC 필드에 옵션을 덮어쓰지 않는다.
/// 값의 의미와 CLI 인자 변환은 각 플러그인의 spawn 처리기가 담당한다.
pub fn unpack_options(params: &mut Value, extra_keys: &[&str]) -> Result<(), IpcMethodError> {
    let Some(fields) = params.as_object_mut() else {
        return Ok(());
    };
    let Some(options) = fields.remove("options") else {
        return Ok(());
    };
    let Value::Object(options) = options else {
        return Err(IpcMethodError::invalid_params("options must be an object"));
    };
    for (key, value) in options {
        if !matches!(
            key.as_str(),
            "model" | "effort" | "context_window" | "auto_compact_tokens"
        ) && !extra_keys.contains(&key.as_str())
        {
            return Err(IpcMethodError::invalid_params(&format!(
                "unsupported spawn option: options.{key}"
            )));
        }
        if fields.contains_key(&key) {
            return Err(IpcMethodError::invalid_params(&format!(
                "duplicate spawn option: options.{key}"
            )));
        }
        fields.insert(key, value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_options_reach_the_same_parser_as_direct_arguments() {
        let direct = json!({"workspace":"17","parent_external":"task:worker","model":"vendor/model","effort":"high","context_window":128000,"auto_compact_tokens":100000});
        let mut nested = json!({"workspace":"17","parent_external":"task:worker","options":{"model":"vendor/model","effort":"high","context_window":128000,"auto_compact_tokens":100000}});
        unpack_options(&mut nested, &[]).unwrap();
        assert_eq!(nested, direct);
        unpack_options(&mut nested, &[]).unwrap();
        assert_eq!(nested, direct);
    }

    #[test]
    fn input_cannot_supply_a_prompt_identity_or_permissions() {
        for key in [
            "prompt",
            "surface",
            "parent_external",
            "workspace",
            "cwd",
            "approval",
            "sandbox",
            "full_auto",
            "account",
            "args",
            "env",
            "options",
            "extended_context",
        ] {
            let mut params = json!({"options":{(key):"x"}});
            let err = unpack_options(&mut params, &[]).unwrap_err();
            assert!(err.message.contains(key));
        }
        for mut params in [
            json!({"options":null}),
            json!({"options":[]}),
            json!({"model":"a","options":{"model":"b"}}),
        ] {
            assert!(unpack_options(&mut params, &[]).is_err());
        }
        let mut params = json!({"options":{"extended_context":true}});
        unpack_options(&mut params, &["extended_context"]).unwrap();
        assert_eq!(params, json!({"extended_context":true}));
    }
}
