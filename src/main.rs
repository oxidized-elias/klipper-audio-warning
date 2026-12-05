//! klipper-crash-alert
//!
//! Polls Moonraker (Klipper's API server) and plays an audio file when
//! Klipper enters a crashed state (shutdown / error / lost connection).
//!
//! Configuration is loaded from `audio-crash.ini` and can be overridden
//! by command-line arguments.

use std::{
    env,
    fs::File,
    io::{BufReader, Read},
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
    Starting,
    Fault {
        reason: String,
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

/// Simple INI file parser for key-value pairs.
fn load_ini(path: &PathBuf) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let Ok(mut file) = File::open(path) else {
        return entries;
    };
    let mut content = String::new();
    if file.read_to_string(&mut content).is_err() {
        return entries;
    }

    for line in content.lines() {
        let line = line.trim();
        // Skip comments, empty lines, and section headers
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') || (line.starts_with('[') && line.ends_with(']')) {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim().to_lowercase();
            let val = val.trim().trim_matches('"').trim_matches('\'').to_string();
            entries.push((key, val));
        }
    }
    entries
}

fn parse_args() -> Config {
    let mut config_path = expand_tilde(
        &env::var("CRASH_CONFIG").unwrap_or_else(|_| "~/audio-crash.ini".into()),
    );

    // First pass to check if --config is explicitly provided
    let mut args_peek = env::args().skip(1);
    while let Some(flag) = args_peek.next() {
        if flag == "--config" {
            if let Some(val) = args_peek.next() {
                config_path = expand_tilde(&val);
            }
        }
    }

    // Load values from INI file if present
    let ini_entries = load_ini(&config_path);
    let get_ini = |key: &str| -> Option<String> {
        ini_entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };

    let mut cfg = Config {
        url: get_ini("url")
            .or_else(|| env::var("MOONRAKER_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:7125".into()),
        audio: expand_tilde(
            &get_ini("audio")
                .or_else(|| env::var("CRASH_AUDIO").ok())
                .unwrap_or_else(|| "~/alarm.mp3".into()),
        ),
        interval: Duration::from_secs(
            get_ini("interval")
                .and_then(|s| s.parse().ok())
                .unwrap_or(2),
        ),
        grace: get_ini("grace")
            .and_then(|s| s.parse().ok())
            .unwrap_or(5),
        repeat: {
            let s: u64 = get_ini("repeat")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            (s > 0).then(|| Duration::from_secs(s))
        },
    };

    // Second pass: CLI arguments override config file values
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
            "--config" => { let _ = value("--config"); }, // already handled
            "--interval" => cfg.interval = Duration::from_secs(value("--interval").parse().unwrap_or(2)),
            "--grace" => cfg.grace = value("--grace").parse().unwrap_or(5),
            "--repeat" => {
                let s: u64 = value("--repeat").parse().unwrap_or(0);
                cfg.repeat = (s > 0).then(|| Duration::from_secs(s));
            }
            "-h" | "--help" => {
                println!("Usage: klipper-crash-alert [--config <path>] [--url <url>] [--audio <path>] [--interval <sec>] [--grace <polls>] [--repeat <sec>]");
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
        other => Health::Fault {
            reason: format!(
                "klippy_state={other}, klippy_connected={}",
                result["klippy_connected"].as_bool().unwrap_or(false)
            ),
            immediate: false,
        },
    }
}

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