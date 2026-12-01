#![forbid(unsafe_code)]

//! pi 코딩 에이전트를 Tasty에 연결하는 플러그인이다. 지금은 IPC namespace `pi`만 선언하고,
//! 사용자가 부를 수 있는 명령은 아직 없다.

use serde_json::Value;
use tasty_plugin_sdk::{IpcMethodCtx, IpcMethodError, Plugin, SurfaceCreateCtx, SurfaceResult};

const PLUGIN_ID: &str = "com.tasty.pi";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
struct PiPlugin;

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
        Err(IpcMethodError::not_found(&ctx.method))
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    tasty_plugin_sdk::run(PiPlugin)
}

#[cfg(test)]
mod manifest_tests;
