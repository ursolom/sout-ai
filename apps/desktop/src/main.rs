//! SŌT desktop: the window by default, the link-test CLI by name.
//!
//! `sout-desktop` opens the UI. `discover` and `connect` keep the
//! scriptable CLI the latency measurements were built on.

use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sout_network::{
    discover, parse_manual_address, shared_stop_flag, AudioReceiver, ControlChannel,
    DiscoveredPhone,
};
use sout_protocol::Control;

fn usage() -> ! {
    eprintln!(
        "usage:\n  sout-desktop discover\n  sout-desktop connect <phone-name> [--seconds N] [--wav PATH]\n  sout-desktop connect --host <lan-ip:port> [--seconds N] [--wav PATH]"
    );
    std::process::exit(2);
}

/// Ends the CLI with a plain message and a failure code.
///
/// A phone that is asleep, off the Wi-Fi, or mid-restart is an
/// ordinary thing to meet here, not a bug in this program, so the
/// CLI reports it and exits instead of panicking with a backtrace
/// note the user can do nothing with.
fn fail(message: String) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

/// Browses for phones, turning a discovery error into the same
/// plain report every other CLI failure gets.
fn discover_phones() -> Vec<DiscoveredPhone> {
    discover(Duration::from_secs(5))
        .unwrap_or_else(|error| fail(format!("Discovery failed: {error}")))
}

/// Finds one phone by its advertised name, if it is visible now.
fn find_phone(name: &str) -> Option<SocketAddr> {
    discover_phones()
        .iter()
        .find(|phone| phone.name.eq_ignore_ascii_case(name))
        .map(|phone| phone.address)
}

/// The next step worth trying after a failed connect, in words.
fn connect_hint(error: &std::io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::TimedOut => {
            "The phone did not answer. Open SŌT on the phone, tap \
             Start advertising, keep both on the same Wi-Fi, then try again."
        }
        ErrorKind::ConnectionRefused => {
            "The phone is visible but not accepting connections. \
             Tap Stop, then Start advertising again on the phone."
        }
        _ => {
            "Check that SŌT is open on the phone, advertising, \
             and on the same Wi-Fi as this PC."
        }
    }
}

/// Opens the control channel to the phone.
///
/// A name lookup can hand back a stale mDNS record: after a
/// session the phone re-registers itself, and the PC may still
/// hold the old address, so the first connect times out even
/// though the phone is right there. When the target came from a
/// name, one fresh lookup and one retry recover from that
/// without the user touching the phone. A manual `--host`
/// address is taken as given and never second-guessed.
fn connect_control(address: SocketAddr, phone_name: Option<&str>) -> ControlChannel {
    let first_error = match ControlChannel::connect(address) {
        Ok(control) => return control,
        Err(error) => error,
    };
    let Some(name) = phone_name else {
        fail(format!(
            "Cannot reach the phone at {address}: {first_error}. {}",
            connect_hint(&first_error)
        ));
    };
    eprintln!("'{name}' did not answer at {address}; looking it up again...");
    let Some(fresh) = find_phone(name) else {
        fail(format!(
            "Phone '{name}' is no longer visible. {}",
            connect_hint(&first_error)
        ));
    };
    ControlChannel::connect(fresh).unwrap_or_else(|error| {
        fail(format!(
            "Cannot reach '{name}' at {fresh}: {error}. {}",
            connect_hint(&error)
        ))
    })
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

mod ui;
mod vmic;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // No subcommand means the window; the CLI stays explicit.
        None | Some("ui") => ui::run(),
        Some("discover") => {
            let phones = discover_phones();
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
    // Remember whether the target came from a name lookup, so a
    // stale record can be refreshed; a manual address cannot.
    let mut phone_name: Option<String> = None;
    let mut seconds = 30u64;
    let mut wav_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                i += 1;
                target = args.get(i).and_then(|text| parse_manual_address(text));
                phone_name = None;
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
                target = find_phone(name);
                if target.is_none() {
                    fail(format!(
                        "Phone '{name}' not found. Open SŌT on the phone, \
                         tap Start advertising, then run: sout-desktop discover"
                    ));
                }
                phone_name = Some(name.to_string());
            }
        }
        i += 1;
    }
    let address = target.unwrap_or_else(|| usage());

    let code = pairing_code();
    let pc_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".into());
    let mut control = connect_control(address, phone_name.as_deref());
    control
        .send(&Control::Hello {
            pc_name,
            code: code.clone(),
        })
        .unwrap_or_else(|error| fail(format!("Could not greet the phone: {error}")));
    println!("Code {code} — waiting for the phone to show it...");
    // The phone acknowledges Hello before the human decides, so
    // "the request arrived" is a fact, not a hope. Older phone
    // builds answer only with Accept/Reject; both are honored.
    let _ = control.set_read_timeout(Some(Duration::from_secs(60)));
    loop {
        match control.receive() {
            Ok(Some(Control::HelloAck { .. })) => {
                println!("Phone is showing the code — tap Allow if it matches.");
            }
            Ok(Some(Control::Accept)) => {
                println!("Allowed. Measuring link...");
                break;
            }
            _ => {
                eprintln!("Pairing rejected, timed out, or the phone app is too old.");
                std::process::exit(1);
            }
        }
    }
    let _ = control.set_read_timeout(None);

    let mut one_way_ms = None;
    if let Ok(rtt) = control.ping_rtt(0) {
        one_way_ms = Some(rtt.as_secs_f64() * 500.0);
        println!(
            "Control RTT {:.1} ms (one-way ≈ {:.1} ms)",
            rtt.as_secs_f64() * 1000.0,
            rtt.as_secs_f64() * 500.0
        );
    }

    let mut receiver = AudioReceiver::bind()
        .unwrap_or_else(|error| fail(format!("Could not open the audio port: {error}")));
    control
        .send(&Control::Start {
            udp_port: receiver.port(),
        })
        .unwrap_or_else(|error| fail(format!("Could not start the microphone: {error}")));
    report_capture(&mut control, one_way_ms);
    println!("Streaming {seconds}s of audio. Speak into the phone.");

    let stop = shared_stop_flag();
    let stop_timer = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        stop_timer.store(true, Ordering::Relaxed);
    });

    let mut pcm: Vec<u8> = Vec::new();
    let started = Instant::now();
    let mut warned_no_audio = false;
    // The seconds counter rides the stats snapshot, not frame
    // arrival. When capture stalls on the phone, zero frames used
    // to mean a frozen screen that looked like a hang; now the
    // counter keeps moving and the missing audio is called out.
    receiver.run_observed(
        &stop,
        Duration::from_secs(1),
        |frame| {
            if wav_path.is_some() {
                pcm.extend_from_slice(frame);
            }
        },
        |stats| {
            print!(
                "\r{:.0}s streaming... frames {}",
                started.elapsed().as_secs_f64(),
                stats.received
            );
            let _ = std::io::stdout().flush();
            if stats.received == 0
                && !warned_no_audio
                && started.elapsed() >= Duration::from_secs(3)
            {
                warned_no_audio = true;
                println!(
                    "\nNo audio frames yet. The phone should fall back                      to AudioRecord on its own; check its screen for                      the engine note, and that mic permission is on."
                );
            }
        },
    );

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
        std::fs::write(&path, sout_audio::wav_bytes(&pcm))
            .unwrap_or_else(|error| fail(format!("Could not write {path}: {error}")));
        println!("Wrote {path}");
    }
}

