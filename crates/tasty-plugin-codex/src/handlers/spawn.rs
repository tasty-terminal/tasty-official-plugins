//! Per-child launch after validating invocation overrides.
use super::*;

pub(crate) fn handle_spawn<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return super::remote::serve_spawn(host, params, tr, delivery, &origin);
    }
    let mut args = crate::spawn_options::parse(params, tr)?;
    let caller = codex_caller_of(params)?;
    let prompt = optional_str(params, "prompt");
    // 정책 오류는 수신처 준비와 자식 생성 전에 알린다. mirror 대상의 정책은 실행하는 쪽
    // 서버가 자기 설정으로 정하므로, 여기서는 호출별 인자만 검사하고 설정은 읽지 않는다.
    let anchor = super::remote::spawn_anchor(host, params, tr)?;
    let mut policy = match anchor {
        Some(_) => {
            call_policy(params, tr)?;
            Vec::new()
        }
        None => crate::session::command::policy_tokens(&resolve_policy_args(host, params, tr)?),
    };
    policy.append(&mut args);
    // 계정은 이 플러그인의 저장소로 정한다. mirror 대상은 실행하는 쪽 서버가 정한다.
    // mirror 대상에는 값의 형식만 확인해 그대로 보낸다(그 ID가 있는지는 서버가 본다).
    let account = match anchor {
        Some(_) => {
            if params.get("account").is_some_and(|v| !v.is_null()) {
                crate::accounts::parse_account(params, tr)?;
            }
            None
        }
        None => Some(crate::accounts::resolve_new(delivery.accounts, params, tr)?),
    };

    // 먼저 자식 터미널을 만들고 아래에서 Codex 기동 명령을 보낸다.
    let mut sp = forward(params, &["workspace", "pane", "cwd", "role", "nickname"]);
    // Codex 부모는 spawn 전에 수신처를 준비한다. 받을 수 없는 부모면 자식을 만들지 않는다.
    // parent는 경고 집계에 쓰는 terminal.children 부모 인자다.
    let (receiver, mut parent) = match &caller {
        Some(c) => {
            let (receiver, terminal_parent) = crate::delivery::prepare_receiver(delivery, c)?;
            // 호스트 관계와 반환 대상이 갈리지 않도록 다른 부모의 명시는 받지 않는다.
            ownership::reject_other_parent(delivery, params, c, tr)?;
            let mut parent = terminal_parent.as_object().cloned().unwrap_or_default();
            if let Some(surface) = crate::delivery::caller_surface(delivery.root, c)
                .map_err(|e| IpcMethodError::new(e.to_string()))?
            {
                parent.insert("origin_surface".into(), json!(surface));
            }
            sp.extend(parent.clone());
            (Some(receiver), parent)
        }
        // 호출자가 준 외부 부모. surface 가 없는 부모라 결과 수신처도 상태 로그 훅도 없다.
        None => match external_parent(params, tr)? {
            Some(key) => {
                if optional_target_surface(params, tr)?.is_some() {
                    return Err(IpcMethodError::invalid_params(
                        tr.t("codex.params.parent_conflict"),
                    ));
                }
                if anchor.is_some() {
                    return Err(IpcMethodError::invalid_params(
                        tr.t("codex.params.parent_external_remote"),
                    ));
                }
                sp.insert("parent_external".into(), json!(key));
                (
                    None,
                    Map::from_iter([("parent_external".to_string(), json!(key))]),
                )
            }
            None => {
                let parent = require_target_surface(params, tr)?;
                sp.insert("parent".into(), json!(parent));
                (
                    None,
                    Map::from_iter([("surface".to_string(), json!(parent))]),
                )
            }
        },
    };
    if let Some(anchor) = anchor {
        let receiver_id = receiver.as_ref().map(|r| r.receiver_id.as_str());
        return super::remote::spawn(host, params, tr, delivery, anchor, receiver_id, &parent);
    }
    let resp = host_call(host, "terminal.spawn", Value::Object(sp))?;
    let child_sid = resp
        .get("child_surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| {
            IpcMethodError::new(tr.t_replace(
                "codex.spawn.missing_child_surface_id",
                "{resp}",
                &resp.to_string(),
            ))
        })?;
    match &receiver {
        Some(receiver) => set_child_return(delivery, child_sid, child_index_of(&resp), receiver)?,
        None => ownership::invalidate_route(delivery, child_sid)?,
    }

    let cmd = make_codex_command_with_args(
        child_sid,
        prompt.as_deref(),
        &policy,
        account.as_ref().map(|a| a.as_arg()),
    )?;
    send_command(host, child_sid, cmd)?;

    // 수신자가 있으면 결과는 부모 대화로 간다. 상태 로그 훅은 surface 부모의 기존 경로다.
    if receiver.is_none()
        && let Some(parent) = parent.get("surface").and_then(Value::as_u64)
    {
        let done_from = next_activity_threshold(host, child_sid);
        register_notify_hooks(
            host,
            parent as u32,
            child_sid,
            "spawn",
            Some(completion_gate::Threshold::once(done_from)),
        );
    }

    // 경고 기준을 넘어도 spawn은 성공으로 반환한다. 외부 부모의 자식 목록은 창을 고르도록
    // spawn한 workspace를 함께 넘긴다.
    if !parent.contains_key("surface")
        && let Some(ws) = params.get("workspace").filter(|w| !w.is_null())
    {
        parent.insert("workspace".into(), ws.clone());
    }
    let mut out = resp;
    if let Some(warning) = compute_spawn_warning(host, Value::Object(parent), tr)
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("warning".into(), json!(warning));
    }

    Ok(out)
}

/// 호출자가 `parent_external` 로 준 외부 부모 키. 없으면 `None` 이다. workflow 실행(`run:`)과
/// task(`task:`)의 키만 받는다. `attach:`·`codex:` 처럼 다른 경로가 정하는 부모는 호출자가 직접 줄 수
/// 없다. 키의 나머지 규칙은 호스트가 검사한다.
fn external_parent(params: &Value, tr: &Translator) -> Result<Option<String>, IpcMethodError> {
    match params.get("parent_external") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(key))
            if ["run:", "task:"]
                .iter()
                .any(|p| key.len() > p.len() && key.starts_with(p)) =>
        {
            Ok(Some(key.clone()))
        }
        Some(_) => Err(IpcMethodError::invalid_params(
            tr.t("codex.params.parent_external_invalid"),
        )),
    }
}
