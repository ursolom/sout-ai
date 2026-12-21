//! Desktop window: discovery, pairing, and live link stats.
//!
//! Threading rule that keeps audio fast: the UDP receive loop runs
//! on its own thread and never calls into the UI. It writes plain
//! numbers into shared atomics a few times per second; a UI timer
//! reads them. The hot path allocates nothing and locks nothing.
//!
//! State rule that keeps the window honest: one screen at a time,
//! every screen names its state, its next action, and its way out.
//! Searches and pairing waits can always be cancelled, a cancel is
//! never reported as an error, and a stale search result can never
//! overwrite a newer screen.

use std::cell::Cell;
use std::io::ErrorKind;
use std::net::{Shutdown, TcpStream};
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
    // Bumped on every search and every cancel. A search thread
    // that finishes with an old generation drops its result
    // instead of repainting a screen the user already left.
    generation: AtomicU64,
    // One session at a time: a double tap on a phone row, or a tap
    // while pairing is already waiting, must not open a second
    // control channel to the same phone.
    session_active: AtomicBool,
    // Set by the Cancel button while pairing waits for Allow.
    // The session thread checks it to tell "the user stepped
    // back" apart from "the network broke".
    cancel_pairing: Arc<AtomicBool>,
    // Socket handle for interrupting that wait; see
    // ControlChannel::shutdown_handle.
    pairing_socket: Mutex<Option<TcpStream>>,
}

pub fn run() {
    let window = MainWindow::new().expect("window opens");
    let state = Arc::new(AppState {
        phones: Mutex::new(Vec::new()),
        stop: Mutex::new(None),
        live: Arc::new(LiveStats::default()),
        generation: AtomicU64::new(0),
        session_active: AtomicBool::new(false),
        cancel_pairing: Arc::new(AtomicBool::new(false)),
        pairing_socket: Mutex::new(None),
    });

    // Refresh: browse mDNS on a worker thread, publish the list.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_refresh(move || {
            // A refresh must never repaint over a live session.
            if !state.session_active.load(Ordering::SeqCst) {
                start_discovery(&weak, &state);
            }
        });
    }

    // Connect: the whole session (pair, stream, stop) runs on one
    // worker thread; the UI only reflects its state changes.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_connect(move |index| {
            if state.session_active.swap(true, Ordering::SeqCst) {
                return;
            }
            let phone = state
                .phones
                .lock()
                .ok()
                .and_then(|phones| phones.get(index as usize).cloned());
            match phone {
                Some(phone) => {
                    // Disown any search still running: its result
                    // must not repaint over the pairing screen.
                    state.generation.fetch_add(1, Ordering::SeqCst);
                    start_session(&weak, &state, phone)
                }
                None => state.session_active.store(false, Ordering::SeqCst),
            }
        });
    }

    // Stop flips the flag the receive loop already polls, and the
    // window says so at once: restoring the previous microphone
    // and re-discovering takes a moment, and that moment should
    // read as "stopping", not as a frozen streaming screen.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_stop_stream(move || {
            if let Ok(slot) = state.stop.lock() {
                if let Some(flag) = slot.as_ref() {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            set_screen(
                &weak,
                "stopping",
                "جارٍ إيقاف الميكروفون",
                "بنرجّع المايك الافتراضي اللي كان قبل الجلسة.",
            );
        });
    }

    // Cancel while pairing waits: flag first, then shut the socket
    // down so the blocked read returns immediately. The session
    // thread sees the flag and walks back to discovery quietly.
    {
        let state = state.clone();
        window.on_cancel_connect(move || {
            state.cancel_pairing.store(true, Ordering::SeqCst);
            if let Ok(slot) = state.pairing_socket.lock() {
                if let Some(socket) = slot.as_ref() {
                    let _ = socket.shutdown(Shutdown::Both);
                }
            }
        });
    }

    // Cancel a search: the browse thread cannot be interrupted,
    // so its result is disowned by generation and the window goes
    // back to whatever list it already had.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_cancel_discovery(move || {
            state.generation.fetch_add(1, Ordering::SeqCst);
            let count = state.phones.lock().map(|p| p.len()).unwrap_or(0);
            show_phone_list(&weak, count);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_close_window(move || {
            // Closing mid-session still owes the phone a stop and
            // Windows its previous default microphone; flipping
            // the flags lets the session thread do both on its
            // way out instead of dying with the window.
            state.cancel_pairing.store(true, Ordering::SeqCst);
            if let Ok(slot) = state.stop.lock() {
                if let Some(flag) = slot.as_ref() {
                    flag.store(true, Ordering::Relaxed);
                }
            }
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
        // Smoothed meter level, UI-side only: fast attack so a
        // syllable shows at once, slower release so the meter
        // settles instead of flickering between frames.
        let shown_level = Cell::new(0.0f32);
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if window.get_screen().as_str() != "streaming" {
                shown_level.set(0.0);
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
            window.set_stat_lost(isolate(&format!("{lost} ({loss:.2}%)")).into());
            window.set_stat_jitter(
                isolate(&format!(
                    "{:.2} ms",
                    live.jitter_us.load(Ordering::Relaxed) as f64 / 1000.0
                ))
                .into(),
            );
            let target = live.level_milli.load(Ordering::Relaxed) as f32 / 1000.0;
            let current = shown_level.get();
            let next = if target > current {
                target
            } else {
                current + (target - current) * 0.35
            };
            shown_level.set(next);
            window.set_level(next);
            let started = live.started_at.load(Ordering::Relaxed);
            if started > 0 {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(started);
                let secs = now.saturating_sub(started);
                window.set_elapsed(format_elapsed(secs).into());
                // Three seconds of streaming with zero frames is a
                // capture problem on the phone, not quiet speech.
                // Say so while there is still time to fix it.
                window.set_no_audio(frames == 0 && secs >= 3);
            }
        });
    }

    start_discovery(&window.as_weak(), &state);
    window.run().expect("event loop runs");
}

