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
use sout_network::{
    discover, pair, shared_stop_flag, AudioReceiver, ControlChannel, DiscoveredPhone, PairError,
};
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
    // The owner pressed Stop (window or tray): the session ends
    // because he said so, and auto-reconnect must not fight him.
    user_stopped: AtomicBool,
    // Frames were flowing, then stopped without a Stop press:
    // Wi-Fi blink, phone sleep, app killed. The session thread
    // tries to win the phone back instead of giving up silently.
    lost_connection: AtomicBool,
    // True once the tray icon exists, so Close hides to the tray
    // instead of quitting. Without a tray, Close still quits.
    tray_active: AtomicBool,
    // The first close-to-tray explains itself once; after that
    // the behavior is known and stays quiet.
    tray_hint_shown: AtomicBool,
    // The owner installed VB-CABLE mid-stream and asked for a
    // recheck: the session thread re-probes audio devices on its
    // next stats tick, no restart of SŌT or the stream needed.
    mic_recheck: AtomicBool,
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
        user_stopped: AtomicBool::new(false),
        lost_connection: AtomicBool::new(false),
        tray_active: AtomicBool::new(false),
        tray_hint_shown: AtomicBool::new(false),
        mic_recheck: AtomicBool::new(false),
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
            state.user_stopped.store(true, Ordering::SeqCst);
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
        // Opening the official download page is all SŌT does:
        // downloading and installing a driver stay the owner's
        // explicit moves, never silent ones.
        window.on_open_vbcable(move || {
            open_url("https://vb-audio.com/Cable/");
        });
    }
    {
        let state = state.clone();
        window.on_recheck_mic(move || {
            state.mic_recheck.store(true, Ordering::SeqCst);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_close_window(move || {
            // Closing the window is not quitting: with a tray
            // icon the session, the stream and the default mic
            // all keep running in the background, and the tray
            // menu is where real quit lives. Without a tray
            // (non-Windows), close still ends everything cleanly.
            if state.tray_active.load(Ordering::SeqCst) {
                if let Some(window) = weak.upgrade() {
                    let _ = window.hide();
                }
                if !state.tray_hint_shown.swap(true, Ordering::SeqCst) {
                    notify_background();
                }
                return;
            }
            quit_app(&weak, &state);
        });
    }
    // Minimize and maximize are window properties the title bar
    // flips directly in Slint; only close needs Rust, because it
    // owes the phone and Windows their cleanup first.

    // System tray: the background home of the app. Created once;
    // closing the window hides to it and the session keeps
    // running. If creation fails, Close falls back to quitting.
    let tray = tray::create();
    state.tray_active.store(tray.is_some(), Ordering::SeqCst);

    // The UI timer: 10 ticks per second. It polls tray events,
    // keeps the tray status line honest, and publishes streaming
    // stats from plain atomics. It is the only bridge from the
    // audio thread to the screen.
    let timer = Timer::default();
    {
        let weak = window.as_weak();
        let state = state.clone();
        let live = state.live.clone();
        // Smoothed meter level, UI-side only: fast attack so a
        // syllable shows at once, slower release so the meter
        // settles instead of flickering between frames.
        let shown_level = Cell::new(0.0f32);
        let last_tray_status = std::cell::RefCell::new(String::new());
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(tray) = &tray {
                for action in tray.poll() {
                    match action {
                        tray::TrayAction::Open => {
                            if let Some(window) = weak.upgrade() {
                                let _ = window.show();
                                window.window().set_minimized(false);
                            }
                        }
                        tray::TrayAction::StopMic => {
                            state.user_stopped.store(true, Ordering::SeqCst);
                            if let Ok(slot) = state.stop.lock() {
                                if let Some(flag) = slot.as_ref() {
                                    flag.store(true, Ordering::Relaxed);
                                }
                            }
                        }
                        tray::TrayAction::Quit => quit_app(&weak, &state),
                    }
                }
            }
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.set_compact(window.window().size().width < 900);
            if let Some(tray) = &tray {
                let status = tray_status(&window);
                if *last_tray_status.borrow() != status {
                    tray.set_status(&status);
                    *last_tray_status.borrow_mut() = status;
                }
            }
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

/// Opens a page in the owner's default browser. Used only for
/// the official VB-CABLE download page, on his explicit click.
fn open_url(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// Real quit, from the tray menu or a tray-less Close: stop the
/// phone, restore the previous default microphone (dropping the
/// feed does that on the session thread), then end the loop.
fn quit_app(weak: &slint::Weak<MainWindow>, state: &Arc<AppState>) {
    state.user_stopped.store(true, Ordering::SeqCst);
    state.cancel_pairing.store(true, Ordering::SeqCst);
    if let Ok(slot) = state.stop.lock() {
        if let Some(flag) = slot.as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }
    if let Ok(slot) = state.pairing_socket.lock() {
        if let Some(socket) = slot.as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
    if let Some(window) = weak.upgrade() {
        let _ = window.hide();
    }
    let _ = slint::quit_event_loop();
}

/// The tray menu's status line, mirroring the window so the
/// background state is readable without opening anything.
fn tray_status(window: &MainWindow) -> String {
    match window.get_screen().as_str() {
        "streaming" => {
            let mic = window.get_mic_line();
            if mic.is_empty() {
                "جارٍ الاستماع".to_string()
            } else {
                format!("جارٍ الاستماع · {mic}")
            }
        }
        "connecting" => "بانتظار موافقة الموبايل".to_string(),
        "discovering" => "جارٍ البحث عن الموبايل".to_string(),
        "phones" => "جاهز للاتصال".to_string(),
        "stopping" => "جارٍ الإيقاف".to_string(),
        _ => "غير متصل".to_string(),
    }
}

/// One-time explanation when the window first closes to the
/// tray, through Windows' own notification surface. Background
/// behavior must never be a surprise.
#[cfg(windows)]
fn notify_background() {
    let _ = notify_rust::Notification::new()
        .appname("SŌT — صوت")
        .summary("صوت لسه شغال في الخلفية")
        .body("النافذة اتقفلت بس الجلسة والمايك مكملين. دوس على أيقونة صوت جنب الساعة عشان ترجع، أو اختر «خروج نهائي» من قائمتها عشان تقفل خالص.")
        .show();
}

#[cfg(not(windows))]
fn notify_background() {}

/// System tray presence, Windows only. The menu is Arabic like
/// the rest of the product: open, live status, stop the mic,
/// quit for real. Events are polled from the UI timer; the
/// tray thread only forwards clicks through channels.
#[cfg(windows)]
mod tray {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    pub enum TrayAction {
        Open,
        StopMic,
        Quit,
    }

    pub struct Tray {
        // Kept alive for the whole run; dropping it removes the
        // icon, which is exactly what quit should look like.
        _icon: TrayIcon,
        status: MenuItem,
        open_id: tray_icon::menu::MenuId,
        stop_id: tray_icon::menu::MenuId,
        quit_id: tray_icon::menu::MenuId,
    }

    fn mark_rgba(size: u32) -> Vec<u8> {
        let heights = [0.22f32, 0.62, 1.0, 0.62, 0.22];
        let colors = [
            [94u8, 234, 212],
            [45, 212, 191],
            [20, 184, 166],
            [45, 212, 191],
            [94, 234, 212],
        ];
        let mut rgba = Vec::with_capacity((size * size * 4) as usize);
        for row in 0..size {
            for col in 0..size {
                let x = col as f32 / size as f32;
                let y = row as f32 / size as f32;
                let radius = 0.22f32;
                let dx = (x - 0.5).abs() - (0.5 - radius);
                let dy = (y - 0.5).abs() - (0.5 - radius);
                let outside = dx.max(dy).max((dx * dx + dy * dy).sqrt() - radius);
                if outside > 0.0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let bar_w = 0.085f32;
                let gap = 0.055f32;
                let start = 0.5 - (bar_w * 5.0 + gap * 4.0) / 2.0;
                let mut pixel = [13u8, 18, 19, 255];
                for (i, height) in heights.iter().enumerate() {
                    let bx = start + i as f32 * (bar_w + gap);
                    if x >= bx && x <= bx + bar_w && (y - 0.5).abs() <= height * 0.30 {
                        let [r, g, b] = colors[i];
                        pixel = [r, g, b, 255];
                    }
                }
                rgba.extend_from_slice(&pixel);
            }
        }
        rgba
    }

    pub fn create() -> Option<Tray> {
        // Same five-bar mark as the exe and window icons, raw
        // Same five-bar formula build.rs draws into the exe
        // icon, rendered here at tray size.
        let rgba = mark_rgba(64);
        let icon = Icon::from_rgba(rgba, 64, 64).ok()?;
        let menu = Menu::new();
        let status = MenuItem::new("غير متصل", false, None);
        let open = MenuItem::new("فتح صوت", true, None);
        let stop = MenuItem::new("إيقاف الميكروفون", true, None);
        let quit = MenuItem::new("خروج نهائي", true, None);
        menu.append_items(&[
            &status,
            &PredefinedMenuItem::separator(),
            &open,
            &stop,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .ok()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("SŌT — صوت")
            .with_icon(icon)
            .build()
            .ok()?;
        Some(Tray {
            _icon: tray_icon,
            open_id: open.id().clone(),
            stop_id: stop.id().clone(),
            quit_id: quit.id().clone(),
            status,
        })
    }

    impl Tray {
        pub fn poll(&self) -> Vec<TrayAction> {
            let mut actions = Vec::new();
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    actions.push(TrayAction::Open);
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == self.open_id {
                    actions.push(TrayAction::Open);
                } else if event.id == self.stop_id {
                    actions.push(TrayAction::StopMic);
                } else if event.id == self.quit_id {
                    actions.push(TrayAction::Quit);
                }
            }
            actions
        }

        pub fn set_status(&self, text: &str) {
            self.status.set_text(text);
        }
    }
}

#[cfg(not(windows))]
mod tray {
    #[allow(dead_code)]
    pub enum TrayAction {
        Open,
        StopMic,
        Quit,
    }

    pub struct Tray;

    pub fn create() -> Option<Tray> {
        None
    }

    impl Tray {
        pub fn poll(&self) -> Vec<TrayAction> {
            Vec::new()
        }

        pub fn set_status(&self, _text: &str) {}
    }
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
    state.cancel_pairing.store(false, Ordering::SeqCst);
    state.user_stopped.store(false, Ordering::SeqCst);
    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let mut phone = phone;
        let mut attempt = 0;
        let outcome = loop {
            state.lost_connection.store(false, Ordering::SeqCst);
            // A fresh code per attempt: a reconnect is a new
            // pairing request on the phone, never a replay.
            let code = pairing_code();
            let outcome = session(&weak, &state, &phone, &code);
            if let Ok(mut slot) = state.pairing_socket.lock() {
                *slot = None;
            }
            // Frames stopped without the owner pressing Stop:
            // win the phone back automatically. Approval still
            // needs his tap until secure pairing exists, and the
            // phone raises that request as a notification, so a
            // locked screen does not kill the recovery.
            let lost = state.lost_connection.load(Ordering::SeqCst);
            let stopped = state.user_stopped.load(Ordering::SeqCst);
            if outcome.is_ok() && lost && !stopped && attempt < 6 {
                attempt += 1;
                set_screen(
                    &weak,
                    "discovering",
                    "انقطع الاتصال بالموبايل",
                    "بنحاول نرجع له لوحدنا. لو ظهر طلب موافقة على الموبايل وافق عليه.",
                );
                match rediscover(&phone.name, 8) {
                    Some(found) => {
                        phone = found;
                        continue;
                    }
                    None => break Err((
                        "الموبايل ما رجعش على الشبكة".into(),
                        "تأكد إن صوت شغال على الموبايل والجهازين على نفس الواي فاي، وبعدين ابحث من جديد."
                            .into(),
                    )),
                }
            }
            break outcome;
        };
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

/// Finds a phone by name again after a drop, with a bounded,
/// backing-off search. mDNS records go stale when Wi-Fi blinks
/// or the phone sleeps; the name is the identity, the address
/// is whatever it is now.
fn rediscover(name: &str, tries: u32) -> Option<DiscoveredPhone> {
    for attempt in 0..tries {
        if let Ok(phones) = discover(Duration::from_secs(4)) {
            if let Some(found) = phones
                .into_iter()
                .find(|p| p.name.eq_ignore_ascii_case(name))
            {
                return Some(found);
            }
        }
        if attempt + 1 < tries {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    None
}

/// Connects to the phone's control server. A discovered address
/// can be a stale mDNS record pointing at a dead port, which
/// used to fail the whole attempt while the phone sat right
/// there re-advertising; one fresh lookup and retry recovers it.
fn connect_phone(
    state: &Arc<AppState>,
    phone: &DiscoveredPhone,
) -> Result<ControlChannel, SessionError> {
    // Reconnecting right after a session is the fragile moment:
    // the phone may still be re-registering its mDNS record, or
    // the record we hold may point at a stale address. Every
    // retry therefore rediscovers from scratch and dials the
    // fresh address, with a growing pause, instead of hammering
    // the address that just failed. The owner should never need
    // to force-stop the phone app to connect again.
    let mut address = phone.address;
    let mut last_error = None;
    for attempt in 0..4 {
        match ControlChannel::connect(address) {
            Ok(control) => return Ok(control),
            Err(error) => last_error = Some(error),
        }
        if state.cancel_pairing.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if attempt < 3 {
            std::thread::sleep(Duration::from_millis(800 * (attempt + 1) as u64));
            if let Some(fresh) = rediscover(&phone.name, 1) {
                address = fresh.address;
            }
        }
    }
    let error = last_error.expect("four attempts ran");
    Err(match error.kind() {
        ErrorKind::ConnectionRefused => (
            "الموبايل ظاهر بس خادم التحكم مش بيقبل اتصال".into(),
            "دي مرحلة فتح اتصال التحكم، قبل ما طلب الموافقة يتبعت أصلاً. جرّب «حاول من جديد»؛ لو فضلت، افتح صوت على الموبايل وأعد الإعلان.".into(),
        ),
        ErrorKind::TimedOut => (
            "الموبايل ظاهر على الشبكة بس مش بيرد".into(),
            "دي مرحلة فتح اتصال التحكم، وحاولنا 4 مرات باكتشاف جديد كل مرة. تأكد إن صوت مفتوح على الموبايل والإعلان شغال، وإن الجهازين على نفس الواي فاي.".into(),
        ),
        _ => (
            "الاتصال بالموبايل فشل".into(),
            "فشلت مرحلة فتح اتصال التحكم بعد 4 محاولات باكتشاف جديد. تأكد إن الجهازين على نفس شبكة الواي فاي وحاول من جديد.".into(),
        ),
    })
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
    // Show the code, but word the stage honestly: until the
    // phone acknowledges, the request has not reached it, and
    // the screen must not claim otherwise.
    {
        let code = format_pair_code(code);
        let name = isolate(&phone.name);
        let _ = weak.upgrade_in_event_loop(move |window| {
            window.set_pair_code(code.into());
            window.set_phone_name(name.into());
            window.set_screen("connecting".into());
            window.set_status_line("بنوصل بالموبايل…".into());
            window.set_sub_line("بنبعت طلب الاتصال دلوقتي، ولسه ما وصلش للموبايل.".into());
        });
    }

    let mut control = connect_phone(state, phone)?;
    // Hand the UI a way to interrupt the waits below.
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
    // The ack is the contract: only when it lands may the screen
    // say the request reached the phone and the code is showing.
    let ack_weak = weak.clone();
    let paired = pair(
        &mut control,
        &pc_name,
        code,
        Duration::from_secs(6),
        Duration::from_secs(60),
        move || {
            let _ = ack_weak.upgrade_in_event_loop(move |window| {
                window.set_status_line("في انتظار موافقتك من الهاتف".into());
                window.set_sub_line(
                    "طلب الاتصال وصل للموبايل والرمز ظاهر عليه، ومفيش صوت هيتبعت قبل ما توافق."
                        .into(),
                );
            });
        },
    );
    match paired {
        Ok(()) => {}
        Err(_) if state.cancel_pairing.load(Ordering::SeqCst) => {
            return Err(cancelled());
        }
        Err(PairError::NoAck) => {
            return Err((
                "الموبايل ما أكدش استلام الطلب".into(),
                "غالباً تطبيق صوت على الموبايل نسخة قديمة أو مش شغال في الخلفية. ثبّت أحدث APK، افتح التطبيق ودوس «ابدأ الإعلان عن الموبايل»، وبعدين حاول تاني."
                    .into(),
            ));
        }
        Err(PairError::Rejected) => {
            return Err((
                "رفضت الاتصال من الموبايل".into(),
                "لو ده ماكانش قصدك، اختر الموبايل من جديد ووافق على الطلب اللي هيظهر عليه.".into(),
            ));
        }
        Err(PairError::ApprovalTimeout) => {
            return Err((
                "انتهت مهلة الموافقة".into(),
                "الطلب بيتلغي بعد دقيقة من غير موافقة. اختر الموبايل من جديد ووافق على الطلب الجديد."
                    .into(),
            ));
        }
        Err(PairError::Io(_)) => {
            return Err((
                "الاتصال اتقطع أثناء الاقتران".into(),
                "افتح صوت على الموبايل، تأكد إن الجهازين على نفس الواي فاي، وحاول من جديد.".into(),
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
    let (mut virtual_mic, mic_status) = vmic::start(ring.clone());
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
    // Connection watchdog, riding the stats snapshot: frames were
    // flowing and then stopped for five seconds without the owner
    // pressing Stop means the link died (Wi-Fi blink, phone
    // sleep). Mark it lost and end the session so the reconnect
    // loop can win the phone back instead of streaming silence.
    let watchdog_state = state.clone();
    let recheck_weak = weak.clone();
    let recheck_ring = ring.clone();
    // Heartbeat on the control socket: the phone ends a session
    // that goes silent for 20 s, which is how a half-open socket
    // (PC slept, Wi-Fi blinked) stops wedging its accept loop
    // and blocking every later reconnect.
    let mut ping_writer = control.shutdown_handle().ok();
    let mut last_ping = std::time::Instant::now();
    let watchdog_stop = stop.clone();
    let mut last_frames = 0u64;
    let mut last_progress = std::time::Instant::now();
    let mut ever_flowed = false;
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
            if stats.received > last_frames {
                last_frames = stats.received;
                last_progress = std::time::Instant::now();
                ever_flowed = true;
            }
            // Recheck requested after a VB-CABLE install: probe
            // devices again and swap the feed in place. Dropping
            // the old feed first restores the previous default,
            // then the new start re-reads Windows honestly.
            if watchdog_state.mic_recheck.swap(false, Ordering::SeqCst) {
                drop(virtual_mic.take());
                let (feed, status) = vmic::start(recheck_ring.clone());
                virtual_mic = feed;
                let (mic_state, mic_line, mic_hint) = mic_words(status);
                let _ = recheck_weak.upgrade_in_event_loop(move |window| {
                    window.set_mic_state(mic_state.into());
                    window.set_mic_line(mic_line.into());
                    window.set_mic_hint(mic_hint.into());
                });
            }
            if last_ping.elapsed() > Duration::from_secs(5) {
                last_ping = std::time::Instant::now();
                if let Some(writer) = ping_writer.as_mut() {
                    use std::io::Write;
                    let _ = writer.write_all(Control::Ping { sent_at_us: 0 }.to_line().as_bytes());
                }
            }
            if ever_flowed
                && last_progress.elapsed() > Duration::from_secs(5)
                && !watchdog_state.user_stopped.load(Ordering::SeqCst)
            {
                watchdog_state.lost_connection.store(true, Ordering::SeqCst);
                watchdog_stop.store(true, Ordering::Relaxed);
            }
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
