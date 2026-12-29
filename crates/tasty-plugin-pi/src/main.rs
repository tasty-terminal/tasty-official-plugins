#![forbid(unsafe_code)]

//! pi 코딩 에이전트를 Tasty에 연결하는 플러그인이다. 새 터미널에 pi를 띄우고(launch·spawn),
//! 메시지를 보내며(tell), 완료 알림 훅을 처리한다(notify-done). pi·Codex 대화가 지시한 자식의 턴 결과 본문을 그
//! 대화로 돌려주고, 저장한 본문을 result로 읽는다. pi 확장의 상태 보고는 hook이 받는다.
//! 자식 목록·부모·상태 조회와 자식 닫기는 호스트의 terminal.* IPC에 맡긴다. pi 확장은 플러그인 데이터 폴더의
//! 패키지로 pi에 등록하고 해제한다(install·uninstall).

mod caller;
mod ext;
mod handlers;
mod hook;
mod ids;
mod install;
mod line;
mod notice;
mod notify;
mod result;
mod start;

use std::sync::Arc;

use serde_json::Value;
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{
    BusHandle, HostHandle, IpcMethodCtx, IpcMethodError, Plugin, PluginEnv, SurfaceCreateCtx,
    SurfaceResult, i18n::Translator,
};

const PLUGIN_ID: &str = "com.tasty.pi";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
struct PiPlugin {
    /// 이 플러그인의 lang 폴더에서 읽은 번역 문구.
    translator: Translator,
    /// hook 처리기 기억과 결과 폴더. 요청 사이에 이어진다.
    memory: hook::Memory,
    /// 패키지 명령 처리기. 플러그인 데이터 폴더를 들고 있다.
    package: Arc<install::Installer>,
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
        "pi.tell" => notify::handle_tell(host, params, tr, memory),
        "pi.result" => result::handle_result(memory.results(), params, tr),
        "pi.notify_done" => notify::handle_notify_done(host, params, tr),
        "pi.children" => handlers::handle_children(host, params, tr),
        "pi.parent_of" => handlers::handle_parent_of(host, params, tr),
        "pi.state" => handlers::handle_state(host, params, tr),
        "pi.kill" => handlers::handle_kill(host, params, tr),
        other => Err(IpcMethodError::not_found(other)),
    }
}

/// 패키지 명령은 설치기로 보내고 나머지는 분기로 보낸다. 설치기는 답을 미룰 수 있으면 다른 스레드에서
/// 처리한다.
fn route<H: HostCall>(
    method: &str,
    params: &Value,
    host: &H,
    tr: &Translator,
    memory: &hook::Memory,
    package: &Arc<install::Installer>,
    defer: impl FnOnce() -> Option<Box<dyn install::Reply>>,
) -> Result<Value, IpcMethodError> {
    match method {
        "pi.install" => package.handle(install::Op::Install, params, defer),
        "pi.uninstall" => package.handle(install::Op::Uninstall, params, defer),
        _ => dispatch(method, params, host, tr, memory),
    }
}

impl Plugin for PiPlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn version(&self) -> &str {
        PLUGIN_VERSION
    }

    fn on_start(&mut self, _host: HostHandle, _bus: BusHandle) {
        // 셸이 읽지 못한 채 TTL을 넘긴 프롬프트 파일을 지운다.
        start::sweep_prompts_at_start(&start::OsFresh);
    }

    fn create_surface(&mut self, _ctx: SurfaceCreateCtx) -> SurfaceResult {
        // pi는 호스트가 만든 일반 터미널에서 실행한다.
        SurfaceResult::default()
    }

    fn handle_ipc_method(&mut self, mut ctx: IpcMethodCtx) -> Result<Value, IpcMethodError> {
        if ctx.method == "pi.spawn" {
            tasty_plugin_agent_common::spawn::unpack_options(&mut ctx.params, &[])?;
        }
        route(
            &ctx.method,
            &ctx.params,
            &ctx.host,
            &self.translator,
            &self.memory,
            &self.package,
            || {
                ctx.defer()
                    .map(|reply| Box::new(reply) as Box<dyn install::Reply>)
            },
        )
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // 환경을 읽지 못하면 번역 키를 그대로 반환하고, 데이터 폴더가 없어 패키지 명령은 오류가 된다.
    let env = PluginEnv::load().ok();
    let translator = || {
        env.as_ref()
            .map(Translator::from_plugin_env)
            .unwrap_or_default()
    };
    let package = install::Installer::new(
        env.as_ref().and_then(|e| e.data_dir.clone()),
        translator(),
        Arc::new(install::OsSystem),
        install::PI_CALL_LIMIT,
    );
    tasty_plugin_sdk::run(PiPlugin {
        translator: translator(),
        memory: hook::Memory::with_data_dir(env.as_ref().and_then(|e| e.data_dir.as_deref())),
        package: Arc::new(package),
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
mod install_tests;
#[cfg(test)]
mod manifest_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod result_tests;
#[cfg(test)]
mod start_tests;
#[cfg(all(test, unix))]
mod test_support;