/// Browses for phones and swaps the list in when done.
fn start_discovery(weak: &slint::Weak<MainWindow>, state: &Arc<AppState>) {
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    set_screen(
        weak,
        "discovering",
        "نبحث عن هاتفك…",
        "تأكد إن صوت مفتوح على الموبايل والجهازين على نفس شبكة الواي فاي.",
    );
    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let result = discover(Duration::from_secs(4));
        // A cancel or a newer search owns the screen now.
        if state.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        match result {
            Ok(phones) => {
                let rows: Vec<PhoneRow> = phones
                    .iter()
                    .map(|phone| PhoneRow {
                        name: isolate(&phone.name).into(),
                        detail: format!("على نفس الشبكة · {}", isolate(&phone.address.ip().to_string()))
                            .into(),
                    })
                    .collect();
                let count = rows.len();
                if let Ok(mut slot) = state.phones.lock() {
                    *slot = phones;
                }
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.set_phones(ModelRc::new(VecModel::from(rows)));
                });
                show_phone_list(&weak, count);
            }
            Err(_) => show_error(
                &weak,
                "البحث عن الموبايلات فشل",
                "ممكن جدار حماية Windows يكون حاجب اكتشاف الشبكة المحلية. اسمح لصوت على الشبكات الخاصة وحاول من جديد.",
            ),
        }
    });
}

/// The phone-list title for a given count, shared by a finished
/// search and a cancelled one so both read the same.
fn show_phone_list(weak: &slint::Weak<MainWindow>, count: usize) {
    let (title, sub) = match count {
        0 => (
            "لم نعثر على هاتف بعد".to_string(),
            "جرّب الخطوات دي، وبعدين ابحث من جديد.".to_string(),
        ),
        1 => (
            "لقينا موبايلك".to_string(),
            "دوس عليه عشان نبدأ الاتصال.".to_string(),
        ),
        n => (
            "اختر موبايلك".to_string(),
            format!("لقينا {n} موبايلات على نفس الشبكة."),
        ),
    };
    set_screen(weak, "phones", &title, &sub);
}

