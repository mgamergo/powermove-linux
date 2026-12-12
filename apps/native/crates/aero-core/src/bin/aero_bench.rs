#[cfg(target_os = "macos")]
#[path = "../aero_bench_macos.rs"]
mod macos;

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("aero_bench: the benchmark requires macOS process counters");
    std::process::ExitCode::from(2)
}
