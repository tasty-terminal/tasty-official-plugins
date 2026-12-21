//! 시각 없는(`time: None`) 팝업 입력에서 오류 띠 잘림 툴팁의 hover 지연.
//!
//! 호스트의 팝업·배너·attach 경로는 `RawInputWire::time`을 보내지 않을 수 있다. 그때 SDK가
//! 플러그인 단조 시계로 egui 시각을 채워야 툴팁 지연이 그린 프레임 수가 아니라 실제 시간을 따른다.
//! 이 시험은 SDK 공개 경로 [`EguiMeshPopup::run_frame`]에 시각 없는 입력을 실제 시간 간격으로
//! 보내고, 팝업 진입점 [`draw`]가 그린 오류 띠 위에서 포인터를 멈춘다.
//!
//! 판정은 프로세스 스케줄 지연에 흔들리지 않게 시간 상한 대신 다음으로 한다.
//! - 시계: 두 프레임의 egui 시각 차이가 두 `run_frame` 호출 구간으로 정한 실제 경과 범위 안이다.
//! - 이동: egui는 0.1초 위치 이력에 표본이 셋 이상일 때만 이동을 기록한다. 스케줄 지연으로 이동
//!   프레임 간격이 벌어져 마지막 이동이 기록되지 않으면 빈 곳으로 돌아가 이동 구간을 다시 보낸다.
//! - 지연: 마지막 포인터 이동 뒤 egui 경과가 `tooltip_delay`보다 짧은 프레임에는 툴팁이 없다.
//! - 표시: 지연이 찬 첫 프레임이나 그다음 프레임(처음 여는 툴팁의 크기 산정)에 툴팁이 보인다.
//!
//! 첫 표시가 실제로 얼마나 늦었는지는 판정하지 않고 `tooltip_clock:` 줄로 남긴다.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use egui::epaint::ClippedShape;
use egui::{LayerId, Order};
use tasty_plugin_protocol::{PopupSetContextParams, RawInputEventWire, RawInputWire};
use tasty_plugin_sdk::EguiMeshPopup;

use super::*;

/// 팝업 폭(논리 px, ppp 1). 아래 오류 문자열이 잘리는 폭이다.
const WIDTH: f32 = 480.0;
/// 팝업 높이. 기준 프레임 도우미 [`popup_frame`]의 화면 높이와 같다.
const HEIGHT: f32 = 640.0;
/// 정지 구간의 프레임 간격. egui가 시각 없는 입력에 더하는 1/60초와 뚜렷이 달라야
/// 프레임 수를 따르는 시계와 실제 시간을 따르는 시계가 갈린다.
const STILL_STEP: Duration = Duration::from_millis(50);
/// 이동 구간의 프레임 간격. egui는 0.1초 위치 이력에 표본이 셋 이상일 때만 이동으로 기록하므로
/// 그 창 안에 표본이 넉넉히 들도록 짧게 둔다.
const MOVE_STEP: Duration = Duration::from_millis(20);
/// 빈 곳에서 띠까지 나눠 보내는 이동 프레임 수.
const MOVE_FRAMES: usize = 8;
/// 빈 곳에서 멈춰 있는 프레임 수. 위치 이력이 정지 상태로 차도록 셋 이상이다.
const IDLE_FRAMES: usize = 4;
/// 마지막 이동이 egui에 기록될 때까지 이동 구간을 보내는 최대 횟수.
const MOVE_ATTEMPTS: usize = 5;
/// egui 시각과 호출 구간을 비교할 때의 부동소수 여유(초).
const CLOCK_EPS: f64 = 1.0e-6;
/// `time_since_last_movement`가 f32라 지연 경계에서 두는 여유(초).
const SINCE_EPS: f64 = 1.0e-4;

/// 한 패스 안에서 읽은 egui 시각, 마지막 이동 뒤 경과, 정지 여부, 툴팁 층 도형.
type PassSeen = (f64, f64, bool, Vec<ClippedShape>);

/// 한 `run_frame` 호출의 관측.
struct FrameRec {
    /// 시험 시작부터 호출 직전·직후의 실제 경과(초).
    before: f64,
    after: f64,
    /// SDK가 매긴 egui 시각.
    egui_time: f64,
    /// egui가 본 마지막 포인터 이동 뒤 경과.
    since_move: f64,
    still: bool,
    /// 툴팁 층에 오류 원문이 보인다.
    shown: bool,
    /// 이 프레임에 포인터 이동 이벤트를 보냈다.
    moved: bool,
}

struct Rig {
    popup: EguiMeshPopup,
    theme: Theme,
    tr: Translator,
    state: ViewerState,
    err: String,
    start: Instant,
    frames: Vec<FrameRec>,
}

