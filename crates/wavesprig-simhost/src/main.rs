mod engine;

use std::{path::PathBuf, process::ExitCode, time::Duration};

use clap::Parser;
use wavesprig_core::{EndpointId, apo::APO_DLL_NAME};
use wavesprig_simhost::library::find_built_dll;
use windows::{
    Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
    core::GUID,
};

/// Drives the WaveSprig APO in an ordinary process and checks its output.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// APO DLL; by default looked up next to this program or in the build directory
    #[arg(long)]
    dll: Option<PathBuf>,
    /// Endpoint GUID; random by default
    #[arg(long)]
    endpoint: Option<EndpointId>,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    streams: u32,
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=32))]
    channels: u32,
    /// dwChannelMask; 0 means unspecified
    #[arg(long, default_value_t = 0, value_parser = parse_mask)]
    mask: u32,
    /// Output (mix format) channel count; defaults to --channels. Only hosting may differ
    #[arg(long, requires = "host", value_parser = clap::value_parser!(u32).range(1..=32))]
    output_channels: Option<u32>,
    /// Output dwChannelMask; defaults to --mask when the channel counts match, otherwise 0
    #[arg(long, requires = "host", value_parser = parse_mask)]
    output_mask: Option<u32>,
    /// Host an aggregatable stand-in and compare its output with a direct instance
    #[arg(long, value_parser = ["fake"])]
    host: Option<String>,
    /// Highest IAudioSystemEffects version of the stand-in (1, 2 or 3)
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=3))]
    fake_version: u32,
    /// Processing time per stream, such as 60s
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    duration: Duration,
    /// Device clock skew in ppm; positive means the device is faster
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    ppm: f64,
    /// Upper bound of a random extra delay per wake-up
    #[arg(long, default_value = "0ms", value_parser = parse_duration)]
    jitter: Duration,
    /// Interval between starting and stopping adjacent streams
    #[arg(long, default_value = "0ms", value_parser = parse_duration)]
    stagger: Duration,
    /// Wait between locking and the first process call
    #[arg(long, default_value = "0ms", value_parser = parse_duration)]
    preroll: Duration,
    #[arg(long, value_enum, default_value_t = SignalKind::Marker)]
    signal: SignalKind,
    /// Sine frequency in Hz
    #[arg(long, default_value_t = 440.0)]
    sine_hz: f64,
    /// Use one buffer for input and output
    #[arg(long)]
    in_place: bool,
    /// Print JSON instead of a summary
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SignalKind {
    Marker,
    Sine,
}

fn parse_duration(text: &str) -> Result<Duration, String> {
    let (number, scale) = if let Some(ms) = text.strip_suffix("ms") {
        (ms, 1e-3)
    } else if let Some(s) = text.strip_suffix('s') {
        (s, 1.0)
    } else {
        return Err("expected an ms or s unit, such as 10ms or 1.5s".into());
    };
    let value: f64 = number.trim().parse().map_err(|e| format!("{e}"))?;
    Duration::try_from_secs_f64(value * scale).map_err(|e| e.to_string())
}

fn parse_mask(text: &str) -> Result<u32, String> {
    match text.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => text.parse(),
    }
    .map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<bool, Box<dyn std::error::Error>> {
    // SAFETY: 本线程初始化为 MTA，与 audiodg 相同；进程结束前不反初始化。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    let dll = match &cli.dll {
        Some(dll) => dll.clone(),
        None => find_built_dll(&std::env::current_exe()?).ok_or_else(|| {
            format!("cannot find {APO_DLL_NAME}; run cargo build -p wavesprig-apo or pass --dll")
        })?,
    };
    let endpoint = match cli.endpoint {
        Some(endpoint) => endpoint,
        None => EndpointId::from_u128(GUID::new()?.to_u128()),
    };
    let report = engine::run(&cli, &dll, endpoint)?;
    if cli.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("endpoint {endpoint}, {} streams", report.streams.len());
        for (i, stream) in report.streams.iter().enumerate() {
            println!(
                "stream {i}: {} frames, {}",
                stream.frames,
                stream.error.as_deref().unwrap_or("OK")
            );
        }
        println!("can unload: {}", report.can_unload);
    }
    Ok(report.passed())
}
