//! Desktop window: discovery, pairing, and live link stats.
//!
//! Threading rule that keeps audio fast: the UDP receive loop runs
//! on its own thread and never calls into the UI. It writes plain
//! numbers into shared atomics a few times per second; a UI timer
//! reads them. The hot path allocates nothing and locks nothing.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::{ModelRc, Timer, TimerMode, VecModel};
use sout_network::{discover, shared_stop_flag, AudioReceiver, ControlChannel, DiscoveredPhone};
use sout_protocol::Control;

use crate::vmic;

slint::include_modules!();

/// Numbers the streaming thread publishes for the UI timer.
/// Atomics only: the writer never waits for the reader.
#[derive(Default)]
struct LiveStats {
    frames: AtomicU64,
    lost: AtomicU64,
    jitter_us: AtomicU64,
    // Voice level 0..1000, sampled from every tenth frame so the
    // meter costs one RMS pass per 100 ms, not per frame.
    level_milli: AtomicU32,
    // Unix seconds when streaming started; 0 while idle. The UI
    // timer turns it into the elapsed clock, so no thread sleeps
    // just to count seconds.
    started_at: AtomicU64,
}

/// Everything the window callbacks share. Phones live behind a mutex
/// because discovery replaces the whole list at once; that happens
/// on user action, never on the audio path.
struct AppState {
    phones: Mutex<Vec<DiscoveredPhone>>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    live: Arc<LiveStats>,
}

pub fn run() {
    let window = MainWindow::new().expect("window opens");
    let state = Arc::new(AppState {
        phones: Mutex::new(Vec::new()),
        stop: Mutex::new(None),
        live: Arc::new(LiveStats::default()),
    });

    // Refresh: browse mDNS on a worker thread, publish the list.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_refresh(move || start_discovery(&weak, &state));
    }

    // Connect: the whole session (pair, stream, stop) runs on one
    // worker thread; the UI only reflects its state changes.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_connect(move |index| {
            let phone = state
                .phones
                .lock()
                .ok()
                .and_then(|phones| phones.get(index as usize).cloned());
            if let Some(phone) = phone {
                start_session(&weak, &state, phone);
            }
        });
    }

    // Stop just flips the flag the receive loop already polls.
    {
        let state = state.clone();
        window.on_stop_stream(move || {
            if let Ok(stop) = state.stop.lock() {
                if let Some(flag) = stop.as_ref() {
                    flag.store(true, Ordering::Relaxed);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_window(move || {
            if let Some(window) = weak.upgrade() {
                let _ = window.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let weak = window.as_weak();
        window.on_minimize_window(move || {
            if let Some(window) = weak.upgrade() {
                window.window().set_minimized(true);
            }
        });
    }

    // The stats timer: 10 reads per second of plain atomics. This is
    // the only bridge from the audio thread to the screen.
    let timer = Timer::default();
    {
        let weak = window.as_weak();
        let live = state.live.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(window) = weak.upgrade() {
                if window.get_screen().as_str() != "streaming" {
                    return;
                }
                let frames = live.frames.load(Ordering::Relaxed);
                let lost = live.lost.load(Ordering::Relaxed);
                let total = frames + lost;
                let loss = if total == 0 {
                    0.0
                } else {
                    lost as f64 * 100.0 / total as f64
                };
                window.set_stat_lost(format!("{lost} ({loss:.2}%)").into());
                window.set_stat_jitter(
                    format!(
                        "{:.2} ms",
                        live.jitter_us.load(Ordering::Relaxed) as f64 / 1000.0
                    )
                    .into(),
                );
                window.set_level(live.level_milli.load(Ordering::Relaxed) as f32 / 1000.0);
                let started = live.started_at.load(Ordering::Relaxed);
                if started > 0 {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(started);
                    let secs = now.saturating_sub(started);
                    window.set_elapsed(format!("{:02}:{:02}", secs / 60, secs % 60).into());
                }
            }
        });
    }

    start_discovery(&window.as_weak(), &state);
    window.run().expect("event loop runs");
}

/// Browses for phones and swaps the list in when done.
fn start_discovery(weak: &slint::Weak<MainWindow>, state: &Arc<AppState>) {
    set_screen(weak, "discovering", "جارٍ البحث عن موبايلك على الشبكة");
    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || match discover(Duration::from_secs(4)) {
        Ok(phones) => {
            let rows: Vec<PhoneRow> = phones
                .iter()
                .map(|phone| PhoneRow {
                    name: phone.name.clone().into(),
                    detail: format!("{} · على نفس الشبكة", phone.address.ip()).into(),
                })
                .collect();
            if let Ok(mut slot) = state.phones.lock() {
                *slot = phones;
            }
            let count = rows.len();
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.set_phones(ModelRc::new(VecModel::from(rows)));
                window.set_screen("phones".into());
                window.set_status_line(if count == 0 {
                    "الهاتف غير متصل".into()
                } else {
                    "اختر موبايلك للبدء".into()
                });
            });
        }
        Err(error) => show_error(&weak, format!("البحث فشل: {error}")),
    });
}

/// One full session: pair with Allow, measure, stream until Stop.
fn start_session(weak: &slint::Weak<MainWindow>, state: &Arc<AppState>, phone: DiscoveredPhone) {
    let code = pairing_code();
    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        if let Err(message) = session(&weak, &state, &phone, &code) {
            show_error(&weak, message);
        }
    });
}