/// Reads the phone's STREAMING report and prints a latency estimate.
///
/// The estimate is a budget, not a stopwatch: capture buffer depth
/// (reported by the phone) + one 10 ms frame of accumulation + half
/// the control RTT for the network. Clocks on the two devices are
/// not synced, so no single timestamp can measure this directly;
/// summing the known stages is the honest approximation, and it is
/// what before/after comparisons on the same phone should use.
fn report_capture(control: &mut ControlChannel, one_way_ms: Option<f64>) {
    let _ = // The phone now proves its capture engine sends frames before
    // replying, which can take a moment when AAudio falls back.
    control.set_read_timeout(Some(Duration::from_secs(3)));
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
        println!("Capture engine not reported (older phone build).");
        return;
    };
    println!(
        "Capture {engine} at {sample_rate} Hz, burst {burst_frames}, \
         buffer {buffer_frames} frames, {sharing}, {path} path"
    );
    if sample_rate == 0 || burst_frames == 0 {
        // Fallback engine does not expose its buffer depth; saying so
        // beats inventing a number for the comparison.
        println!("Capture buffer depth unknown on this engine.");
        return;
    }
    // Capture delay tracks one burst, not buffer capacity:
    // AAudio keeps input buffers drained, so the 4096-frame
    // capacity is headroom. Counting it as delay overstated
    // mouth-to-PC by ~85 ms on the target phone.
    let capture_ms = f64::from(burst_frames) * 1000.0 / f64::from(sample_rate);
    let frame_ms = 10.0;
    match one_way_ms {
        Some(network_ms) => println!(
            "Estimated mouth-to-PC latency ≈ {:.1} ms \
             (capture buffer {capture_ms:.1} + frame {frame_ms:.0} + network {network_ms:.1})",
            capture_ms + frame_ms + network_ms
        ),
        None => println!(
            "Estimated capture delay ≈ {:.1} ms (buffer {capture_ms:.1} + frame {frame_ms:.0})",
            capture_ms + frame_ms
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The failure seen on the target phone: a second connect right
    // after a session timed out and the CLI panicked. The hint for
    // that case must point at the phone, not at the program.
    #[test]
    fn timeout_hint_names_the_phone_step() {
        let error = std::io::Error::from(ErrorKind::TimedOut);
        assert!(connect_hint(&error).contains("Start advertising"));
    }

    #[test]
    fn refused_hint_names_the_restart_step() {
        let error = std::io::Error::from(ErrorKind::ConnectionRefused);
        assert!(connect_hint(&error).contains("Start advertising again"));
    }
}