impl Rig {
    /// 시각 없는 입력으로 한 프레임을 그린다. `to`가 있으면 그 위치로 포인터 이동을 보낸다.
    fn frame(&mut self, to: Option<Pos2>) {
        let events = to
            .map(|p| vec![RawInputEventWire::PointerMoved { x: p.x, y: p.y }])
            .unwrap_or_default();
        let params = PopupSetContextParams {
            instance_id: 1,
            width_px: WIDTH as u32,
            height_px: HEIGHT as u32,
            pixels_per_point: 1.0,
            raw_input: RawInputWire {
                time: None,
                events,
                ..Default::default()
            },
            theme: None,
            need_full_textures: false,
        };
        let seen: RefCell<Option<PassSeen>> = RefCell::new(None);
        let (theme, tr, state) = (&self.theme, &self.tr, &mut self.state);
        let before = self.start.elapsed().as_secs_f64();
        let _ = self.popup.run_frame(&params, |ctx| {
            draw(ctx, theme, state, tr);
            let (time, since, still) = ctx.input(|i| {
                (
                    i.time,
                    f64::from(i.pointer.time_since_last_movement()),
                    i.pointer.is_still(),
                )
            });
            let layers: Vec<LayerId> = ctx.memory(|m| {
                m.layer_ids()
                    .filter(|l| l.order == Order::Tooltip)
                    .collect()
            });
            let tooltip = ctx.graphics(|g| {
                layers
                    .iter()
                    .filter_map(|l| g.get(*l))
                    .flat_map(|list| list.all_entries().cloned())
                    .collect()
            });
            *seen.borrow_mut() = Some((time, since, still, tooltip));
        });
        let after = self.start.elapsed().as_secs_f64();
        let (egui_time, since_move, still, tooltip) = seen.into_inner().expect("run_ui가 돌았다");
        let shown = paint_probe::text_visible(self.popup.context(), &tooltip, &self.err, 1.0);
        self.frames.push(FrameRec {
            before,
            after,
            egui_time,
            since_move,
            still,
            shown,
            moved: to.is_some(),
        });
    }
}

/// 오류만 있는 상태(저장소 없음). 팝업은 머리줄 아래에 오류 띠를 그린다.
fn error_state(err: &str) -> ViewerState {
    ViewerState {
        error: Some(err.to_owned()),
        ..Default::default()
    }
}

/// 오류 띠의 화면 위치. 같은 상태를 SDK 없이 한 프레임 그려 띠 바탕 사각형을 찾는다.
fn band_rect(theme: &Theme, tr: &Translator, err: &str) -> Rect {
    let ctx = paint_probe::probe_context();
    let mut state = error_state(err);
    let out = popup_frame(&ctx, theme, &mut state, tr, WIDTH);
    paint_probe::collect(&ctx, &out).rect_with_fill("error band", theme.tint_danger_bg().to_egui())
}

