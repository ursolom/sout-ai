//! Link-test CLI: discover a phone, pair with Allow, stream audio,
//! and print live latency/jitter/loss. The real UI arrives later.

use std::io::Write;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sout_network::{
    discover, parse_manual_address, shared_stop_flag, AudioReceiver, ControlChannel,
};
use sout_protocol::Control;

fn usage() -> ! {
    eprintln!(
        "usage:\n  sout-desktop discover\n  sout-desktop connect <phone-name> [--seconds N] [--wav PATH]\n  sout-desktop connect --host <lan-ip:port> [--seconds N] [--wav PATH]"
    );
    std::process::exit(2);
}

fn pairing_code() -> String {
    // Display-only comparison code for this slice; the secure pairing
    // protocol replaces it before release.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:06}", nanos % 1_000_000)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("discover") => {
            let phones = discover(Duration::from_secs(5)).expect("discovery failed");
            if phones.is_empty() {
                println!("No phones found. Open SŌT on the phone, same Wi-Fi.");
            }
            for phone in phones {
                println!("{}  {}", phone.name, phone.address);
            }
        }
        Some("connect") => connect(&args[2..]),
        _ => usage(),
    }
}

fn connect(args: &[String]) {
    let mut target = None;
    let mut seconds = 30u64;
    let mut wav_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                i += 1;
                target = args.get(i).and_then(|text| parse_manual_address(text));
                if target.is_none() {
                    eprintln!("--host needs a LAN address like 192.168.1.20:47111");
                    std::process::exit(2);
                }
            }
            "--seconds" => {
                i += 1;
                seconds = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(30);
            }
            "--wav" => {
                i += 1;
                wav_path = args.get(i).cloned();
            }
            name => {
                let phones = discover(Duration::from_secs(5)).expect("discovery failed");
                target = phones
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(name))
                    .map(|p| p.address);
                if target.is_none() {
                    eprintln!("Phone '{name}' not found. Run: sout-desktop discover");
                    std::process::exit(1);
                }
            }
        }
        i += 1;
    }
    let address = target.unwrap_or_else(|| usage());

    let code = pairing_code();
    let pc_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".into());
    let mut control = ControlChannel::connect(address).expect("cannot reach phone");
    control
        .send(&Control::Hello {
            pc_name,
            code: code.clone(),
        })
        .expect("hello failed");
    println!("Code {code} — tap Allow on the phone if it matches.");
    match control.receive().expect("pairing reply failed") {
        Some(Control::Accept) => println!("Allowed. Measuring link..."),
        _ => {
            eprintln!("Pairing rejected or timed out.");
            std::process::exit(1);
        }
    }

    if let Ok(rtt) = control.ping_rtt(0) {
        println!(
            "Control RTT {:.1} ms (one-way ≈ {:.1} ms)",
            rtt.as_secs_f64() * 1000.0,
            rtt.as_secs_f64() * 500.0
        );
    }

    let mut receiver = AudioReceiver::bind().expect("udp bind failed");
    control
        .send(&Control::Start {
            udp_port: receiver.port(),
        })
        .expect("start failed");
    println!("Streaming {seconds}s of audio. Speak into the phone.");

    let stop = shared_stop_flag();
    let stop_timer = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        stop_timer.store(true, Ordering::Relaxed);
    });

    let mut pcm: Vec<u8> = Vec::new();
    let started = Instant::now();
    let mut last_report = Instant::now();
    receiver.run(&stop, |frame| {
        if wav_path.is_some() {
            pcm.extend_from_slice(frame);
        }
        if last_report.elapsed() >= Duration::from_secs(1) {
            last_report = Instant::now();
            print!("\r{:.0}s streaming...", started.elapsed().as_secs_f64());
            let _ = std::io::stdout().flush();
        }
    });

    let _ = control.send(&Control::Stop);
    let stats = receiver.stats();
    println!(
        "\nframes {}  lost {} ({:.2}%)  duplicates {}  jitter {:.2} ms",
        stats.received,
        stats.lost,
        receiver.loss_percent(),
        stats.duplicates,
        stats.jitter_us / 1000.0
    );
    if let Some(path) = wav_path {
        std::fs::write(&path, sout_audio::wav_bytes(&pcm)).expect("wav write failed");
        println!("Wrote {path}");
    }
}
