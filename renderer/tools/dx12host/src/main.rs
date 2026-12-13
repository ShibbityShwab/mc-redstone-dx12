//! Offscreen host for the Rust renderer: adapter listing, device probe and diagnostics
//! self-test (W2).
//!
//! The GPU lane is deliberately explicit:
//!
//! * `--list-adapters` only enumerates DXGI adapters (no D3D12 device),
//! * `--diag-selftest` only resolves the diagnostic workspace/sinks and writes one evidence
//!   line (no GPU),
//! * `--probe-device` creates a D3D12 device + direct queue + fence and submits **no** GPU
//!   work. It still needs the factory GPU lease because it creates a device; the command
//!   prints that note itself.

use std::process::ExitCode;

use redstone_gpu::device_smoke_test;
use redstone_gpu::{AdapterList, Device};

/// One parsed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    ListAdapters,
    ProbeDevice,
    DiagSelfTest,
    Help,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("dx12host: {error}");
            print_usage();
            return ExitCode::from(2);
        }
    };
    match command {
        Command::ListAdapters => list_adapters(),
        Command::ProbeDevice => probe_device(),
        Command::DiagSelfTest => diag_selftest(),
        Command::Help => {
            print_usage();
            ExitCode::SUCCESS
        }
    }
}

fn parse(args: &[String]) -> Result<Command, String> {
    let [first, rest @ ..] = args else {
        return Ok(Command::Help);
    };
    if !rest.is_empty() {
        return Err(format!("unexpected argument(s) after {first}"));
    }
    match first.as_str() {
        "--list-adapters" => Ok(Command::ListAdapters),
        "--probe-device" => Ok(Command::ProbeDevice),
        "--diag-selftest" => Ok(Command::DiagSelfTest),
        "--help" | "-h" => Ok(Command::Help),
        other => Err(format!("unknown command: {other}")),
    }
}

fn print_usage() {
    println!(
        "dx12host — Redstone Render offscreen host (W2 device foundation)\n\
         usage:\n\
         \x20 dx12host --list-adapters   enumerate DXGI adapters (no D3D12 device; CPU-only)\n\
         \x20 dx12host --probe-device    create device + direct queue + fence and print caps;\n\
         \x20                             GPU LEASE REQUIRED; submits no GPU work\n\
         \x20 dx12host --diag-selftest   resolve diagnostic sinks and write one evidence line;\n\
         \x20                             CPU-only\n\
         \x20 dx12host --help\n\
         diagnostics: {}",
        redstone_diag::log_path().display()
    );
    println!(
        "GPU lease (before running --probe-device): python factory\\cli.py lease acquire --kind gpu"
    );
}

fn list_adapters() -> ExitCode {
    match AdapterList::enumerate() {
        Ok(adapters) => {
            let preferred = adapters.preferred().map(|entry| entry.info().index);
            for info in adapters.iter() {
                let is_preferred = preferred == Some(info.index);
                println!(
                    "{} preferred={}",
                    info.summary(),
                    if is_preferred { "yes" } else { "no" }
                );
            }
            println!("adapters: {}", adapters.len());
            println!(
                "note: D3D12 support is verified by --probe-device (device creation; GPU lease \
                 required)."
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dx12host: --list-adapters failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn probe_device() -> ExitCode {
    println!(
        "dx12host: --probe-device — GPU LEASE REQUIRED: this creates a D3D12 device, a direct \
         queue and a queue fence."
    );
    println!(
        "dx12host: no command list, allocator or ExecuteCommandLists call is made \
         (gpu_work=0)."
    );
    match device_smoke_test() {
        Ok(device) => {
            print_device(&device);
            println!("smoke: OK (no GPU work submitted)");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dx12host: --probe-device FAILED: {error}");
            if error.is_device_lost() {
                eprintln!(
                    "dx12host: the device-lost line above was also written to {}",
                    redstone_diag::log_path().display()
                );
            }
            ExitCode::FAILURE
        }
    }
}

fn print_device(device: &Device) {
    let info = device.adapter_info();
    println!("adapter:  {}", info.summary());
    println!("device:   {}", device.caps().summary());
    println!("caps:     {}", device.capabilities());
    println!(
        "queue:    direct timestamp_frequency={}",
        device.timestamp_frequency()
    );
    println!(
        "fence:    completed={} next={}",
        device.fence().get_completed(),
        device.fence().next_value()
    );
    println!(
        "validation: debug_layer={} gpu_validation={} dred={} info_queue={}",
        device.debug_layer_enabled(),
        device.gpu_validation_enabled(),
        device.dred_armed(),
        device.info_queue_available()
    );
}

fn diag_selftest() -> ExitCode {
    let workspace = redstone_diag::workspace_dir();
    println!("workspace:      {}", workspace.display());
    println!("main log:       {}", redstone_diag::log_path().display());
    println!(
        "validation log: {}",
        redstone_diag::validation_log_path().display()
    );
    for name in [
        "DX12_WORKSPACE",
        "DX12_LOG_VERBOSE",
        "DX12_DEBUG_LAYER",
        "DX12_DEBUG_LAYER_INFO",
        "DX12_DEBUG_GPU_VALIDATION",
        "DX12_DRED",
        "DX12_DIAG_MAX_MB",
    ] {
        println!("{name}={}", env_text(name));
    }

    let counters = redstone_diag::snapshot();
    println!("counters:       {}", counters.line());
    let line = format!(
        "[dx12-host] diag selftest ok pid={} counters={}",
        std::process::id(),
        counters.len()
    );
    if !redstone_diag::evidence(&line) {
        eprintln!("dx12host: --diag-selftest FAILED: diagnostic sink could not be opened");
        return ExitCode::FAILURE;
    }
    println!("wrote:          {line}");
    println!("selftest: OK (CPU only; no D3D12 device created)");
    ExitCode::SUCCESS
}

fn env_text(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| "<unset>".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_the_documented_commands() {
        assert_eq!(parse(&[]), Ok(Command::Help));
        assert_eq!(
            parse(&args(&["--list-adapters"])),
            Ok(Command::ListAdapters)
        );
        assert_eq!(parse(&args(&["--probe-device"])), Ok(Command::ProbeDevice));
        assert_eq!(
            parse(&args(&["--diag-selftest"])),
            Ok(Command::DiagSelfTest)
        );
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn rejects_unknown_commands_and_trailing_arguments() {
        assert!(parse(&args(&["--gpu-work"])).is_err());
        assert!(parse(&args(&["--probe-device", "extra"])).is_err());
    }
}
