use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_ITERATIONS: usize = 50;

fn main() {
    let binary = benchmark_binary();
    if !binary.is_file() {
        eprintln!(
            "benchmark binary not found at {}; run `cargo build --release --bin aush` first",
            binary.display()
        );
        std::process::exit(1);
    }

    let iterations = std::env::var("AUSH_BENCH_ITERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_ITERATIONS)
        .max(1);

    println!(
        "aush benchmark binary: {} (iterations: {iterations})",
        binary.display()
    );
    report(
        "startup --version",
        measure(&binary, &["--version"], iterations),
    );
    report(
        "command -c /usr/bin/true",
        measure(&binary, &["-c", "/usr/bin/true"], iterations),
    );
}

fn benchmark_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("AUSH_BIN") {
        return PathBuf::from(path);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/aush")
}

fn measure(binary: &Path, args: &[&str], iterations: usize) -> (Duration, Duration, Duration) {
    for _ in 0..3 {
        run_once(binary, args);
    }

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        run_once(binary, args);
        samples.push(started.elapsed());
    }
    samples.sort();

    let min = samples[0];
    let median = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    (min, median, p95)
}

fn run_once(binary: &Path, args: &[&str]) {
    let status = Command::new(binary)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run aush benchmark child");
    if !status.success() {
        eprintln!("benchmark command failed: {args:?}");
        std::process::exit(1);
    }
}

fn report(label: &str, timings: (Duration, Duration, Duration)) {
    let (min, median, p95) = timings;
    println!(
        "{label}: min={:.2} ms median={:.2} ms p95={:.2} ms",
        min.as_secs_f64() * 1000.0,
        median.as_secs_f64() * 1000.0,
        p95.as_secs_f64() * 1000.0
    );
}