/// One full session: pair with Allow, measure, stream until Stop.
fn start_session(weak: &slint::Weak<MainWindow>, state: &Arc<AppState>, phone: DiscoveredPhone) {
    let code = pairing_code();
    state.cancel_pairing.store(false, Ordering::SeqCst);
    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let outcome = session(&weak, &state, &phone, &code);
        if let Ok(mut slot) = state.pairing_socket.lock() {
            *slot = None;
        }
        state.session_active.store(false, Ordering::SeqCst);
        match outcome {
            // A finished stream and a cancelled pairing both land
            // back on a fresh list: the phone re-advertises after
            // a session, so it should be right there again.
            Ok(()) => start_discovery(&weak, &state),
            // The empty error is the cancel sentinel: stepping
            // back is a choice, not a failure to report.
            Err((message, _)) if message.is_empty() => start_discovery(&weak, &state),
            Err((message, hint)) => show_error(&weak, &message, &hint),
        }
    });
}

/// A session failure as the user reads it: what broke, then the
/// one step that fixes it. The window renders them apart.
type SessionError = (String, String);

fn session(
    weak: &slint::Weak<MainWindow>,
    state: &Arc<AppState>,
    phone: &DiscoveredPhone,
    code: &str,
) -> Result<(), SessionError> {
    // Show the code before connecting, so the user can compare the
    // moment the phone asks.
    {
        let code = format_pair_code(code);
        let name = isolate(&phone.name);
        let _ = weak.upgrade_in_event_loop(move |window| {
            window.set_pair_code(code.into());
            window.set_phone_name(name.into());
            window.set_screen("connecting".into());
            window.set_status_line("في انتظار موافقتك من الهاتف".into());
            window.set_sub_line("طلب الاتصال وصل للموبايل، ومفيش صوت هيتبعت قبل ما توافق.".into());
        });
    }

    let mut control = ControlChannel::connect(phone.address).map_err(|error| {
        if state.cancel_pairing.load(Ordering::SeqCst) {
            return cancelled();
        }
        match error.kind() {
            ErrorKind::ConnectionRefused => (
                "الموبايل ظاهر بس مش بيقبل اتصال".into(),
                "افتح صوت على الموبايل ودوس «ابدأ الإعلان عن الموبايل» من جديد، وبعدين حاول تاني."
                    .into(),
            ),
            ErrorKind::TimedOut => (
                "مش قادر أوصل للموبايل".into(),
                "تأكد إن الجهازين على نفس شبكة الواي فاي وإن صوت مفتوح على الموبايل.".into(),
            ),
            _ => (
                "الاتصال بالموبايل فشل".into(),
                "تأكد إن الجهازين على نفس شبكة الواي فاي وحاول من جديد.".into(),
            ),
        }
    })?;
    // Hand the UI a way to interrupt the Allow wait below.
    if let Ok(handle) = control.shutdown_handle() {
        if let Ok(mut slot) = state.pairing_socket.lock() {
            *slot = Some(handle);
        }
    }
    if state.cancel_pairing.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let pc_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".into());
    control
        .send(&Control::Hello {
            pc_name,
            code: code.to_string(),
        })
        .map_err(|_| {
            if state.cancel_pairing.load(Ordering::SeqCst) {
                cancelled()
            } else {
                (
                    "الاتصال اتقطع قبل ما نبدأ".into(),
                    "افتح صوت على الموبايل وحاول من جديد.".into(),
                )
            }
        })?;

    // Allow is a human decision; give it a generous but bounded
    // wait. The phone shows the same one-minute deadline, so the
    // two screens never disagree about whether a request is live.
    let _ = control.set_read_timeout(Some(Duration::from_secs(60)));
    let reply = control.receive();
    let _ = control.set_read_timeout(None);
    match reply {
        Ok(Some(Control::Accept)) => {}
        Ok(_) => {
            if state.cancel_pairing.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            return Err((
                "رفضت الاتصال من الموبايل".into(),
                "لو ده ماكانش قصدك، اختر الموبايل من جديد ووافق على الطلب اللي هيظهر عليه.".into(),
            ));
        }
        Err(error) => {
            if state.cancel_pairing.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
                return Err((
                    "انتهت مهلة الموافقة".into(),
                    "الطلب بيتلغي بعد دقيقة من غير موافقة. اختر الموبايل من جديد ووافق على الطلب الجديد.".into(),
                ));
            }
            return Err((
                "الموبايل ما ردش على طلب الاتصال".into(),
                "افتح صوت على الموبايل، وتأكد إن الجهازين على نفس الواي فاي، وحاول من جديد.".into(),
            ));
        }
    }

    // Half the control RTT approximates one-way network latency.
    let one_way_ms = control
        .ping_rtt(0)
        .map(|rtt| rtt.as_secs_f64() * 500.0)
        .ok();
    let rtt_line = one_way_ms
        .map(|ms| isolate(&format!("{:.1} ms", ms * 2.0)))
        .unwrap_or_else(|| "—".into());

    let mut receiver = AudioReceiver::bind().map_err(|_| {
        (
            "مش قادر أفتح منفذ استقبال الصوت".into(),
            "ممكن برنامج تاني يكون واخد المنفذ. اقفل صوت وافتحه من جديد وحاول تاني.".into(),
        )
    })?;
    control
        .send(&Control::Start {
            udp_port: receiver.port(),
        })
        .map_err(|_| {
            (
                "الموبايل ما بدأش البث".into(),
                "تأكد إن إذن الميكروفون مفعّل لصوت على الموبايل وحاول من جديد.".into(),
            )
        })?;

    // The phone reports its capture engine and buffer depth; together
    // with the network estimate this is the mouth-to-PC budget.
    let (capture_line, latency_line) = capture_report(&mut control, one_way_ms);

    // Feed the virtual microphone from the same frames the meter
    // samples. Missing cable is guidance, never a session failure.
    let ring = vmic::new_ring();
    let (virtual_mic, mic_status) = vmic::start(ring.clone());
    let (mic_state, mic_line, mic_hint) = mic_words(mic_status);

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
        let name = isolate(&phone.name);
        let _ = weak.upgrade_in_event_loop(move |window| {
            window.set_screen("streaming".into());
            window.set_status_line(format!("متصل بـ {name}").into());
            window.set_sub_line("تحدث بوضوح، صوتك واصل للكمبيوتر دلوقتي.".into());
            window.set_stat_rtt(rtt_line.into());
            window.set_stat_latency(latency_line.into());
            window.set_capture_line(capture_line.into());
            window.set_mic_state(mic_state.into());
            window.set_mic_line(mic_line.into());
            window.set_mic_hint(mic_hint.into());
            window.set_no_audio(false);
            window.set_elapsed("00:00".into());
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
    Ok(())
}

/// The sentinel for "the user pressed Cancel". It rides the error
/// channel for plumbing, but start_session treats it as a quiet
/// walk back to discovery, never as something that broke.
fn cancelled() -> SessionError {
    (String::new(), String::new())
}

/// Virtual-microphone status in the window's three words. The
/// state drives color and icon; the line names the situation; the
/// hint is the fix, kept quieter than the state itself.
fn mic_words(status: vmic::MicStatus) -> (&'static str, String, String) {
    match status {
        vmic::MicStatus::Live(text) => (
            "live",
            text,
            "بيرجع المايك اللي كان افتراضي قبل الجلسة أول ما توقف.".into(),
        ),
        vmic::MicStatus::NotDefault(text) => (
            "not-default",
            text,
            "افتح إعدادات الصوت في Meet أو Discord واختر CABLE Output كمايك.".into(),
        ),
        vmic::MicStatus::Missing(text) => {
            if text.contains("Windows") {
                (
                    "missing",
                    text,
                    "صوت الموبايل واصل للكمبيوتر، بس مش هيظهر كمايك في البرامج.".into(),
                )
            } else {
                ("missing", "المايك الافتراضي مش مثبّت".into(), text)
            }
        }
    }
}

/// Reads the phone's STREAMING report and formats the latency budget:
/// capture burst + one 10 ms frame + one-way network. The two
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
            "محرك الالتقاط مش معروف — حدّث تطبيق الموبايل لآخر نسخة".into(),
            "—".into(),
        );
    };
    // The engine in words first, the raw numbers after, isolated
    // so the mixed-direction line never scrambles.
    let engine_words = match engine.as_str() {
        "aaudio" => "AAudio · وضع السرعة القصوى",
        "audiorecord" => "AudioRecord · الوضع الاحتياطي",
        other => other,
    };
    let sharing_words = match sharing.as_str() {
        "exclusive" => "حصري",
        "shared" => "مشترك",
        other => other,
    };
    let line = format!(
        "محرك الالتقاط: {} · {} · {} · {}",
        isolate(engine_words),
        isolate(&format!("{sample_rate} Hz")),
        isolate(&format!("burst {burst_frames}")),
        isolate(&format!("{sharing_words} · {path}")),
    );
    let _ = buffer_frames;
    if sample_rate == 0 || burst_frames == 0 {
        return (line, "—".into());
    }
    // Capture delay tracks one burst, not buffer capacity:
    // AAudio keeps input buffers drained, so the 4096-frame
    // capacity is headroom. Counting it as delay overstated
    // mouth-to-PC by ~85 ms on the target phone.
    let capture_ms = f64::from(burst_frames) * 1000.0 / f64::from(sample_rate);
    let total = capture_ms + 10.0 + one_way_ms.unwrap_or(0.0);
    (line, isolate(&format!("≈ {total:.1} ms")))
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

