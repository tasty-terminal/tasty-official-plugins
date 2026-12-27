// Windows helper의 콘솔 Ctrl+C 무시만 Win32 FFI를 허용하고 나머지 unsafe 코드는 금지한다.
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg_attr(windows, deny(unsafe_code))]

//! Claude Code의 기동, 훅, 오류 감시와 텔레메트리를 제공한다.
//! 자식 터미널 관리는 호스트의 `terminal.*` IPC에 맡긴다.
//! 호스트 코드에 직접 의존하지 않고 `tasty-plugin-sdk`로 통신한다.

mod account_run;
mod auto_resume;
mod background_tasks;
mod busy;
mod checklist;
mod codex_return;
mod error_scan;
#[cfg(test)]
mod ext_cli_contrast_tests;
mod first_prompt;
mod gate;
mod gone;
mod handlers;
mod hook;
mod idle_check;
mod input_default;
mod install;
mod monitor_tasks;
mod notice;
mod notifications;
mod notify_mod;
mod profile;
mod profile_attach;
mod profile_merge;
mod prompt_files;
mod quiet_notice;
mod reboot;
mod remote;
mod retrack;
mod session_options;
mod session_start;
mod settings_check;
mod state;
mod stop_pairing;
mod task_turn;
mod task_watch;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use error_scan::ErrorScanner;
use handlers::*;
use serde_json::{Value, json};
use state::ClaudeState;
use tasty_plugin_sdk::{
    HostHandle, IpcMethodCtx, IpcMethodError, Plugin, PluginEnv, SurfaceCreateCtx, SurfaceResult,
    i18n::Translator,
};

const PLUGIN_ID: &str = "com.tasty.claude";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 보류한 Stop 의 시간 초과를 확인하는 간격. 확정이 이만큼 늦어질 수 있다.
const STOP_PAIRING_TICK: Duration = Duration::from_millis(250);

struct ClaudePlugin {
    /// 훅에서 사용하는 Claude 실행 시간 기록. 자식 목록은 호스트가 관리한다.
    state: Arc<Mutex<ClaudeState>>,
    /// 게이트가 붙은 Stop 과 그 판정의 짝. `claude-stop-pairing` 스레드가 시간 초과를 확정한다.
    pairing: Arc<Mutex<stop_pairing::StopPairing>>,
    /// Codex 부모에게 돌려보낼 결과의 경로. 훅 워커·Stop 확정 스레드·송신 스레드가 함께 쓴다.
    returns: Arc<codex_return::Returns>,
    /// 결과 송신 스레드. `on_start` 에서 시작하고, 플러그인 값이 사라질 때 멈추고 회수한다.
    return_pump: Option<codex_return::ReturnPump>,
    scanner: Arc<Mutex<ErrorScanner>>,
    /// API 오류 후 재개 예약. `claude-auto-resume` 스레드가 만기를 처리한다.
    resume: Arc<Mutex<auto_resume::ResumeTable>>,
    /// 그 스레드가 쓸 문구. `on_start` 에서 스레드로 넘긴다.
    resume_texts: auto_resume::Texts,
    /// reboot 시퀀스 진행 중인 surface 집합 — 같은 surface 중복 reboot 가드.
    rebooting: Arc<Mutex<HashSet<u32>>>,
    /// 프로필·게이트·라운드 상태를 저장하는 `TASTY_PLUGIN_DATA_DIR`.
    /// 없으면 다른 경로에 쓰지 않고 각 처리기에서 오류 또는 통과로 처리한다.
    plugin_data_dir: Option<PathBuf>,
    /// 기본 게이트의 번역된 본문. 시작할 때 한 번 읽는다.
    /// 사용자 게이트 본문은 별도 파일에서 훅 실행 때마다 읽는다.
    checklist_body: String,
    /// 사람이 읽는 IPC 에러/응답 문자열 번역용. `main()` 에서 1 회 로드해 재사용한다.
    translator: Translator,
    /// 설정 검사기. 검사 스레드에 넘길 번역기를 따로 갖는다.
    settings_check: Arc<settings_check::Checker>,
    /// 계정 실행에서 프로세스당 한 번만 내는 알림의 표지.
    account_notices: account_run::resolve::Notices,
    /// 계정 명령의 로그인 작업 표와 변경 세대.
    account_picker: tasty_account_picker::Picker,
    /// 연동 설정 창.
    setup: tasty_setup_panel::Panel,
    accounts: Arc<account_run::commands::Accounts>,
    /// 계정 불일치 배너.
    account_mismatch: account_run::mismatch::Watch,
}

