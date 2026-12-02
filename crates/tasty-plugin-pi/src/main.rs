#![forbid(unsafe_code)]

//! pi 코딩 에이전트를 Tasty에 연결하는 플러그인이다. 새 터미널에 pi를 띄우고(launch·spawn),
//! 메시지를 보내며(tell), 완료 알림 훅을 처리한다(notify-done). pi 확장의 상태 보고는 hook이 받는다.
//! 자식 목록·부모·상태 조회와 자식 닫기는 호스트의 terminal.* IPC에 맡긴다.

mod ext;
mod handlers;
mod hook;
mod ids;
mod line;
mod notice;
mod notify;
mod start;

use serde_json::Value;
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{
    IpcMethodCtx, IpcMethodError, Plugin, PluginEnv, SurfaceCreateCtx, SurfaceResult,
    i18n::Translator,
};

const PLUGIN_ID: &str = "com.tasty.pi";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
struct PiPlugin {
    /// 이 플러그인의 lang 폴더에서 읽은 번역 문구.
    translator: Translator,
    /// hook 처리기 기억. 요청 사이에 이어진다.
    memory: hook::Memory,
}

/// pi.* 메서드를 처리기로 나눈다. 선언하지 않은 메서드는 not_found다.
fn dispatch<H: HostCall>(
    method: &str,
    params: &Value,
    host: &H,
    tr: &Translator,
    memory: &hook::Memory,
) -> Result<Value, IpcMethodError> {
    match method {
        "pi.launch" => start::handle_launch(host, params, tr, &start::OsFresh, memory),
        "pi.spawn" => start::handle_spawn(host, params, tr, &start::OsFresh, memory),
        "pi.hook" => hook::handle_hook(host, params, tr, memory),
        "pi.tell" => notify::handle_tell(host, params, tr),
        "pi.notify_done" => notify::handle_notify_done(host, params, tr),
        "pi.children" => handlers::handle_children(host, params, tr),
        "pi.parent_of" => handlers::handle_parent_of(host, params, tr),
        "pi.state" => handlers::handle_state(host, params, tr),
        "pi.kill" => handlers::handle_kill(host, params, tr),
        other => Err(IpcMethodError::not_found(other)),
    }
}

impl Plugin for PiPlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn version(&self) -> &str {
        PLUGIN_VERSION
    }

    fn create_surface(&mut self, _ctx: SurfaceCreateCtx) -> SurfaceResult {
        // pi는 호스트가 만든 일반 터미널에서 실행한다.
        SurfaceResult::default()
    }

    fn handle_ipc_method(&mut self, ctx: IpcMethodCtx) -> Result<Value, IpcMethodError> {
        dispatch(
            &ctx.method,
            &ctx.params,
            &ctx.host,
            &self.translator,
            &self.memory,
        )
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // 환경을 읽지 못하면 번역 키를 그대로 반환한다.
    let translator = PluginEnv::load()
        .ok()
        .as_ref()
        .map(Translator::from_plugin_env)
        .unwrap_or_default();
    tasty_plugin_sdk::run(PiPlugin {
        translator,
        memory: hook::Memory::default(),
    })
}

#[cfg(test)]
mod ext_tests;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod handlers_tests;
#[cfg(test)]
mod hook_tests;
#[cfg(test)]
mod manifest_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod start_tests;
