# `LARP_TEST_AGILITY`

- **Default:** unset (Windows' own D3D12 runtime); a directory turns it on
- **Task:** test fix, outside the task list (larp-shader's GPU tests on Windows 10)
- **Owner:** @LightzzN0C0DE
- **PR:** this PR
- **Expires:** none: `cfg(test)` only, so there is no A/B to take; removed when the SM 6.6 tests no longer need it (Windows 10 machines gone, or the tests made on another runtime)
- **Menu:** no

`LARP_TEST_AGILITY=<dir>`, with an Agility SDK `D3D12Core.dll` in `<dir>` (for example the `D3D12` folder beside `larp.exe`, the runtime `apps/larp/src/agility.rs` names: `Microsoft.Direct3D.D3D12` 1.620 from nuget.org): larp-shader's GPU tests make their devices through that runtime (`ID3D12SDKConfiguration1::CreateDeviceFactory`, at the version the file carries), in `emit::host::create_device`. The switch is read only in test builds (`#[cfg(test)]`); larp.exe's `Host::new` (`translate` with pipeline checks) always makes its device with `D3D12CreateDevice`.

Why: Windows 10's own runtime reports SM 6.5 at most even on a card with SM 6.6 (an RX 9070 XT on 22H2 reports 0x65). larp.exe gets the Agility runtime through its exported `D3D12SDKVersion`, which a test program cannot export, so on Windows 10 every SM 6.6 GPU test failed with "no SM 6.6 device". Unset, or no Agility `D3D12Core.dll` in the directory (a line on stderr says so): Windows' own runtime, as before.
