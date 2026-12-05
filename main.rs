//! klipper-crash-alert
//!
//! Polls Moonraker (Klipper's API server) and plays an audio file when
//! Klipper enters a crashed state (shutdown / error / lost connection).
//!
//! Usage:
//!   klipper-crash-alert [--url http://127.0.0.1:7125]
//!                       [--audio ~/audio-crash.ini]
//!                       [--interval 2]     poll interval, seconds
//!                       [--grace 5]        polls a soft fault (disconnected /
//!                                          Moonraker down) must persist before alerting
//!                       [--repeat 0]       re-play every N seconds while still
//!                                          crashed (0 = play once per crash)

use std::{
    env,
    fs::File,
    io::BufReader,
    path::PathBuf,
    process, thread,
    time::{Duration, Instant},
};

use serde_json::Value;

struct Config {
    url: String,
    audio: PathBuf,
    interval: Duration,
    grace: u32,
    repeat: Option<Duration>,
}

enum Health {
    Ready,
    /// Klipper is booting / restarting: not healthy, but not a crash either.
    Starting,
    Fault {
        reason: String,
        /// `true` for real firmware crashes (shutdown/error): alert right away.
        /// `false` for "disconnected"/unreachable, which also happens briefly
        /// during a normal RESTART, so we wait `grace` polls first.
        immediate: bool,
    },
}

fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

fn parse_args() -> Config {
    let mut cfg = Config {
        url: env::var("MOONRAKER_URL").unwrap_or_else(|_| "http://127.0.0.1:7125".into()),
        audio: expand_tilde(
            &env::var("CRASH_AUDIO").unwrap_or_else(|_| "~/audio-crash.ini".into()),
        ),
        interval: Duration::from_secs(2),
        grace: 5,
        repeat: None,
    };

    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = |name: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("missing value for {name}");
                process::exit(2);
            })
        };
        match flag.as_str() {
            "--url" => cfg.url = value("--url").trim_end_matches('/').to_string(),
            "--audio" => cfg.audio = expand_tilde(&value("--audio")),
            "--interval" => cfg.interval = Duration::from_secs(value("--interval").parse().unwrap_or(2)),
            "--grace" => cfg.grace = value("--grace").parse().unwrap_or(5),
            "--repeat" => {
                let s: u64 = value("--repeat").parse().unwrap_or(0);
                cfg.repeat = (s > 0).then(|| Duration::from_secs(s));
            }
            "-h" | "--help" => {
                println!("see header of src/main.rs for options");
                process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {other}");
                process::exit(2);
            }
        }
    }
    cfg.url = cfg.url.trim_end_matches('/').to_string();
    cfg
}

fn get_json(url: &str) -> Result<Value, String> {
    ureq::get(url)
        .timeout(Duration::from_secs(3))
        .call()
        .map_err(|e| e.to_string())?
        .into_json::<Value>()
        .map_err(|e| e.to_string())
}

/// Best-effort: ask Klipper why it stopped (the red message in Mainsail).
fn state_message(base: &str) -> Option<String> {
    let v = get_json(&format!("{base}/printer/info")).ok()?;
    v["result"]["state_message"].as_str().map(|s| s.trim().to_string())
}

fn probe(base: &str) -> Health {
    let v = match get_json(&format!("{base}/server/info")) {
        Ok(v) => v,
        Err(e) => {
            return Health::Fault {
                reason: format!("Moonraker unreachable: {e}"),
                immediate: false,
            }
        }
    };

    let result = &v["result"];
    let state = result["klippy_state"].as_str().unwrap_or("unknown");

    match state {
        "ready" => Health::Ready,
        "startup" => Health::Starting,
        "shutdown" | "error" => {
            let detail = state_message(base).unwrap_or_default();
            Health::Fault {
                reason: format!("klippy_state={state} {detail}"),
                immediate: true,
            }
        }
        // "disconnected", "unknown", anything else
        other => Health::Fault {
            reason: format!(
                "klippy_state={other}, klippy_connected={}",
                result["klippy_connected"].as_bool().unwrap_or(false)
            ),
            immediate: false,
        },
    }
}

/// Plays the file on a separate thread so monitoring never blocks.
fn play_alert(path: PathBuf) {
    thread::spawn(move || {
        let (_stream, handle) = match rodio::OutputStream::try_default() {
            Ok(x) => x,
            Err(e) => return eprintln!("audio: no output device: {e}"),
        };
        let sink = match rodio::Sink::try_new(&handle) {
            Ok(s) => s,
            Err(e) => return eprintln!("audio: sink error: {e}"),
        };
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => return eprintln!("audio: cannot open {}: {e}", path.display()),
        };
        // Decoder probes the actual content, so the file extension
        // (even ".ini") doesn't matter as long as it's real audio inside.
        match rodio::Decoder::new(BufReader::new(file)) {
            Ok(src) => {
                sink.append(src);
                sink.sleep_until_end();
            }
            Err(e) => eprintln!("audio: {} is not decodable audio: {e}", path.display()),
        }
    });
}

fn main() {
    let cfg = parse_args();

    println!(
        "klipper-crash-alert: watching {} every {:?}, audio = {}",
        cfg.url,
        cfg.interval,
        cfg.audio.display()
    );
    if !cfg.audio.exists() {
        eprintln!("warning: audio file {} does not exist (yet)", cfg.audio.display());
    }

    let mut bad_polls: u32 = 0;
    let mut alerted = false;
    let mut last_alert = Instant::now();

    loop {
        match probe(&cfg.url) {
            Health::Ready => {
                if alerted {
                    println!("Klipper recovered (ready)");
                }
                bad_polls = 0;
                alerted = false;
            }
            Health::Starting => {
                // Normal boot/restart in progress: reset the soft-fault counter.
                bad_polls = 0;
            }
            Health::Fault { reason, immediate } => {
                bad_polls += 1;
                if !alerted && (immediate || bad_polls >= cfg.grace) {
                    println!("KLIPPER CRASH DETECTED: {reason}");
                    play_alert(cfg.audio.clone());
                    alerted = true;
                    last_alert = Instant::now();
                } else if alerted {
                    if let Some(every) = cfg.repeat {
                        if last_alert.elapsed() >= every {
                            play_alert(cfg.audio.clone());
                            last_alert = Instant::now();
                        }
                    }
                }
            }
        }
        thread::sleep(cfg.interval);
    }
}
