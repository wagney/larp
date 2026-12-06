//! Hardware probe for the mesh shader emulation path.
//!
//! Game-free, counters only (upstream convention): creates a D3D12 device,
//! prints the card's feature floor, then renders a synthetic meshlet workload
//! twice — once through the classic vertex pipeline (the control) and once
//! through the compute+indirect+vertex emulation (the test) — and compares
//! the two images pixel for pixel.
//!
//! The probe never touches the game. It is the hardware evidence half of
//! `docs/specs/mesh-shader-fallback.md`.

#![cfg(windows)]

mod d3d;
mod d3d_arms;
mod d3d_helpers;
mod workload;

use std::process::ExitCode;

fn main() -> ExitCode {
    match d3d::run() {
        Ok(report) => {
            println!("{report}");
            if report.contains("verdict=PASS") {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(e) => {
            eprintln!("probe failed: {e:#}");
            ExitCode::from(1)
        }
    }
}

// Referenced so the module is part of the build on all cfgs.
#[allow(unused_imports)]
use workload as _workload_use;