impl ClaudePlugin {
    fn new(
        plugin_data_dir: Option<PathBuf>,
        checklist_body: String,
        translator: Translator,
        settings_check: settings_check::Checker,
    ) -> Self {
        let resume_texts = auto_resume::Texts {
            message: translator.t("claude.auto_resume.message").to_string(),
            limit_title: translator.t("claude.auto_resume.limit_title").to_string(),
            limit_body: translator.t("claude.auto_resume.limit_body").to_string(),
            limit_body_one: translator
                .t_count_template("claude.auto_resume.limit_body", 1)
                .to_string(),
        };
        Self {
            state: Arc::new(Mutex::new(ClaudeState::new())),
            pairing: Arc::new(Mutex::new(stop_pairing::StopPairing::default())),
            returns: Arc::new(codex_return::Returns::new(plugin_data_dir.as_deref())),
            return_pump: None,
            scanner: Arc::new(Mutex::new({
                // 재시작 전 체크는 시작 뒤 감시 루프가 되살린다. 그 전에 온 완료를 지키고 시작 시각을 기준으로 삼는다.
                let mut scanner = ErrorScanner::new();
                scanner.idle.begin_restore(std::time::Instant::now());
                scanner
            })),
            resume: Arc::new(Mutex::new(auto_resume::ResumeTable::default())),
            resume_texts,
            rebooting: Arc::new(Mutex::new(HashSet::new())),
            plugin_data_dir,
            checklist_body,
            translator,
            settings_check: Arc::new(settings_check),
            account_notices: account_run::resolve::Notices::default(),
            accounts: Arc::default(),
            account_mismatch: Default::default(),
            account_picker: tasty_account_picker::Picker::with_restart(),
            setup: Default::default(),
        }
    }
}

impl ClaudePlugin {
    /// 게이트 판정을 같은 Stop 의 상태 훅과 짝짓는다. 짝이 모이면 보류한 idle 처리를 실행한다.
    fn observe_gate_verdict(&self, host: &HostHandle, params: &Value, response: &Value) {
        let Some(session) = params.get("session_id").and_then(Value::as_str) else {
            return;
        };
        let prompt_id = params
            .get("prompt_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let settled = stop_pairing::lock_pairing(&self.pairing).verdict(
            session,
            prompt_id,
            stop_pairing::verdict_of(response),
            stop_pairing::block_cap_param(params),
            std::time::Instant::now(),
        );
        self.stop_tail(host).finish(settled);
    }

    fn stop_tail<'a>(&'a self, host: &'a HostHandle) -> hook::StopTail<'a, HostHandle> {
        hook::StopTail {
            state: &self.state,
            scanner: &self.scanner,
            resume: &self.resume,
            pairing: &self.pairing,
            returns: &self.returns,
            host,
        }
    }
}