fn session(
    weak: &slint::Weak<MainWindow>,
    state: &Arc<AppState>,
    phone: &DiscoveredPhone,
    code: &str,
) -> Result<(), String> {
    // Show the code before connecting, so the user can compare the
    // moment the phone asks.
    {
        let code = code.to_string();
        let name = phone.name.clone();
        let _ = weak.upgrade_in_event_loop(move |window| {
            window.set_pair_code(code.into());
            window.set_phone_name(name.into());
            window.set_screen("connecting".into());
            window.set_status_line("بانتظار الموافقة".into());
        });
    }

    let mut control = ControlChannel::connect(phone.address)
        .map_err(|_| "مش قادر أوصل للموبايل. تأكد إنه على نفس الواي فاي.".to_string())?;
    let pc_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".into());
    control
        .send(&Control::Hello {
            pc_name,
            code: code.to_string(),
        })
        .map_err(|_| "الاتصال اتقطع قبل ما نبدأ.".to_string())?;

    // Allow is a human decision; give it a generous but bounded wait.
    let _ = control.set_read_timeout(Some(Duration::from_secs(60)));
    match control.receive() {
        Ok(Some(Control::Accept)) => {}
        Ok(_) => return Err("الموبايل رفض الاتصال أو الوقت خلص. جرّب تاني.".into()),
        Err(_) => return Err("الموبايل ما ردش. افتح SŌT عليه وجرّب تاني.".into()),
    }
    let _ = control.set_read_timeout(None);

    // Half the control RTT approximates one-way network latency.
    let one_way_ms = control
        .ping_rtt(0)
        .map(|rtt| rtt.as_secs_f64() * 500.0)
        .ok();
    let rtt_line = one_way_ms
        .map(|ms| format!("{:.1} ms", ms * 2.0))
        .unwrap_or_else(|| "—".into());

    let mut receiver = AudioReceiver::bind().map_err(|_| "مش قادر أفتح منفذ الصوت.".to_string())?;
    control
        .send(&Control::Start {
            udp_port: receiver.port(),
        })
        .map_err(|_| "الموبايل ما بدأش البث.".to_string())?;

    // The phone reports its capture engine and buffer depth; together
    // with the network estimate this is the mouth-to-PC budget.
    let (capture_line, latency_line) = capture_report(&mut control, one_way_ms);

    // Feed the virtual microphone from the same frames the meter
    // samples. Missing cable is guidance, never a session failure.
    let ring = vmic::new_ring();
    let (virtual_mic, mic_status) = vmic::start(ring.clone());
    let mic_line = match mic_status {
        vmic::MicStatus::Live(text) | vmic::MicStatus::Missing(text) => text,
    };

    let stop = shared_stop_flag();
    if let Ok(mut slot) = state.stop.lock() {
        *slot = Some(stop.clone());
    }
    state.live.frames.store(0, Ordering::Relaxed);
    state.live.lost.store(0, Ordering::Relaxed);
    state.live.jitter_us.store(0, Ordering::Relaxed);
    state.live.level_milli.store(0, Ordering::Relaxed);
    state.live.started_at.store(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        Ordering::Relaxed,
    );

    {
        let name = phone.name.clone();
        let _ = weak.upgrade_in_event_loop(move |window| {
            window.set_screen("streaming".into());
            window.set_status_line(format!("متصل بـ {name}").into());
            window.set_stat_rtt(rtt_line.into());
            window.set_stat_latency(latency_line.into());
            window.set_capture_line(capture_line.into());
            window.set_mic_line(mic_line.into());
        });
    }

    // The hot path. Frames only feed the level sampler every tenth
    // one; stats snapshots land in atomics four times per second.
    let live = state.live.clone();
    let mut since_sample = 0u32;
    receiver.run_observed(
        &stop,
        Duration::from_millis(250),
        |frame| {
            vmic::push_frame(&ring, frame);
            since_sample += 1;
            if since_sample == 10 {
                since_sample = 0;
                live.level_milli
                    .store(level_milli(frame), Ordering::Relaxed);
            }
        },
        |stats| {
            live.frames.store(stats.received, Ordering::Relaxed);
            live.lost.store(stats.lost, Ordering::Relaxed);
            live.jitter_us
                .store(stats.jitter_us as u64, Ordering::Relaxed);
        },
    );

    // Dropping the feed restores the previous default microphone.
    drop(virtual_mic);
    state.live.started_at.store(0, Ordering::Relaxed);
    let _ = control.send(&Control::Stop);
    if let Ok(mut slot) = state.stop.lock() {
        *slot = None;
    }
    // Back to the list, freshly browsed: the phone re-advertises
    // after a session, so it should be right there again.
    start_discovery(weak, state);
    Ok(())
}

