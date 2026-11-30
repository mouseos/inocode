#[path = "../../common.rs"]
#[allow(dead_code)]
mod common;

use std::time::{Duration, Instant};

use common::*;
use eframe::egui;

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Startup,
    Stream,
    List,
    IdleSettle,
    Idle,
    Done,
}

struct App {
    t_main: Instant,
    report: Report,
    phase: Phase,
    stream: Stream,
    shown: Vec<(bool, String)>,
    rows: Vec<(String, String)>,
    list_offset: f32,
    list_shown: bool,
    /// Phase and start time of the previous frame; its duration is only known in the next frame.
    last_frame: Option<(Phase, Instant)>,
    phase_cpu: f64,
    phase_start: Instant,
    idle_until: Instant,
    idle_cpu: f64,
}

impl App {
    fn stats(&mut self, phase: Phase) -> Option<&mut PhaseStats> {
        match phase {
            Phase::Stream => Some(&mut self.report.stream),
            Phase::List => Some(&mut self.report.list),
            _ => None,
        }
    }

    /// Records the previous frame and advances the script; returns the phase to draw now.
    fn advance(&mut self, ctx: &egui::Context, prev_frame_ms: f64) -> Phase {
        let now = Instant::now();
        let prev = self.last_frame.take();
        if let Some((phase, _)) = prev {
            // The previous frame was presented before this call, so the phase's wall time runs to now.
            let phase_start = self.phase_start;
            if let Some(stats) = self.stats(phase) {
                stats.busy.push(prev_frame_ms);
                stats.wall_ms = (now - phase_start).as_secs_f64() * 1000.0;
            }
        }
        match self.phase {
            Phase::Startup => {
                if let Some((_, start)) = prev {
                    // The first frame has been presented: process age at its end.
                    let end_age = process_age_ms() - ms_since(start) + prev_frame_ms;
                    self.report.startup_ms = end_age;
                    self.report.main_to_first_frame_ms =
                        (start - self.t_main).as_secs_f64() * 1000.0 + prev_frame_ms;
                    self.phase = Phase::Stream;
                    self.phase_start = now;
                    self.phase_cpu = cpu_ms();
                } else {
                    ctx.request_repaint();
                }
            }
            Phase::Stream => {
                if self.stream.done() {
                    self.report.stream.cpu_ms = cpu_ms() - self.phase_cpu;
                    self.phase = Phase::List;
                    self.phase_start = now;
                    self.phase_cpu = cpu_ms();
                }
            }
            Phase::List => {
                if self.list_offset >= LIST_MAX_OFFSET {
                    self.report.list.cpu_ms = cpu_ms() - self.phase_cpu;
                    self.phase = Phase::IdleSettle;
                    self.idle_until = now + Duration::from_millis(IDLE_SETTLE_MS);
                }
            }
            Phase::IdleSettle => {
                if now >= self.idle_until {
                    self.phase = Phase::Idle;
                    self.idle_cpu = cpu_ms();
                    self.report.idle_frames = 0;
                    self.idle_until = now + Duration::from_millis(IDLE_MS);
                }
            }
            Phase::Idle => {
                if now >= self.idle_until {
                    self.report.idle_cpu_ms = cpu_ms() - self.idle_cpu;
                    self.report.final_rss_mb = rss_mb().1;
                    self.phase = Phase::Done;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    // A frame not caused by the benchmark's own wake-up at the end of the idle phase.
                    self.report.idle_frames += 1;
                }
            }
            Phase::Done => {}
        }
        if let Some((phase, start)) = prev {
            if phase == self.phase {
                if let Some(stats) = self.stats(phase) {
                    stats.intervals.push((now - start).as_secs_f64() * 1000.0);
                }
            }
        }
        match self.phase {
            Phase::Stream | Phase::List => {
                // Same pacing as Slint's 16 ms redraw throttle timer.
                let period = Duration::from_millis(FRAME_PERIOD_MS);
                ctx.request_repaint_after(period.saturating_sub(now.elapsed()));
            }
            Phase::IdleSettle | Phase::Idle => {
                ctx.request_repaint_after(self.idle_until.saturating_duration_since(now));
            }
            Phase::Startup | Phase::Done => {}
        }
        self.phase
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let start = Instant::now();
        if self.report.renderer_detail.is_empty() {
            self.report.renderer_detail = renderer_detail(frame);
        }
        let prev_frame_ms = frame.info().cpu_usage.unwrap_or(0.0) as f64 * 1000.0;
        let ctx = ui.ctx().clone();
        let phase = self.advance(&ctx, prev_frame_ms);
        match phase {
            Phase::Stream => {
                if !self.stream.done() {
                    self.stream.step(&mut self.shown);
                }
            }
            Phase::List => {
                // The first list frame shows offset 0, as in Slint.
                if self.list_shown {
                    self.list_offset = (self.list_offset + LIST_STEP_PX).min(LIST_MAX_OFFSET);
                }
                self.list_shown = true;
            }
            _ => {}
        }
        self.last_frame = Some((phase, start));

        egui::Frame::central_panel(ui.style()).fill(egui::Color32::WHITE).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if phase == Phase::Startup || phase == Phase::Stream {
                egui::ScrollArea::vertical()
                    .id_salt("stream")
                    .auto_shrink(false)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 8.0;
                            for (code, text) in &self.shown {
                                if *code {
                                    egui::Frame::new()
                                        .fill(egui::Color32::from_gray(0xf0))
                                        .inner_margin(8.0)
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(
                                                egui::RichText::new(text)
                                                    .monospace()
                                                    .size(13.0)
                                                    .color(egui::Color32::BLACK),
                                            );
                                        });
                                } else {
                                    ui.label(egui::RichText::new(text).size(14.0).color(egui::Color32::BLACK));
                                }
                            }
                        });
                    });
            } else {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .id_salt("list")
                    .auto_shrink(false)
                    .vertical_scroll_offset(self.list_offset)
                    .show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, range| {
                        for i in range {
                            let (title, preview) = &self.rows[i];
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), ROW_HEIGHT),
                                egui::Sense::hover(),
                            );
                            let inner = rect.shrink2(egui::vec2(12.0, 4.0));
                            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.add(
                                    egui::Label::new(egui::RichText::new(title).size(14.0).color(egui::Color32::BLACK))
                                        .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(preview).size(12.0).color(egui::Color32::from_gray(0x66)),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                    });
            }
        });
    }
}