impl Plugin for ClaudePlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn version(&self) -> &str {
        PLUGIN_VERSION
    }

    fn create_surface(&mut self, _ctx: SurfaceCreateCtx) -> SurfaceResult {
        // 자식 Claude는 호스트가 만든 일반 터미널에서 실행한다.
        SurfaceResult::default()
    }

    fn handle_ipc_method(&mut self, mut ctx: IpcMethodCtx) -> Result<Value, IpcMethodError> {
        if ctx.method == "claude.spawn" {
            tasty_plugin_agent_common::spawn::unpack_options(&mut ctx.params, &[])?;
        }
        if let Some(name) = ctx.method.strip_prefix("claude.") {
            remote::refuse_public(&ctx.host, name, &ctx.params, &self.translator)?;
        }
        match ctx.method.as_str() {
            "claude.account_run" => account_run::resolve::handle_account_run(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.account_notices,
                &self.translator,
            ),
            "claude.accounts_list" => account_run::resume::list(
                &self.accounts,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_add" | "claude.accounts_reauth" => self.accounts.begin_login(
                &ctx.host,
                &ctx.params,
                ctx.method == "claude.accounts_reauth",
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_login_status" => self.accounts.status(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_login_cancel" => self.accounts.cancel(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_login_report" => self.accounts.report(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_set_default" => {
                let dir = self.plugin_data_dir.as_deref();
                let set = self
                    .accounts
                    .set_default(&ctx.params, dir, &self.translator)?;
                dir.inspect(|dir| account_run::shell_env::sync(dir));
                Ok(set)
            }
            "claude.accounts_restart_all" => account_run::restart_all::restart_all(
                &self.rebooting,
                &ctx.host,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_delete" => self.accounts.delete(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_resume_targets" => account_run::resume::targets(
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.accounts_resume_with" => account_run::resume::resume_with(
                &self.rebooting,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            // 계정을 고른 원격 spawn의 서버 쪽. 원격 출처 호출만 받는다.
            "claude.spawn_account" => {
                let origin = account_run::remote::require_origin(&ctx.params, &self.translator)?;
                let account = account_run::resume::require_account(&ctx.params, &self.translator)?;
                remote::serve_spawn(
                    &self.scanner,
                    &self.returns,
                    &ctx.host,
                    &ctx.params,
                    &origin,
                    Some(account),
                    self.plugin_data_dir.as_deref(),
                    &self.translator,
                )
            }
            "claude.hook" => hook::handle_claude_hook(
                &self.state,
                &self.scanner,
                &self.resume,
                &self.pairing,
                &self.returns,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.checklist_hook" => {
                // 이 surface를 가진 실행의 게이트 호출만 받는다. 버린 호출은 회차 상태·보류 idle을 건드리지 않고
                // block 없음으로 끝난다.
                if account_run::entry::drops_gate_call(&ctx.host, &ctx.params) {
                    return Ok(json!({}));
                }
                let response = checklist::handle_checklist_hook(
                    &ctx.host,
                    self.plugin_data_dir.as_deref(),
                    &self.checklist_body,
                    &ctx.params,
                    &self.translator,
                )?;
                self.observe_gate_verdict(&ctx.host, &ctx.params, &response);
                Ok(response)
            }
            "claude.checklist_enable" => checklist::handle_enable(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.checklist_disable" => checklist::handle_disable(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.checklist_status" => checklist::handle_status(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            // 터미널에서 실행했고 Claude 설정에 값이 없으면 답을 미루고 사용자에게 묻는다.
            // 채널이 없으면 답을 미루지 않는다. 미룬 답은 반드시 보내야 한다.
            "claude.install" => match install::prompt_channel(&ctx.params, &self.translator)
                .map(|channel| (channel, ctx.defer()))
            {
                Some((channel, Some(reply))) => {
                    install::ask_then_install(
                        ctx.host.clone(),
                        channel,
                        ctx.params.clone(),
                        std::sync::Arc::clone(&self.settings_check),
                        reply,
                    );
                    Ok(Value::Null)
                }
                _ => install::handle_install(&ctx.params, &self.translator),
            },
            "claude.uninstall" => match install::run_uninstall(&self.translator) {
                Ok(removed) => Ok(json!({ "uninstalled": removed })),
                Err(e) => Err(IpcMethodError::new(
                    self.translator
                        .t_fmt("claude.install.uninstall_failed", &e.to_string()),
                )),
            },
            "claude.parent" => handle_parent(&ctx.host, &ctx.params, &self.translator),
            "claude.state" => handle_state(&ctx.host, &ctx.params, &self.translator),
            "claude.children" => {
                handle_children(&self.returns, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.kill" => handle_kill(
                &self.scanner,
                &self.returns,
                &ctx.host,
                &ctx.params,
                &self.translator,
            ),
            "claude.broadcast" => {
                handle_broadcast(&self.returns, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.tell" => idle_check::handle_tell_with_idle_check(
                &self.scanner,
                &self.returns,
                &self.pairing,
                &ctx.host,
                &ctx.params,
                &self.translator,
            ),
            "claude.idle_check" => idle_check::handle_idle_check(
                &self.scanner,
                &ctx.host,
                &ctx.params,
                &self.translator,
            ),
            // attach 서버에서 온 원격 자식의 턴 결과. 이 처리 안에서 claude namespace 를 다시 부르지 않는다.
            "claude.remote_receive" => {
                let response =
                    remote::receive(&self.returns, &ctx.host, &ctx.params, &self.translator)?;
                idle_check::after_remote_receive(
                    &self.scanner,
                    &self.returns,
                    &ctx.host,
                    &ctx.params,
                    &response,
                );
                Ok(response)
            }
            "claude.codex_returns" => {
                codex_return::handle_returns(&self.returns, &ctx.params, &self.translator)
            }
            "claude.remote_results" => {
                codex_return::handle_remote_results(&self.returns, &ctx.params, &self.translator)
            }
            "claude.notify_done" => {
                handle_notify_done(&self.scanner, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.notify_error" => {
                handle_notify_error(&self.scanner, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.notify_stop_failure" => {
                handle_notify_stop_failure(&self.scanner, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.notify_quiet_release" => quiet_notice::handle_notify_quiet_release(
                &self.scanner,
                &ctx.host,
                &ctx.params,
                &self.translator,
            ),
            "claude.quiet" => {
                quiet_notice::handle_quiet(&self.scanner, &ctx.host, &ctx.params, &self.translator)
            }
            "claude.launch" => handle_launch(
                &self.scanner,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.respawn" => handle_respawn(
                &self.scanner,
                &self.returns,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.spawn" => handle_spawn(
                &self.scanner,
                &self.returns,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.reboot" => reboot::handle_reboot(
                &self.rebooting,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            // reboot과 같은 진행 중 집합을 사용해 같은 자식의 중복 실행을 막는다.
            "claude.child_profile" => handle_child_profile(
                &self.rebooting,
                &ctx.host,
                &ctx.params,
                self.plugin_data_dir.as_deref(),
                &self.translator,
            ),
            "claude.profile_register" => profile::handle_register(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.profile_unregister" => profile::handle_unregister(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.profile_list" => profile::handle_list(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.profile_show" => profile::handle_show(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.profile_current" => profile::handle_current(
                self.plugin_data_dir.as_deref(),
                &ctx.host,
                &ctx.params,
                &self.translator,
            ),
            "claude.gate_register" => gate::handle_register(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.gate_unregister" => gate::handle_unregister(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.gate_list" => gate::handle_list(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            "claude.gate_show" => gate::handle_show(
                self.plugin_data_dir.as_deref(),
                &ctx.params,
                &self.translator,
            ),
            // 설치판 실행이 길어질 수 있으므로 답을 미뤄 다른 스레드에서 검사한다.
            "claude.settings_check" => {
                settings_check::handle(&self.settings_check, &ctx.host, &ctx.params, || {
                    ctx.defer()
                        .map(|reply| Box::new(reply) as Box<dyn settings_check::Reply>)
                })
            }
            other => Err(IpcMethodError::not_found(other)),
        }
    }

    fn open_popup(
        &mut self,
        ctx: tasty_plugin_sdk::PopupOpenCtx,
    ) -> tasty_plugin_sdk::PopupOpenResult {
        if ctx.popup_id == tasty_setup_panel::ID {
            self.setup
                .open(ctx.instance_id, install::setup_fields(&self.translator));
        }
        Default::default()
    }

    fn paint_popup(&mut self, ctx: tasty_plugin_sdk::PopupSetContextCtx) {
        use serde_json::json;
        use tasty_account_picker::Request;
        let tr = &self.translator;
        if self.setup.owns(ctx.params.instance_id) {
            let labels = tasty_setup_panel::Labels {
                title: tr.t("setup.title"),
                description: tr.t("setup.description"),
                apply: tr.t("setup.apply"),
                close: tr.t("picker.close"),
            };
            // CLI의 install과 같은 처리를 쓴다.
            self.setup.paint(ctx, labels, |params| {
                install::handle_install(params, tr)
                    .map(|_| tr.t("setup.written").to_owned())
                    .map_err(|e| e.message)
            });
            return;
        }
        let host = ctx.host.clone();
        let dir = self.plugin_data_dir.as_deref();
        let (accounts, rebooting) = (&self.accounts, &self.rebooting);
        self.account_picker.paint(ctx, tr, |request| match request {
            Request::List => accounts.list(&host, dir, tr),
            Request::Select(id) => {
                let set = accounts.set_default(&json!({"account": id}), dir, tr)?;
                dir.inspect(|dir| account_run::shell_env::sync(dir));
                Ok(set)
            }
            Request::Add(name) => {
                accounts.begin_login(&host, &json!({"name": name}), false, dir, tr)
            }
            Request::Reauth(id) => {
                accounts.begin_login(&host, &json!({"account": id}), true, dir, tr)
            }
            Request::Restart => account_run::restart_all::restart_all(rebooting, &host, dir, tr),
            Request::Status(job) => accounts.status(&host, &json!({"job": job}), dir, tr),
            Request::Cancel(job) => accounts.cancel(&host, &json!({"job": job}), dir, tr),
        });
    }

    fn on_popup_closed(&mut self, ctx: tasty_plugin_sdk::PopupClosedCtx) {
        self.setup.close(ctx.instance_id);
        self.account_picker.close(ctx.instance_id);
    }

    fn on_event(&mut self, ctx: tasty_plugin_sdk::EventDispatchCtx) {
        if ctx.envelope.key != "surface.focused" {
            return;
        }
        let surface = ctx.envelope.payload["surface_id"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok());
        if let (Some(surface), Some(dir)) = (surface, self.plugin_data_dir.as_deref()) {
            self.account_mismatch
                .focused(surface, dir, &self.translator);
        }
    }

    fn paint_banner(&mut self, ctx: tasty_plugin_sdk::BannerSetContextCtx) {
        self.account_mismatch.paint(&ctx);
    }

    fn on_banner_closed(&mut self, ctx: tasty_plugin_sdk::BannerClosedCtx) {
        self.account_mismatch.closed(ctx.instance_id, ctx.reason);
    }

    fn on_start(&mut self, host: HostHandle, bus: tasty_plugin_sdk::BusHandle) {
        // 이 플러그인의 다른 스레드를 띄우기 전에 응답을 기다려 부른다. 예산 안에 응답을 받았으면 호출 줄은
        // on_start 반환 전에 나갔다. 기다리는 범위와 예외(예산을 넘긴 뒤의 송신)는 함수 문서에 있고, 결과는 함수
        // 안에서 로그로 남긴다.
        input_default::register_input_default_within_limit(host.clone());
        tasty_setup_panel::declare(&host);
        account_run::shell_fn::refresh();
        tasty_account_picker::declare(&host);
        self.account_mismatch.start(&host);
        if let Err(e) = bus.subscribe("surface.focused") {
            tracing::warn!("claude account banner: focus events not subscribed: {e}");
        }
        // 재시작 전 로그인 작업을 복구한다. 로그인 터미널 조회가 호스트 응답을 기다리므로 따로 돈다.
        if let Some(data_dir) = self.plugin_data_dir.clone() {
            let (accounts, recover_host) = (self.accounts.clone(), host.clone());
            if let Err(e) = std::thread::Builder::new()
                .name("claude-accounts-recover".into())
                .spawn(move || {
                    accounts.recover(&recover_host, &data_dir);
                    account_run::shell_env::sync(&data_dir);
                })
            {
                tracing::warn!("claude accounts: recovery thread not started: {e}");
            }
        }
        let (state, scanner, resume, pairing, returns) = (
            self.state.clone(),
            self.scanner.clone(),
            self.resume.clone(),
            self.pairing.clone(),
            self.returns.clone(),
        );
        let pairing_host = host.clone();
        let first_prompt_texts = first_prompt::Texts::load(&self.translator);
        // 송신 스레드는 응답 상한을 짧게 둔 핸들을 쓴다. 느린 Codex 가 한 요청에 오래 묶어 두지 않는다.
        let mut deliver_host = host.clone();
        deliver_host.timeout = codex_return::DELIVER_CALL_TIMEOUT;
        self.return_pump = codex_return::ReturnPump::start(self.returns.clone(), deliver_host);
        std::thread::Builder::new()
            .name("claude-stop-pairing".into())
            .spawn(move || {
                stop_pairing_loop(
                    &state,
                    &scanner,
                    &resume,
                    &pairing,
                    &returns,
                    &pairing_host,
                    &first_prompt_texts,
                )
            })
            .expect("spawn claude-stop-pairing thread");
        // 등록된 최상위·자식 터미널을 별도 스레드에서 주기적으로 확인한다.
        let scanner = self.scanner.clone();
        let resume = self.resume.clone();
        let resume_host = host.clone();
        let resume_texts = self.resume_texts.clone();
        let idle_template = self
            .translator
            .t("claude.notify.idle_check_message")
            .to_string();
        // 스레드 생성 실패 시 이 플러그인 프로세스를 패닉으로 종료한다.
        std::thread::Builder::new()
            .name("claude-error-scan".into())
            .spawn(move || error_scan_loop(scanner, host, idle_template))
            .expect("spawn claude-error-scan thread");
        // terminal.tell 응답을 기다리는 동안 오류 감시가 멈추지 않도록 스레드를 나눈다.
        std::thread::Builder::new()
            .name("claude-auto-resume".into())
            .spawn(move || auto_resume::run_loop(resume, resume_host, resume_texts))
            .expect("spawn claude-auto-resume thread");
        // 다음 실행을 기다리지 않고, 읽히지 않은 채 TTL을 넘긴 프롬프트 파일을 지운다.
        prompt_files::sweep_at_start();
    }
}

/// 판정이 [`stop_pairing::GATE_DECISION_TIMEOUT`] 안에 모이지 않은 Stop 을 확정한다.
/// 접수 뒤 제출이 보이지 않은 첫 프롬프트의 알림도 여기서 낸다. 훅 처리 안에서 기다리지 않기 위해서다.
fn stop_pairing_loop(
    state: &Mutex<ClaudeState>,
    scanner: &Arc<Mutex<ErrorScanner>>,
    resume: &Mutex<auto_resume::ResumeTable>,
    pairing: &Mutex<stop_pairing::StopPairing>,
    returns: &codex_return::Returns,
    host: &HostHandle,
    first_prompt_texts: &first_prompt::Texts,
) {
    let tail = hook::StopTail {
        state,
        scanner,
        resume,
        pairing,
        returns,
        host,
    };
    loop {
        std::thread::sleep(STOP_PAIRING_TICK);
        let expired = stop_pairing::lock_pairing(tail.pairing).expire(std::time::Instant::now());
        tail.finish_expired(expired);
        first_prompt::expire(state, host, first_prompt_texts, std::time::Instant::now());
    }
}

fn error_scan_loop(scanner: Arc<Mutex<ErrorScanner>>, host: HostHandle, idle_template: String) {
    // 회차마다 메서드별 호출 수를 세어 다음 회차까지 쉴 시간을 정한다. 시작 복원도 한 회차로 센다.
    let counting = error_scan::pace::CountingHost::new(&host);
    let mut pace = error_scan::pace::Pace::default();
    let start = std::time::Instant::now();
    // 재시작 전부터 있던 Claude 터미널을 다시 감시한다.
    let restored = retrack::retrack(&counting, &scanner);
    tracing::info!("claude retrack: {restored} surface(s) watched again after start");
    let restored = idle_check::restore_all(&scanner, &counting);
    tracing::info!("claude idle check: {restored} check(s) restored after start");
    pace.record(start, &counting.take_counts());
    let mut gap = pace.gap(std::time::Instant::now());
    loop {
        std::thread::sleep(gap);
        let start = std::time::Instant::now();
        error_scan::scan_round(&scanner, &counting, &idle_template, start);
        pace.record(start, &counting.take_counts());
        gap = pace.gap(std::time::Instant::now());
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if let Some(mode) = mode
        .as_deref()
        .filter(|m| *m == "run" || *m == "login" || *m == account_run::shell_fn::MODE)
    {
        // 계정 실행 helper는 사용자의 터미널에서 실행된다. 경고 이상만 시각·모듈 없이 stderr로 내
        // 사용자가 원인 문장을 그대로 읽게 한다.
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
            .with_writer(std::io::stderr)
            .without_time()
            .with_target(false)
            .with_ansi(false)
            .init();
        let rest: Vec<std::ffi::OsString> = args.collect();
        std::process::exit(if mode == "run" {
            account_run::helper::main(&rest)
        } else if mode == "login" {
            account_run::login::main(&rest)
        } else {
            account_run::shell_fn::main(&rest)
        });
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // SDK 연결에 쓰는 환경에서 여기서는 데이터 경로와 번역 설정을 읽는다.
    // 데이터 경로가 없으면 None을 넘겨 저장 요청을 거부한다.
    let env = PluginEnv::load().ok();
    let plugin_data_dir = env.as_ref().and_then(|e| e.data_dir.clone());
    // 환경을 읽지 못하면 번역 키를 그대로 반환한다. 번역기는 복제할 수 없어 설정 검사용을 따로 만든다.
    let load_translator = || {
        env.as_ref()
            .map(Translator::from_plugin_env)
            .unwrap_or_default()
    };
    let translator = load_translator();
    let settings_check = settings_check::Checker::new(load_translator());
    // 기본 게이트 본문은 활성 언어로 한 번만 읽는다.
    let checklist_body = translator.t("claude.checklist.body").to_string();
    tasty_plugin_sdk::run(ClaudePlugin::new(
        plugin_data_dir,
        checklist_body,
        translator,
        settings_check,
    ))
}
