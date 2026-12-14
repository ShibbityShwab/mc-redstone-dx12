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
//! * `--command-smoke` records two command lists (upload + readback copy + clear), submits,
//!   waits the fence and reads one byte back. It **does** submit GPU work and needs the lease;
//!   it is the W2 command-core acceptance probe (`renderer/docs/COMMAND.md` §8).
//! * `--probe-agility` is the opt-in D3D12 Independent Devices probe: it loads a side-by-side
//!   `D3D12Core.dll` via `ID3D12SDKConfiguration1::CreateDeviceFactory` and creates one device,
//!   then reads SHADER_MODEL / DXR / OPTIONS12 / OPTIONS21. It never changes the product's
//!   device path; inputs are `DX12_AGILITY_SDK_VERSION` + `DX12_AGILITY_SDK_PATH`. GPU LEASE
//!   REQUIRED (creates a device; submits no GPU work).

use std::process::ExitCode;

use redstone_gpu::cmd::command_smoke;
use redstone_gpu::device_smoke_test;
use redstone_gpu::{AdapterList, AgilityProbeConfig, Device, probe_independent_device};

/// One parsed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    ListAdapters,
    ProbeDevice,
    GpuCommandSmoke,
    ProbeAgility,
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
        Command::GpuCommandSmoke => command_smoke_test(),
        Command::ProbeAgility => probe_agility(),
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
        "--command-smoke" => Ok(Command::GpuCommandSmoke),
        "--probe-agility" => Ok(Command::ProbeAgility),
        "--diag-selftest" => Ok(Command::DiagSelfTest),
        "--help" | "-h" => Ok(Command::Help),
        other => Err(format!("unknown command: {other}")),
    }
}

fn print_usage() {
    println!(
        "dx12host — Redstone Render offscreen host (W2 device + command foundation)\n\
         usage:\n\
         \x20 dx12host --list-adapters   enumerate DXGI adapters (no D3D12 device; CPU-only)\n\
         \x20 dx12host --probe-device    create device + direct queue + fence and print caps;\n\
         \x20                             GPU LEASE REQUIRED; submits no GPU work\n\
         \x20 dx12host --command-smoke   record/submit two lists (upload, readback, clear),\n\
         \x20                             wait the fence and read one byte back;\n\
         \x20                             GPU LEASE REQUIRED\n\
         \x20 dx12host --probe-agility   Independent Devices probe (Agility SDK from a DLL):\n\
         \x20                             reads DX12_AGILITY_SDK_VERSION + DX12_AGILITY_SDK_PATH;\n\
         \x20                             creates one device on the side-by-side D3D12Core.dll\n\
         \x20                             and prints SM/DXR/OPTIONS12/OPTIONS21; GPU LEASE REQUIRED\n\
         \x20 dx12host --diag-selftest   resolve diagnostic sinks and write one evidence line;\n\
         \x20                             CPU-only\n\
         \x20 dx12host --help\n\
         diagnostics: {}",
        redstone_diag::log_path().display()
    );
    println!(
        "GPU lease (before --probe-device / --command-smoke): python factory\\cli.py lease \
         acquire --kind gpu"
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
    println!("caps line: {}", device.caps_line());
    let gate = device.graphics_gate();
    println!(
        "gate:     {} requirement=\"{}\"",
        gate.status_text(),
        gate.requirement
    );
    for note in gate.advisory_lines() {
        println!("note:     {note}");
    }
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

fn probe_agility() -> ExitCode {
    println!(
        "dx12host: --probe-agility — GPU LEASE REQUIRED: this creates one D3D12 device on a \
         side-by-side D3D12Core.dll via ID3D12SDKConfiguration1::CreateDeviceFactory; no queue, \
         command list or GPU work is created."
    );
    let config = match AgilityProbeConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("dx12host: --probe-agility: {error}");
            eprintln!(
                "dx12host: set DX12_AGILITY_SDK_VERSION (e.g. 621) and DX12_AGILITY_SDK_PATH \
                 (directory containing D3D12Core.dll)"
            );
            return ExitCode::from(2);
        }
    };
    match probe_independent_device(&config) {
        Ok(report) => {
            println!("getInterface: ok (ID3D12SDKConfiguration1)");
            println!(
                "deviceFactory: ok version={} path={}",
                report.sdk_version, report.sdk_path
            );
            println!("device: ok adapter={:?}", report.adapter);
            println!("shaderModel: {}", report.shader_model);
            println!("raytracingTier: {}", report.raytracing_tier);
            println!("options12: {}", report.options12);
            println!("options21: {}", report.options21);
            println!("evidence: {}", report.evidence_line);
            println!("agility probe: OK (no GPU work submitted)");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dx12host: --probe-agility FAILED: {error}");
            ExitCode::FAILURE
        }
    }
}

fn command_smoke_test() -> ExitCode {
    println!(
        "dx12host: --command-smoke — GPU LEASE REQUIRED: creates a D3D12 device, records two \
         command lists, submits them and waits for the queue fence."
    );
    let device = match device_smoke_test() {
        Ok(device) => device,
        Err(error) => {
            eprintln!("dx12host: --command-smoke FAILED to create the device: {error}");
            return ExitCode::FAILURE;
        }
    };
    print_device(&device);
    match command_smoke(&device) {
        Ok(report) => {
            println!("command: {}", report.stats.summary());
            println!("counters: {}", redstone_diag::snapshot().line());
            let clean = if report.validation_on && report.validation_sink {
                report.validation.is_clean().to_string()
            } else if report.validation_on {
                "unobservable".to_owned()
            } else {
                "n/a".to_owned()
            };
            println!(
                "validation: layer={} sink={} samples={} {} clean={}",
                if report.validation_on { "on" } else { "off" },
                report.validation_sink,
                report.infoqueue_samples,
                report.validation.summary(),
                clean
            );
            println!(
                "deletes: retired={} blocked={} resolved={} released={}",
                report.deletes.retired,
                report.deletes.blocked,
                report.deletes.resolved_blocked,
                report.deletes.released
            );
            println!(
                "readback: uploaded=0x{:02X} cleared=0x{:02X} fence={}",
                report.uploaded_byte, report.cleared_byte, report.fence_value
            );
            println!("evidence: {}", report.line);
            println!("log:      {}", redstone_diag::log_path().display());
            if report.uploaded_byte != 0x7F || report.cleared_byte != 0x00 {
                eprintln!("dx12host: --command-smoke FAILED: readback mismatch");
                return ExitCode::FAILURE;
            }
            if report.validation_on && !report.validation.is_clean() {
                // `command_smoke` already fails on a dirty session; this keeps the host honest
                // if that path ever changes.
                eprintln!(
                    "dx12host: --command-smoke FAILED: validation session is dirty ({})",
                    report.validation.summary()
                );
                for message in report
                    .validation_messages
                    .iter()
                    .filter(|message| message.severity.is_failure())
                    .take(8)
                {
                    eprintln!("dx12host:   {}", message.summary());
                }
                return ExitCode::FAILURE;
            }
            println!("command smoke: OK (2 submissions, fence signalled and awaited)");
            println!(
                "hint: run with DX12_DEBUG_LAYER=1 to assert a clean validation session \
                 (0 errors, 0 warnings; the optimized clear value is checked)."
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dx12host: --command-smoke FAILED: {error}");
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
            parse(&args(&["--command-smoke"])),
            Ok(Command::GpuCommandSmoke)
        );
        assert_eq!(
            parse(&args(&["--probe-agility"])),
            Ok(Command::ProbeAgility)
        );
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
