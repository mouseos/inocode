// Shared by slint-bench and egui-bench through `#[path]` so both measure the same way.

use std::time::Instant;

pub const WIDTH: f32 = 1280.0;
pub const HEIGHT: f32 = 800.0;
pub const STREAM_TOKENS: usize = 20_000;
pub const TOKENS_PER_FRAME: usize = 60;
pub const LIST_ROWS: usize = 10_000;
pub const ROW_HEIGHT: f32 = 48.0;
pub const LIST_STEP_PX: f32 = 800.0;
pub const LIST_MAX_OFFSET: f32 = LIST_ROWS as f32 * ROW_HEIGHT - HEIGHT;
pub const IDLE_SETTLE_MS: u64 = 500;
pub const IDLE_MS: u64 = 5_000;
/// Slint's winit backend throttles redraws with a 16 ms repeating timer; egui is paced to the same period.
pub const FRAME_PERIOD_MS: u64 = 16;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn pick<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[(self.next() as usize) % words.len()]
    }
}

const WORDS: &[&str] = &[
    "the", "model", "returns", "a", "token", "stream", "while", "the", "harness", "applies",
    "edits", "to", "files", "and", "runs", "tests", "before", "it", "reports", "results",
    "parser", "buffer", "window", "layout", "render", "frame", "scroll", "thread", "message",
    "context", "request", "response", "error", "value", "function", "module", "crate", "build",
];
const CODE_LINES: &[&str] = &[
    "let mut buf = String::with_capacity(4096);",
    "for line in reader.lines() {",
    "    let line = line?;",
    "    if line.starts_with(\"data:\") { handle(&line[5..])?; }",
    "}",
    "fn handle(chunk: &str) -> Result<(), Error> {",
    "    state.push_str(chunk.trim());",
    "    Ok(())",
];

/// One displayed block: either prose (Markdown source shown as plain text) or a fenced code block.
pub struct Block {
    pub code: bool,
    pub tokens: Vec<String>,
}

/// The scripted agent answer, pre-split into blocks; tokens keep their trailing whitespace.
pub fn answer_blocks() -> Vec<Block> {
    let mut rng = Lcg(0x5eed);
    let mut blocks = Vec::new();
    let mut total = 0;
    let mut n = 0usize;
    while total < STREAM_TOKENS {
        let mut tokens = Vec::new();
        let code = n % 4 == 3;
        if code {
            tokens.push("```rust\n".to_string());
            let lines = 4 + (rng.next() % 6) as usize;
            for _ in 0..lines {
                for (i, part) in rng.pick(CODE_LINES).split(' ').enumerate() {
                    let sep = if i == 0 { "" } else { " " };
                    tokens.push(format!("{sep}{part}"));
                }
                tokens.push("\n".to_string());
            }
            tokens.push("```".to_string());
        } else {
            if n % 8 == 0 {
                tokens.push("## ".to_string());
                for _ in 0..4 {
                    tokens.push(format!("{} ", rng.pick(WORDS)));
                }
                tokens.push("\n".to_string());
            }
            let words = 30 + (rng.next() % 60) as usize;
            for i in 0..words {
                let lead = if i > 0 && i % 25 == 0 { "\n- " } else { "" };
                tokens.push(format!("{lead}{} ", rng.pick(WORDS)));
            }
        }
        total += tokens.len();
        blocks.push(Block { code, tokens });
        n += 1;
    }
    blocks
}

/// Replays `answer_blocks` into `shown`, `TOKENS_PER_FRAME` tokens per call.
pub struct Stream {
    blocks: Vec<Block>,
    block: usize,
    token: usize,
    pub tokens_emitted: usize,
}

impl Stream {
    pub fn new() -> Self {
        Stream { blocks: answer_blocks(), block: 0, token: 0, tokens_emitted: 0 }
    }

    pub fn done(&self) -> bool {
        self.tokens_emitted >= STREAM_TOKENS || self.block >= self.blocks.len()
    }

    /// Appends the next tokens to `shown` and returns the index of the first block that changed.
    pub fn step(&mut self, shown: &mut Vec<(bool, String)>) -> usize {
        let first = shown.len().saturating_sub(1);
        for _ in 0..TOKENS_PER_FRAME {
            if self.done() {
                break;
            }
            if self.token == 0 {
                shown.push((self.blocks[self.block].code, String::new()));
            }
            let idx = shown.len() - 1;
            shown[idx].1.push_str(&self.blocks[self.block].tokens[self.token]);
            self.token += 1;
            self.tokens_emitted += 1;
            if self.token == self.blocks[self.block].tokens.len() {
                self.block += 1;
                self.token = 0;
            }
        }
        first
    }
}