/// Reads the phone's STREAMING report and formats the latency budget:
/// capture buffer + one 10 ms frame + one-way network. The two
/// clocks are not synced, so summing known stages is the honest
/// estimate, same as the CLI prints.
fn capture_report(control: &mut ControlChannel, one_way_ms: Option<f64>) -> (String, String) {
    let _ = control.set_read_timeout(Some(Duration::from_secs(1)));
    let message = control.receive().ok().flatten();
    let _ = control.set_read_timeout(None);
    let Some(Control::Streaming {
        engine,
        sample_rate,
        burst_frames,
        buffer_frames,
        sharing,
        path,
    }) = message
    else {
        return (
            "محرك الالتقاط مش معروف (نسخة موبايل قديمة)".into(),
            "—".into(),
        );
    };
    let line = format!(
        "Capture {engine} at {sample_rate} Hz, burst {burst_frames}, \
         buffer {buffer_frames}, {sharing}, {path} path"
    );
    if sample_rate == 0 || burst_frames == 0 {
        return (line, "—".into());
    }
    // Capture delay tracks one burst, not buffer capacity:
    // AAudio keeps input buffers drained, so the 4096-frame
    // capacity is headroom. Counting it as delay overstated
    // mouth-to-PC by ~85 ms on the target phone.
    let capture_ms = f64::from(burst_frames) * 1000.0 / f64::from(sample_rate);
    let total = capture_ms + 10.0 + one_way_ms.unwrap_or(0.0);
    (line, format!("≈ {total:.1} ms"))
}

/// RMS level of one PCM frame, scaled to 0..1000 with headroom so
/// normal speech fills most of the meter without pinning it.
fn level_milli(frame: &[u8]) -> u32 {
    let mut sum = 0f64;
    let mut count = 0usize;
    let mut index = 0;
    while index + 1 < frame.len() {
        let sample = i16::from_le_bytes([frame[index], frame[index + 1]]) as f64 / 32768.0;
        index += 2;
        sum += sample * sample;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    let rms = (sum / count as f64).sqrt();
    ((rms * 2800.0) as u32).min(1000)
}

fn pairing_code() -> String {
    // Display-only comparison code for this slice; the secure
    // pairing protocol replaces it before release.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:06}", nanos % 1_000_000)
}

fn set_screen(weak: &slint::Weak<MainWindow>, screen: &str, status: &str) {
    let screen = screen.to_string();
    let status = status.to_string();
    let _ = weak.upgrade_in_event_loop(move |window| {
        window.set_screen(screen.into());
        window.set_status_line(status.into());
    });
}

fn show_error(weak: &slint::Weak<MainWindow>, message: String) {
    let _ = weak.upgrade_in_event_loop(move |window| {
        window.set_screen("error".into());
        window.set_status_line("حدث خطأ".into());
        window.set_error_line(message.into());
    });
}