/// What actually draws: the wgpu adapter and backend, or the GL_RENDERER / GL_VERSION strings.
fn renderer_detail(frame: &eframe::Frame) -> String {
    if let Some(rs) = frame.wgpu_render_state() {
        let info = rs.adapter.get_info();
        return format!("wgpu {:?} / {} / {:?} / {}", info.backend, info.name, info.device_type, info.driver);
    }
    if let Some(gl) = frame.gl() {
        use eframe::glow::HasContext;
        let (renderer, version) = unsafe {
            (gl.get_parameter_string(eframe::glow::RENDERER), gl.get_parameter_string(eframe::glow::VERSION))
        };
        return format!("OpenGL / {renderer} / {version}");
    }
    "unknown".to_string()
}

/// Hands the finished report out of `run_native`, which owns the app.
struct Wrapper {
    app: App,
    out: std::rc::Rc<std::cell::RefCell<Option<Report>>>,
}

impl eframe::App for Wrapper {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        if self.app.phase == Phase::Done && self.out.borrow().is_none() {
            *self.out.borrow_mut() = Some(std::mem::take(&mut self.app.report));
        }
    }
}

fn main() {
    let t_main = Instant::now();
    let renderer_name = std::env::args().nth(1).unwrap_or_else(|| "wgpu".to_string());
    let renderer = match renderer_name.as_str() {
        "glow" => eframe::Renderer::Glow,
        "wgpu" => eframe::Renderer::Wgpu,
        other => panic!("unknown renderer {other}"),
    };
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([WIDTH, HEIGHT])
            .with_resizable(false)
            .with_title("egui-bench"),
        renderer,
        ..Default::default()
    };
    // Frames are paced by the benchmark itself (16 ms) for both toolkits, not by vsync.
    options.glow_options.vsync = false;
    options.wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;

    let app = App {
        t_main,
        report: Report { toolkit: "egui", renderer: renderer_name, ..Default::default() },
        phase: Phase::Startup,
        stream: Stream::new(),
        shown: Vec::new(),
        rows: list_rows(),
        list_offset: 0.0,
        list_shown: false,
        last_frame: None,
        phase_cpu: 0.0,
        phase_start: Instant::now(),
        idle_until: Instant::now(),
        idle_cpu: 0.0,
    };
    let report = std::rc::Rc::new(std::cell::RefCell::new(None));
    let report_out = report.clone();
    eframe::run_native(
        "egui-bench",
        options,
        Box::new(move |_cc| Ok(Box::new(Wrapper { app, out: report_out }))),
    )
    .expect("run eframe");
    let report = report.borrow_mut().take().expect("benchmark did not finish");
    report.print();
}