/// Six digits as two groups of three: compared at a glance across
/// two screens, never typed, so grouping beats raw length.
fn format_pair_code(code: &str) -> String {
    if code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

/// Elapsed clock that stays honest past the hour mark.
fn format_elapsed(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// Wraps a Latin or numeric run in Unicode BiDi isolates so it
/// keeps its own order inside an Arabic sentence: device names,
/// addresses, and measurements never scramble.
fn isolate(text: &str) -> String {
    format!("\u{2066}{text}\u{2069}")
}

fn set_screen(weak: &slint::Weak<MainWindow>, screen: &str, title: &str, sub: &str) {
    let screen = screen.to_string();
    let title = title.to_string();
    let sub = sub.to_string();
    let _ = weak.upgrade_in_event_loop(move |window| {
        window.set_screen(screen.into());
        window.set_status_line(title.into());
        window.set_sub_line(sub.into());
    });
}

fn show_error(weak: &slint::Weak<MainWindow>, message: &str, hint: &str) {
    let message = message.to_string();
    let hint = hint.to_string();
    let _ = weak.upgrade_in_event_loop(move |window| {
        window.set_screen("error".into());
        window.set_status_line("حدث خطأ".into());
        window.set_sub_line("".into());
        window.set_error_line(message.into());
        window.set_error_hint(hint.into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // The code is compared across two screens; grouping is the
    // whole point, and a malformed code must pass through as-is
    // rather than panic on a slice boundary.
    #[test]
    fn pair_code_groups_in_threes() {
        assert_eq!(format_pair_code("372941"), "372 941");
        assert_eq!(format_pair_code("000001"), "000 001");
        assert_eq!(format_pair_code("12345"), "12345");
    }

    #[test]
    fn elapsed_clock_handles_hours() {
        assert_eq!(format_elapsed(0), "00:00");
        assert_eq!(format_elapsed(65), "01:05");
        assert_eq!(format_elapsed(3661), "1:01:01");
    }

    // Latin runs inside Arabic sentences keep their order only
    // when isolated; the markers must wrap, never replace, text.
    #[test]
    fn isolate_wraps_without_touching_text() {
        assert_eq!(isolate("Infinix X6812"), "\u{2066}Infinix X6812\u{2069}");
    }
}