/// 호스트가 시각을 보내지 않는 팝업에서도 오류 띠의 잘림 툴팁은 egui 지연 설정만큼 포인터가
/// 멈춘 뒤에 뜨고, 그 지연은 실제 시간으로 흐른다.
#[test]
fn error_band_tooltip_waits_for_the_delay_in_real_time_without_host_time() {
    let theme = mocha();
    let tr = translator("en");
    let err = format!("repo lost at /{}", "long-segment/".repeat(12));
    // 전제: 이 폭에서 오류가 잘려 툴팁이 달린다.
    assert!(
        hover_shows_tooltip(&theme, &err, WIDTH),
        "전제 — 폭 {WIDTH}에서 오류 {err:?}가 잘려 툴팁이 달린다"
    );
    let band = band_rect(&theme, &tr, &err);
    let x = WIDTH * 0.5;
    let on_band = egui::pos2(x, band.center().y);
    let empty = egui::pos2(x, band.bottom() + 200.0);
    assert!(empty.y < HEIGHT, "전제 — 빈 곳 {empty:?}가 팝업 안");

    let mut rig = Rig {
        popup: EguiMeshPopup::new(1),
        theme,
        tr,
        state: error_state(&err),
        err,
        start: Instant::now(),
        frames: Vec::new(),
    };
    let delay = f64::from(rig.popup.context().global_style().interaction.tooltip_delay);
    assert!(delay > 0.0, "전제 — tooltip_delay {delay}가 양수");

    // 위젯 등록.
    rig.frame(None);
    let mut attempts = 0;
    let t0 = loop {
        attempts += 1;
        // 빈 곳 정지.
        for i in 0..IDLE_FRAMES {
            std::thread::sleep(STILL_STEP);
            rig.frame((i == 0).then_some(empty));
        }
        // 빈 곳에서 띠까지 여러 프레임에 걸쳐 옮긴다. 마지막 위치만 띠 위다.
        for step in 1..=MOVE_FRAMES {
            std::thread::sleep(MOVE_STEP);
            let t = step as f32 / MOVE_FRAMES as f32;
            let p = empty.lerp(on_band, t);
            assert_eq!(
                band.contains(p),
                step == MOVE_FRAMES,
                "전제 — 이동 {step}번째 위치 {p:?}는 마지막만 띠 {band:?} 위"
            );
            rig.frame(Some(p));
        }
        let t0 = rig.frames.len() - 1;
        let since = rig.frames[t0].since_move;
        let recorded = since.is_finite() && since <= SINCE_EPS;
        if recorded || attempts == MOVE_ATTEMPTS {
            break t0;
        }
    };
    // 정지. 지연의 세 배 남짓을 상한으로 둔다(시계가 실제 시간보다 느리면 여기서 끝난다).
    let cap = (delay / STILL_STEP.as_secs_f64()).ceil() as usize * 3 + 10;
    let mut first_due: Option<usize> = None;
    for _ in 0..cap {
        std::thread::sleep(STILL_STEP);
        rig.frame(None);
        let k = rig.frames.len() - 1;
        let f = &rig.frames[k];
        if first_due.is_none() && f.still && f.since_move >= delay {
            first_due = Some(k);
        }
        if f.shown || first_due.is_some_and(|d| k > d) {
            break;
        }
    }
    let frames = &rig.frames;

    // 시계: egui 시각 차이가 두 호출 구간이 허락하는 실제 경과 안이다.
    for k in 1..frames.len() {
        for j in 0..k {
            let (a, b) = (&frames[j], &frames[k]);
            let dg = b.egui_time - a.egui_time;
            let lo = b.before - a.after;
            let hi = b.after - a.before;
            assert!(
                dg >= lo - CLOCK_EPS && dg <= hi + CLOCK_EPS,
                "시계 — 프레임 {j}→{k}: egui 시각 차 {dg:.6}초가 실제 경과 범위 [{lo:.6}, {hi:.6}] 밖 \
                 (egui {:.6}→{:.6}, 시험 시작 뒤 {:.6}→{:.6}초)",
                a.egui_time,
                b.egui_time,
                a.before,
                b.before,
            );
        }
    }

    // 전제 P: 마지막 이동 프레임에서 egui가 이동을 기록했다. 시계 판정을 통과한 뒤이므로 여기서
    // 실패하면 시계가 아니라 이동 프레임 간격(스케줄 지연)이 원인이다.
    let f0 = &frames[t0];
    assert!(f0.moved, "전제 — 프레임 {t0}가 이동 프레임");
    assert!(
        f0.since_move.is_finite() && f0.since_move <= SINCE_EPS,
        "전제 P — 이동 구간 {attempts}회 모두 egui가 마지막 이동을 기록하지 않았다(스케줄 지연). \
         마지막 회 이동 뒤 경과 {}초, 마지막 세 이동 프레임의 egui 시각 {:?}",
        f0.since_move,
        frames[t0 - 2..=t0]
            .iter()
            .map(|f| f.egui_time)
            .collect::<Vec<_>>(),
    );
    assert!(
        frames[..t0].iter().all(|f| !f.shown),
        "전제 — 띠에 닿기 전에 툴팁이 떴다"
    );

    // 지연: 이동 뒤 egui 경과가 지연보다 짧은 프레임에는 툴팁이 없다.
    for (k, f) in frames.iter().enumerate().skip(t0) {
        if f.since_move < delay - SINCE_EPS {
            assert!(
                !f.shown,
                "지연 — 프레임 {k}: 이동 뒤 egui 경과 {:.4}초 < 지연 {delay}초인데 툴팁이 보인다",
                f.since_move
            );
        }
    }

    // 표시: 지연이 찬 첫 프레임이나 그다음 프레임에 툴팁이 보인다.
    let due = first_due.unwrap_or_else(|| {
        panic!(
            "표시 — 정지 {cap}프레임 안에 지연 {delay}초가 차지 않았다(마지막 이동 뒤 egui 경과 {:.4}초, 실제 {:.4}초)",
            frames.last().map_or(f64::NAN, |f| f.since_move),
            frames.last().map_or(f64::NAN, |f| f.after - f0.before),
        )
    });
    let first_shown = frames.iter().position(|f| f.shown);
    assert!(
        first_shown.is_some_and(|s| s == due || s == due + 1),
        "표시 — 지연이 찬 프레임 {due} 또는 그다음에 툴팁이 보여야 한다(처음 보인 프레임 {first_shown:?})"
    );
    let shown = &frames[first_shown.expect("위에서 확인")];
    let last_move = frames
        .iter()
        .skip(t0)
        .take_while(|f| !f.shown)
        .map(|f| f.egui_time - f.since_move)
        .fold(f64::NEG_INFINITY, f64::max);
    let real = shown.after - f0.before;
    eprintln!(
        "tooltip_clock: delay={delay:.3}s T0_egui={:.4} T1_egui={last_move:.4} T1-T0={:.4}s \
         T2_egui={:.4} T2-T1_egui={:.4}s T2-T0_real={real:.4}s over_delay_real={:.4}s \
         frames_after_T0={} move_attempts={attempts}",
        f0.egui_time,
        last_move - f0.egui_time,
        shown.egui_time,
        shown.egui_time - last_move,
        real - delay,
        first_shown.expect("위에서 확인") - t0,
    );
}
