#[path = "../../common.rs"]
#[allow(dead_code)]
mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::*;
use slint::winit_030::{winit, CustomApplicationHandler, EventResult};
use slint::{ComponentHandle, Model, SharedString, VecModel};

slint::slint! {
    #[edition = "1.19"]
    import { ScrollView, ListView } from "std-widgets.slint";

    export struct BlockData { text: string, code: bool }
    export struct RowData { title: string, preview: string }

    export component BenchWindow inherits Window {
        width: 1280px;
        height: 800px;
        title: "slint-bench";
        background: #ffffff;
        in property <int> page: 0;
        in property <[BlockData]> blocks;
        in property <[RowData]> rows;
        in-out property <length> list-y: 0px;

        if page == 0: sv := ScrollView {
            width: 100%;
            height: 100%;
            content-width: self.visible-width;
            content-height: col.preferred-height;
            // Auto-scroll: keep the bottom of the content in view.
            content-y: min(0px, self.visible-height - self.content-height);
            col := VerticalLayout {
                width: sv.visible-width;
                padding: 12px;
                spacing: 8px;
                for b in root.blocks: Rectangle {
                    background: b.code ? #f0f0f0 : transparent;
                    HorizontalLayout {
                        padding: b.code ? 8px : 0px;
                        Text {
                            text: b.text;
                            wrap: word-wrap;
                            font-size: b.code ? 13px : 14px;
                            font-family: b.code ? "monospace" : "";
                            color: #000000;
                        }
                    }
                }
            }
        }

        if page == 1: ListView {
            width: 100%;
            height: 100%;
            content-y <=> root.list-y;
            for r in root.rows: Rectangle {
                height: 48px;
                VerticalLayout {
                    padding-left: 12px;
                    padding-right: 12px;
                    padding-top: 4px;
                    padding-bottom: 4px;
                    Text { text: r.title; font-size: 14px; color: #000000; overflow: elide; }
                    Text { text: r.preview; font-size: 12px; color: #666666; overflow: elide; }
                }
            }
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Startup,
    Stream,
    List,
    Idle,
}

struct State {
    ui: slint::Weak<BenchWindow>,
    blocks: Rc<VecModel<BlockData>>,
    t_main: Instant,
    report: Report,
    phase: Phase,
    stream: Stream,
    shown: Vec<(bool, String)>,
    list_offset: f32,
    frame_start: Option<Instant>,
    prev_frame: Option<(Phase, Instant)>,
    phase_start: Instant,
    phase_cpu: f64,
    idle_frames: usize,
}

impl State {
    /// Runs once a frame has been rendered; mutates the UI for the next frame.
    fn after_frame(&mut self, start: Instant) {
        let busy_ms = ms_since(start);
        let ui = self.ui.upgrade().unwrap();
        let interval = match self.prev_frame.replace((self.phase, start)) {
            Some((phase, prev)) if phase == self.phase => Some((start - prev).as_secs_f64() * 1000.0),
            _ => None,
        };
        let stats = match self.phase {
            Phase::Stream => Some(&mut self.report.stream),
            Phase::List => Some(&mut self.report.list),
            _ => None,
        };
        if let Some(stats) = stats {
            stats.busy.push(busy_ms);
            stats.intervals.extend(interval);
        }
        match self.phase {
            Phase::Startup => {
                self.report.startup_ms = process_age_ms();
                self.report.main_to_first_frame_ms = ms_since(self.t_main);
                self.phase = Phase::Stream;
                self.phase_start = Instant::now();
                self.phase_cpu = cpu_ms();
                self.stream_step();
            }
            Phase::Stream => {
                if self.stream.done() {
                    self.report.stream.wall_ms = ms_since(self.phase_start);
                    self.report.stream.cpu_ms = cpu_ms() - self.phase_cpu;
                    self.phase = Phase::List;
                    self.phase_start = Instant::now();
                    self.phase_cpu = cpu_ms();
                    ui.set_page(1);
                } else {
                    self.stream_step();
                }
            }
            Phase::List => {
                if self.list_offset >= LIST_MAX_OFFSET {
                    self.report.list.wall_ms = ms_since(self.phase_start);
                    self.report.list.cpu_ms = cpu_ms() - self.phase_cpu;
                    self.phase = Phase::Idle;
                    start_idle();
                } else {
                    self.list_offset = (self.list_offset + LIST_STEP_PX).min(LIST_MAX_OFFSET);
                    ui.set_list_y(-self.list_offset);
                }
            }
            Phase::Idle => self.idle_frames += 1,
        }
    }

    fn stream_step(&mut self) {
        let first = self.stream.step(&mut self.shown);
        for (i, (code, text)) in self.shown.iter().enumerate().skip(first) {
            let data = BlockData { text: SharedString::from(text.as_str()), code: *code };
            if i < self.blocks.row_count() {
                self.blocks.set_row_data(i, data);
            } else {
                self.blocks.push(data);
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static RENDERER_DETAIL: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Slint falls back to another renderer when the requested one cannot start, so the renderer that
/// actually drew is read back here: the software renderer has no rendering notifier, the GPU ones report
/// their graphics API, and for OpenGL the GL_RENDERER / GL_VERSION strings are queried.
fn watch_renderer(window: &slint::Window) {
    let result = window.set_rendering_notifier(|state, api| {
        if !matches!(state, slint::RenderingState::RenderingSetup) {
            return;
        }
        let mut detail = format!("{api:?}");
        if let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api {
            let f = get_proc_address(c"glGetString");
            if !f.is_null() {
                let gl_get_string: extern "system" fn(u32) -> *const std::ffi::c_char =
                    unsafe { std::mem::transmute(f) };
                for name in [0x1F01u32, 0x1F02] {
                    let p = gl_get_string(name);
                    if !p.is_null() {
                        detail.push_str(" / ");
                        detail.push_str(&unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy());
                    }
                }
            }
        }
        RENDERER_DETAIL.with(|d| *d.borrow_mut() = detail);
    });
    if let Err(e) = result {
        RENDERER_DETAIL.with(|d| *d.borrow_mut() = format!("no rendering notifier ({e:?}): software renderer"));
    }
}

fn start_idle() {
    slint::Timer::single_shot(Duration::from_millis(IDLE_SETTLE_MS), || {
        let cpu0 = cpu_ms();
        STATE.with(|s| s.borrow_mut().as_mut().unwrap().idle_frames = 0);
        slint::Timer::single_shot(Duration::from_millis(IDLE_MS), move || {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                let s = s.as_mut().unwrap();
                s.report.idle_cpu_ms = cpu_ms() - cpu0;
                s.report.idle_frames = s.idle_frames;
                s.report.final_rss_mb = rss_mb().1;
            });
            slint::quit_event_loop().unwrap();
        });
    });
}

/// Busy time of a frame = from winit's RedrawRequested (Slint renders and presents inside it) to the
/// next about_to_wait, because the software renderer does not support `set_rendering_notifier`.
struct Hook;

impl CustomApplicationHandler for Hook {
    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _winit_window: Option<&winit::window::Window>,
        _slint_window: Option<&slint::Window>,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            STATE.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.frame_start.get_or_insert_with(Instant::now);
                }
            });
        }
        EventResult::Propagate
    }

    fn about_to_wait(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) -> EventResult {
        STATE.with(|s| {
            if let Some(s) = s.borrow_mut().as_mut() {
                if let Some(start) = s.frame_start.take() {
                    s.after_frame(start);
                }
            }
        });
        EventResult::Propagate
    }
}

fn main() {
    let t_main = Instant::now();
    let renderer = std::env::args().nth(1).unwrap_or_else(|| "femtovg".to_string());
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer.clone())
        .with_winit_custom_application_handler(Hook)
        .select()
        .expect("select backend");

    let ui = BenchWindow::new().expect("create window");
    watch_renderer(ui.window());
    let blocks = Rc::new(VecModel::<BlockData>::default());
    ui.set_blocks(blocks.clone().into());
    let rows: Vec<RowData> = list_rows()
        .into_iter()
        .map(|(t, p)| RowData { title: t.into(), preview: p.into() })
        .collect();
    ui.set_rows(Rc::new(VecModel::from(rows)).into());

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            ui: ui.as_weak(),
            blocks,
            t_main,
            report: Report { toolkit: "slint", renderer, ..Default::default() },
            phase: Phase::Startup,
            stream: Stream::new(),
            shown: Vec::new(),
            list_offset: 0.0,
            frame_start: None,
            prev_frame: None,
            phase_start: Instant::now(),
            phase_cpu: 0.0,
            idle_frames: 0,
        })
    });

    ui.run().expect("run event loop");
    let mut state = STATE.with(|s| s.borrow_mut().take().unwrap());
    state.report.renderer_detail = RENDERER_DETAIL.with(|d| d.borrow().clone());
    state.report.print();
}