pub fn list_rows() -> Vec<(String, String)> {
    let mut rng = Lcg(0x11a7);
    (0..LIST_ROWS)
        .map(|i| {
            let title = format!("Thread {i}: {} {} {}", rng.pick(WORDS), rng.pick(WORDS), rng.pick(WORDS));
            let preview: Vec<&str> = (0..24).map(|_| rng.pick(WORDS)).collect();
            (title, preview.join(" "))
        })
        .collect()
}

fn mean_p95(values: &[f64]) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let p95 = sorted[((sorted.len() as f64 * 0.95).ceil() as usize).clamp(1, sorted.len()) - 1];
    (mean, p95)
}

#[derive(Default)]
pub struct PhaseStats {
    /// Start-to-start time between consecutive frames of the phase (paced to at least 16 ms).
    pub intervals: Vec<f64>,
    /// Time the toolkit spends on one frame; see each bench for what it covers.
    pub busy: Vec<f64>,
    pub wall_ms: f64,
    pub cpu_ms: f64,
}

impl PhaseStats {
    pub fn json(&self, extra: &str) -> String {
        let (interval_mean, interval_p95) = mean_p95(&self.intervals);
        let (busy_mean, busy_p95) = mean_p95(&self.busy);
        format!(
            "{{{extra}\"frames\":{},\"wall_ms\":{:.1},\"interval_mean_ms\":{:.2},\"interval_p95_ms\":{:.2},\"busy_mean_ms\":{:.2},\"busy_p95_ms\":{:.2},\"cpu_ms\":{:.1}}}",
            self.busy.len(),
            self.wall_ms,
            interval_mean,
            interval_p95,
            busy_mean,
            busy_p95,
            self.cpu_ms
        )
    }
}

#[derive(Default)]
pub struct Report {
    pub toolkit: &'static str,
    pub renderer: String,
    /// What actually drew the frames (graphics API / adapter / GL renderer string), as reported at runtime.
    pub renderer_detail: String,
    pub startup_ms: f64,
    pub main_to_first_frame_ms: f64,
    pub stream: PhaseStats,
    pub list: PhaseStats,
    pub idle_frames: usize,
    pub idle_cpu_ms: f64,
    pub final_rss_mb: f64,
}

impl Report {
    pub fn print(&self) {
        let (peak, _) = rss_mb();
        println!(
            "{{\"toolkit\":\"{}\",\"toolkit_version\":\"{}\",\"renderer\":\"{}\",\"renderer_detail\":\"{}\",\"os\":\"{}\",\"startup_ms\":{:.1},\"main_to_first_frame_ms\":{:.1},\"stream\":{},\"list\":{},\"idle\":{{\"ms\":{},\"frames\":{},\"cpu_ms\":{:.1}}},\"peak_rss_mb\":{:.1},\"final_rss_mb\":{:.1}}}",
            self.toolkit,
            env!("TOOLKIT_VERSION"),
            self.renderer,
            self.renderer_detail.replace('\\', "\\\\").replace('"', "\\\""),
            std::env::consts::OS,
            self.startup_ms,
            self.main_to_first_frame_ms,
            self.stream.json(&format!("\"tokens\":{STREAM_TOKENS},")),
            self.list.json(&format!("\"rows\":{LIST_ROWS},")),
            IDLE_MS,
            self.idle_frames,
            self.idle_cpu_ms,
            peak,
            self.final_rss_mb
        );
    }
}

pub fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Milliseconds since the OS created this process.
#[cfg(windows)]
pub fn process_age_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    unsafe {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u, mut now) = (zero, zero, zero, zero, zero);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        GetSystemTimePreciseAsFileTime(&mut now);
        (ft(now) - ft(c)) as f64 / 10_000.0
    }
}

/// Milliseconds since the OS created this process (resolution: one clock tick, usually 10 ms).
#[cfg(target_os = "linux")]
pub fn process_age_ms() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let after_comm = &stat[stat.rfind(')').unwrap() + 2..];
    // Field 22 overall; field 3 (state) is the first one after the command name.
    let start_ticks: f64 = after_comm.split(' ').nth(19).unwrap().parse().unwrap();
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    let now_ms = ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6;
    now_ms - start_ticks / hz * 1000.0
}

/// User + kernel CPU time of the whole process, in milliseconds.
#[cfg(windows)]
pub fn cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    unsafe {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        (ft(k) + ft(u)) as f64 / 10_000.0
    }
}

#[cfg(target_os = "linux")]
pub fn cpu_ms() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

/// (peak, current) resident set size in MiB.
#[cfg(windows)]
pub fn rss_mb() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb);
        let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
        (mb(pmc.PeakWorkingSetSize), mb(pmc.WorkingSetSize))
    }
}

#[cfg(target_os = "linux")]
pub fn rss_mb() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name: &str| -> f64 {
        status
            .lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 1024.0
    };
    (field("VmHWM:"), field("VmRSS:"))
}
