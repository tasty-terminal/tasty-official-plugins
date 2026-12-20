//! Invocation-only model, reasoning, and token overrides.
use serde_json::Value;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

pub(crate) const EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
pub(crate) const EFFORT_KEY: &str = "model_reasoning_effort";
pub(crate) const CONTEXT_WINDOW_KEY: &str = "model_context_window";
pub(crate) const AUTO_COMPACT_KEY: &str = "model_auto_compact_token_limit";
const TOKEN_OPTIONS: [(&str, &str); 2] = [
    ("context_window", CONTEXT_WINDOW_KEY),
    ("auto_compact_tokens", AUTO_COMPACT_KEY),
];

pub(crate) fn model_ok(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
}

pub(crate) fn effort_config(value: &str) -> Option<&str> {
    value
        .strip_prefix("model_reasoning_effort=")
        .filter(|e| EFFORTS.contains(e))
}

pub(crate) fn token_config(arg: &str) -> Option<(&str, i64)> {
    let (key, raw) = arg.split_once('=')?;
    if !matches!(key, CONTEXT_WINDOW_KEY | AUTO_COMPACT_KEY)
        || raw.starts_with('0')
        || !raw.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((key, raw.parse().ok()?))
}

pub(crate) fn parse(params: &Value, tr: &Translator) -> Result<Vec<String>, IpcMethodError> {
    let mut args = Vec::new();
    for key in ["model", "effort"] {
        let Some(raw) = params.get(key) else { continue };
        let value = raw
            .as_str()
            .filter(|v| {
                if key == "model" {
                    model_ok(v)
                } else {
                    EFFORTS.contains(v)
                }
            })
            .ok_or_else(|| {
                IpcMethodError::invalid_params(&tr.t_replace(
                    "codex.params.invalid_model_option",
                    "{key}",
                    key,
                ))
            })?;
        if key == "model" {
            args.extend(["-m".into(), value.into()]);
        } else {
            args.extend(["-c".into(), format!("{EFFORT_KEY}={value}")]);
        }
    }
    for (key, config) in TOKEN_OPTIONS {
        let Some(raw) = params.get(key) else { continue };
        let value = raw.as_i64().filter(|&v| v > 0).ok_or_else(|| {
            IpcMethodError::invalid_params(&tr.t_replace(
                "codex.params.invalid_token_option",
                "{key}",
                key,
            ))
        })?;
        args.extend(["-c".into(), format!("{config}={value}")]);
    }
    Ok(args)
}

/// Preserve only explicit session overrides when reboot replaces the permission policy.
pub(crate) fn saved_tokens(session: &crate::session::registry::Session) -> Vec<String> {
    let settings = crate::session::command::ResumeSettings::from_tui_args(&session.tui_args);
    let mut args = Vec::new();
    if let Some(model) = settings.model.filter(|m| model_ok(m)) {
        args.extend(["-m".into(), model]);
    }
    if let Some(effort) = settings.effort {
        args.extend(["-c".into(), format!("{EFFORT_KEY}={effort}")]);
    }
    for (key, value) in [
        (CONTEXT_WINDOW_KEY, settings.context_window),
        (AUTO_COMPACT_KEY, settings.auto_compact_tokens),
    ] {
        if let Some(value) = value {
            args.extend(["-c".into(), format!("{key}={value}")]);
        }
    }
    args
}

#[cfg(test)]
#[path = "spawn_options_tests.rs"]
mod tests;
