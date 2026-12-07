"""Summarize larp measurement runs and compare interleaved A/B arms.

Porto task M26 (moesuito-dev/porto#618); adapted from moesuito-dev/victory-native
tools/measure/resumo_rua.py at commit de82dc152f928e74360a0283e1c709933b9efcba,
GPL-3.0-or-later, Porto and victory-native contributors.

Reads larp_gpu::host 5-second frame lines, larp_gpu::host "times between presents"
lines (and optional PresentMon CSV), companion <log>.mem.csv memory/VRAM samples
(with fallback to larp's diagnostic memory log lines), and warm-check counters:
  - larp_gpu::host: "without a host pipeline (N being made)" (peak queue depth)
  - larp_gpu::pipeline::blobs: cumulative "made_without=N" delta (diagnostics builds only;
    crates/larp-gpu/src/pipeline/blobs.rs:712-742)
  - Porto E21 mid-game pipeline/translation probe (LARP_E21_PROBE=1, PR #15 porto-e21probe)

Usage:
  python -I -X utf8 tools/measure/summarize_run.py <log> [<log> ...] [--from HH:MM:SS] [--to HH:MM:SS]
  python -I -X utf8 tools/measure/summarize_run.py --ab --off <log>[@HH:MM:SS-HH:MM:SS] ... --on <log>[@HH:MM:SS-HH:MM:SS] ...

Exit codes: 0 done; 2 usage error; 3 an A/B whose runs do not share one declared frame limit and one
declared Reflex mode (ADR 0054): the report prints the numbers but no delta or verdict.
"""

from __future__ import annotations

import csv
import json
import math
import os
import re
import statistics as st
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

E21_BLIND_SPOT_NOTICE = (
    'larp\'s "being made" counter does not see the mid-game shader translation path '
    "(moesuito-dev/porto E21); until E21's probe (LARP_E21_PROBE=1) is active, mid-game "
    "shader translations are not counted."
)

NOISE_THRESHOLD_PCT = 5.0
VRAM_BUDGET_PCT = 5.0

# larp_gpu::host 5-second summary line (crates/larp-gpu/src/host.rs):
#   2026-12-06T10:00:05.123456Z  INFO larp_gpu::host: 24.5 fps, 40.8 ms/frame (18.2 ms preparing: copies 1.4 ms 12.0 MB; 19.5 ms on the GPU; 0.3 ms copying back 0.5 MB), 4200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions
R_HOST_LARP = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z\s+INFO\s+larp_gpu::host:\s+"
    r"([\d.]+)\s+fps,\s+([\d.]+)\s+ms/frame\s+"
    r"\(([\d.]+)\s+ms\s+preparing:\s+copies\s+([\d.]+)\s+ms\s+([\d.]+)\s+MB;\s+"
    r"([\d.]+)\s+ms\s+on\s+the\s+GPU;\s+"
    r"([\d.]+)\s+ms\s+copying\s+back\s+([\d.]+)\s+MB\),\s+"
    r"(\d+)\s+draws/frame;\s+dropped\s+per\s+frame:\s+(\d+)\s+without\s+a\s+host\s+pipeline\s+"
    r"\((\d+)\s+being\s+made\)"
)

# Legacy victory_gpu::host fallback for compatibility when inspecting historical logs:
R_HOST_VICTORY = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z\s+INFO\s+victory_gpu::host:\s+"
    r"([\d.]+)\s+fps,\s+([\d.]+)\s+ms/frame\s+"
    r"\(([\d.]+)\s+preparing:\s+copies\s+([\d.]+)\s+ms\s+([\d.]+)\s+MB(?:,\s+textures\s+[\d.]+\s+ms\s+[\d.]+\s+MB)?;\s+"
    r"([\d.]+)\s+on\s+the\s+GPU;\s+"
    r"([\d.]+)\s+copying\s+back\s+([\d.]+)\s+MB\),\s+"
    r"(\d+)\s+draws/frame.*?\((\d+)\s+being\s+made\)"
)

# larp_gpu::host present intervals (crates/larp-gpu/src/host.rs):
#   2026-12-06T10:00:05.200000Z  INFO larp_gpu::host: times between presents over 120 frames: shortest 32.1 ms, median 40.5, 95th percentile 51.2, 99th 64.8, longest 112.4; change from one to the next: median 2.1 ms, 95th percentile 8.4, largest 45.0
R_PRESENTS = re.compile(
    r"(\d\d:\d\d:\d\d(?:\.\d+)?)Z\s+INFO\s+(?:larp|victory)_gpu::host:\s+"
    r"times\s+between\s+presents\s+over\s+(\d+)\s+frames:\s+"
    r"shortest\s+([\d.]+)\s+ms,\s+median\s+([\d.]+),\s+"
    r"95th\s+percentile\s+([\d.]+),\s+99th\s+([\d.]+),\s+longest\s+([\d.]+)"
)

# Legacy 1-second frame times line (if emitted):
R_FT_1S = re.compile(
    r"(\d\d:\d\d:\d\d(?:\.\d+)?)Z.*frame times:\s+(\d+)\s+frames,\s+median\s+([\d.]+)\s+ms,\s+"
    r"p95\s+([\d.]+),\s+p99\s+([\d.]+),\s+longest\s+([\d.]+);\s+(\d+)\s+over\s+50\s+ms,\s+(\d+)\s+over\s+100\s+ms"
)

# Diagnostics build pipeline blob cumulative counter (crates/larp-gpu/src/pipeline/blobs.rs:712-735,
# emitted only under #[cfg(feature = "diagnostics")] at blobs.rs:739-742):
R_BLOBS_DIAG = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*larp_gpu::pipeline::blobs:.*\bmade_without=(\d+)"
)

# Shader cache misses summary line (crates/larp-gpu/src/queue.rs:1069, tracing::debug!).
# Plain release builds cap logging at LevelFilter::INFO (crates/larp-core/src/logging.rs:48-52),
# so this line is only emitted under --features diagnostics. Optional colon keeps legacy compatibility.
R_SHADER_MISSES = re.compile(
    r"shaders:?\s+from the cache and translated so far hits=\d+ misses=(\d+)"
)

# Porto E21 mid-game pipeline/translation probe (LARP_E21_PROBE=1, crates/porto-e21probe/src/lib.rs):
#   banner (lib.rs:79-81): "e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play"
#   boot   (lib.rs:609-612): "e21: the boot, until the title got its input: <the 5 s line's counts>"
#   make   (lib.rs:425-444): "... translations=N ... e21: a pipeline made in play"
#   loose  (lib.rs:482): "... e21: a translation outside a pipeline make"
#   5 s    (lib.rs:184-191,259-277,620-624; emitted only when the window is not empty):
#          "e21: the last 5 s: makes: drawing threads D in X ms (longest Y), workers W in X ms (longest Y),
#           other O in X ms (longest Y); drawing threads' waits N in X ms (longest Y); translations T in X ms
#           (longest Y) (cache F found, M missed, S written), OUT of them outside a make; driver: ...
#           (draws skipped since the hold: N)"
R_E21_BANNER = re.compile(
    r"e21 probe \(LARP_E21_PROBE=1\):|e21: the boot, until the title got its input:"
)
R_E21_MAKE = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*e21: a pipeline made in play"
)
R_E21_MAKE_TRANS = re.compile(r"\btranslations=(\d+)")
R_E21_OUTSIDE = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*e21: a translation outside a pipeline make"
)
R_E21_5S = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*e21: the last 5 s: makes: drawing threads (\d+) in [^,]+, "
    r"workers (\d+) in [^,]+, other (\d+) in [^;]+;.*?translations (\d+) in [^;]+"
    r"\(cache \d+ found, \d+ missed, \d+ written\),\s*(\d+)(?:\s+in\s+[^;]+?)?\s+of them outside a make"
)

# Diagnostic log memory fallback lines (copystat.rs & host.rs):
R_MEM_LOG = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*memory:\s+([\d.]+)\s+MB\s+private\s+\(([\d.]+)\s+MB\s+of\s+it\s+in\s+memory"
)
R_VRAM_LOG = re.compile(
    r"(\d\d:\d\d:\d\d)\.\d+Z.*video memory as the system counts it,.*?the card's own:\s+budget\s+(\d+)\s+MB,\s+in use\s+(\d+)\s+MB"
)

# Active LARP_* environment lines in control.cmd RUN HEADER:
R_ENV_UPSCALER = re.compile(r"^LARP_UPSCALER=(.*)$")
R_ENV_RESOLUTION = re.compile(r"^LARP_RESOLUTION=(.*)$")
R_ENV_FRAME_RATE = re.compile(r"^LARP_FRAME_RATE=(.*)$")
R_ENV_REFLEX = re.compile(r"^LARP_REFLEX=(.*)$")

# NVIDIA Reflex as larp gave it to the driver (crates/larp-gpu/src/reflex.rs:186-240):
#   "Reflex: low latency mode on; the update thread sleeps ... boost=false"   (on, or boost with boost=true)
#   "Reflex: low latency mode off"
#   "Reflex: not available: <why>"                                          (no nvapi64.dll: AMD, or none loaded)
#   "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode ..."
# With Reflex asked off and NVAPI never loaded, larp says nothing: no line means off.
R_REFLEX_LOG = re.compile(
    r"larp_gpu::reflex:\s+Reflex:\s+(low latency mode on|low latency mode off|not available|NvAPI_D3D_SetSleepMode refused)"
)
R_REFLEX_BOOST = re.compile(r"\bboost=(true|false)\b")

# Upscaler FidelityFX context creation (crates/larp-gpu/src/dlss.rs:950-959):
#   2026-12-06T10:37:10.962282Z  INFO larp_gpu::dlss: upscaler: the title made its FidelityFX context upscaler="FSR" flags=0x29 hdr=true depth_inverted=true auto_exposure=true max_render=1920x1080 max_upscale=3840x2160
R_FFX_CONTEXT = re.compile(
    r'larp_gpu::dlss:\s+upscaler:\s+the title made its FidelityFX context\s+'
    r'upscaler="([^"]+)".*?\bmax_render=(\d+x\d+)\s+max_upscale=(\d+x\d+)'
)

# Startup upscaler availability failure (apps/larp/src/run.rs:356):
#   dlss           FSR not there: LARP_FSR_PATH unset (the folder of amd_fidelityfx_loader_dx12.dll)
R_UPSCALER_NOT_THERE = re.compile(
    r"^dlss\s+(FSR|DLSS|DittoSR)\s+not there:\s*(.+)$"
)

R_WINDOW_SPEC = re.compile(r"^(.*)@(\d{1,2}:\d{2}:\d{2})-(\d{1,2}:\d{2}:\d{2})$")


def _normalize_reflex(raw: str) -> Optional[str]:
    """Map LARP_REFLEX values (crates/larp-game/src/settings.rs, key "reflex") to off/on/boost."""
    low = raw.strip().lower()
    if not low:
        return None
    return {"0": "off", "1": "on", "2": "boost"}.get(low, low)


def run_valid(r: "RunSummary") -> bool:
    """A run measured the condition it asked for: its upscaler, output size and Reflex."""
    return r.upscaler_valid and r.reflex_valid


def _normalize_upscaler(raw: str) -> Optional[str]:
    """Map LARP_UPSCALER values (crates/larp-hle/src/settings.rs:219-226) to larp_gpu::dlss::name()."""
    val = raw.strip()
    if not val:
        return None
    low = val.lower()
    if low in ("0", "off"):
        return "OWN"
    if low in ("1", "dlss"):
        return "DLSS"
    if low in ("2", "fsr"):
        return "FSR"
    if low in ("3", "dittosr"):
        return "DittoSR"
    return val


def parse_clock(arg: Optional[str], flag: str) -> str:
    m = re.fullmatch(r"([0-9]{1,2}):([0-9]{2}):([0-9]{2})", arg or "")
    if not m or int(m[1]) > 23 or int(m[2]) > 59 or int(m[3]) > 59:
        raise ValueError(f"{flag}{' ' + arg if arg else ''}: expected HH:MM:SS (UTC)")
    return f"{int(m[1]):02d}:{int(m[2]):02d}:{int(m[3]):02d}"


def split_log_spec(spec: str) -> Tuple[str, Optional[str], Optional[str]]:
    """Parse '<path>' or '<path>@HH:MM:SS-HH:MM:SS'."""
    m = R_WINDOW_SPEC.match(spec)
    if not m:
        return spec, None, None
    return m.group(1), parse_clock(m.group(2), "@from"), parse_clock(m.group(3), "@to")


def clock_to_sec(t: str) -> int:
    hh, mm, ss = (int(x) for x in t[:8].split(":"))
    return hh * 3600 + mm * 60 + ss


def span_sec(a: str, b: str) -> int:
    return (clock_to_sec(b) - clock_to_sec(a)) % 86400


def in_window(t: str, a: Optional[str], b: Optional[str]) -> bool:
    t8 = t[:8]
    if a is not None and b is not None and a > b:
        return t8 >= a or t8 <= b
    return (a is None or t8 >= a) and (b is None or t8 <= b)


def median_or_nan(vals: Sequence[float]) -> float:
    return float(st.median(vals)) if vals else float("nan")


def max_or_nan(vals: Sequence[float]) -> float:
    return float(max(vals)) if vals else float("nan")


def nearest_rank(sorted_vals: Sequence[float], p: float) -> float:
    if not sorted_vals:
        return float("nan")
    idx = max(0, math.ceil(p * len(sorted_vals)) - 1)
    return float(sorted_vals[min(idx, len(sorted_vals) - 1)])


def fmt_num(val: float, digits: int = 1) -> str:
    if val is None or math.isnan(val):
        return "-"
    return f"{val:.{digits}f}"


@dataclass
class SpikeEvent:
    utc: str
    ms: float
    source: str
    count: int = 1


@dataclass
class RunSummary:
    log_path: str
    name: str
    window_from: Optional[str] = None
    window_to: Optional[str] = None
    n_5s: int = 0
    fps: float = float("nan")
    ms_frame: float = float("nan")
    prep_ms: float = float("nan")
    copy_ms: float = float("nan")
    gpu_ms: float = float("nan")
    copyback_ms: float = float("nan")
    draws: float = float("nan")
    ft_source: str = "none"
    ft_frames: int = 0
    ft50: float = float("nan")
    ft95: float = float("nan")
    ft99: float = float("nan")
    worst_ms: float = float("nan")
    over_100_count: int = 0
    over_100_exact: bool = False
    over_100_events: List[SpikeEvent] = field(default_factory=list)
    local_vram_mb_med: float = float("nan")
    local_vram_mb_max: float = float("nan")
    private_gb_med: float = float("nan")
    private_gb_max: float = float("nan")
    ws_gb_med: float = float("nan")
    ws_gb_max: float = float("nan")
    mem_source: str = "none"
    being_made_peak: int = 0
    being_made_lines: int = 0
    blobs_diag_seen: bool = False
    blobs_made_delta: int = 0
    pipelines_made: int = 0
    shader_misses: Optional[int] = None
    e21_active: bool = False
    e21_makes: int = 0
    e21_translations: int = 0
    e21_probe_count: Optional[int] = None
    warm: bool = False
    warm_counters: str = "larp_gpu::host 'being made'"
    warm_blind_spot: str = E21_BLIND_SPOT_NOTICE
    note: str = ""
    console: str = ""
    asked_upscaler: Optional[str] = None
    asked_resolution: Optional[str] = None
    active_upscaler: Optional[str] = None
    max_render: Optional[str] = None
    max_upscale: Optional[str] = None
    upscaler_valid: bool = True
    frame_rate: Optional[str] = None
    reflex_asked: Optional[str] = None
    reflex_state: Optional[str] = None
    reflex_valid: bool = True
    sheet_path: str = ""
    warnings: List[str] = field(default_factory=list)


def _read_mem_csv(
    mem_csv: Path, w_from: Optional[str], w_to: Optional[str]
) -> Tuple[List[float], List[float], List[float], bool]:
    local_vram: List[float] = []
    private_gb: List[float] = []
    ws_gb: List[float] = []
    fallback_local: List[float] = []
    fallback_priv: List[float] = []
    fallback_ws: List[float] = []
    if not mem_csv.is_file():
        return local_vram, private_gb, ws_gb, False

    with mem_csv.open("r", encoding="utf-8-sig", errors="replace", newline="") as fh:
        reader = csv.DictReader(fh)
        for row in reader:
            utc_raw = (row.get("utc") or "").strip()
            m = re.search(r"(\d\d:\d\d:\d\d)", utc_raw)
            t_clock = m.group(1) if m else None

            def _flt(col: str) -> Optional[float]:
                raw = (row.get(col) or "").strip()
                if not raw:
                    return None
                try:
                    return float(raw)
                except ValueError:
                    return None

            lv = _flt("local_vram_mb")
            pg = _flt("private_gb")
            wg = _flt("ws_gb")
            if lv is not None:
                fallback_local.append(lv)
            if pg is not None:
                fallback_priv.append(pg)
            if wg is not None:
                fallback_ws.append(wg)

            if t_clock is None or in_window(t_clock, w_from, w_to):
                if lv is not None:
                    local_vram.append(lv)
                if pg is not None:
                    private_gb.append(pg)
                if wg is not None:
                    ws_gb.append(wg)

    # If window timestamps did not overlap (e.g., short/misaligned file), fall back to full file and flag it.
    if not (local_vram or private_gb or ws_gb):
        has_fallback = bool(fallback_local or fallback_priv or fallback_ws)
        return fallback_local, fallback_priv, fallback_ws, has_fallback
    return local_vram, private_gb, ws_gb, False


def _read_presentmon_csv(
    pm_csv: Path, w_from: Optional[str], w_to: Optional[str]
) -> Tuple[List[float], List[SpikeEvent]]:
    """Read per-frame MsBetweenPresents from PresentMon CSV if available."""
    if not pm_csv.is_file():
        return [], []
    ms_list: List[float] = []
    spikes: List[SpikeEvent] = []
    with pm_csv.open("r", encoding="utf-8-sig", errors="replace", newline="") as fh:
        reader = csv.DictReader(fh)
        fields = set(reader.fieldnames or [])
        if "MsBetweenPresents" not in fields:
            return [], []
        # When the capture carries InMeasurement (written by the harness from the
        # exact QPC endpoints), it is the authoritative cut: the clock columns
        # truncate to whole seconds, so a clock compare alone keeps up to ~2 s of
        # frames the measurement never ran, and the load ledger filters on the
        # exact endpoints already.
        exact_cut = "InMeasurement" in fields
        for idx, row in enumerate(reader, start=1):
            raw_ms = (row.get("MsBetweenPresents") or "").strip()
            if not raw_ms or raw_ms == "NA":
                continue
            try:
                val = float(raw_ms)
            except ValueError:
                continue
            if exact_cut and (row.get("InMeasurement") or "").strip() != "1":
                continue
            # Prefer a column that carries a clock time. Real harness captures use
            # --qpc_time (CPUStartQPC) for the ledger, and auto-run adds CPUStartDateTime
            # from its paired UTC/QPC measurement endpoints. TimeInSeconds is relative to
            # the capture start, so a numeric value there must not hide that clock column.
            ts_raw = ""
            m = None
            for column in ("CPUStartDateTime", "DateTime", "CPUStartTime", "TimeInSeconds"):
                candidate = (row.get(column) or "").strip()
                if not candidate:
                    continue
                if not ts_raw:
                    ts_raw = candidate
                m = re.search(r"(\d\d:\d\d:\d\d(?:\.\d+)?)", candidate)
                if m:
                    ts_raw = candidate
                    break
            # Filter by clock time only when an explicit HH:MM:SS column is present.
            # in_window already handles a missing endpoint; requiring both endpoints here
            # served no purpose.
            if m and not in_window(m.group(1), w_from, w_to):
                continue
            ms_list.append(val)
            if val > 100.0:
                stamp = ts_raw if ts_raw else f"frame#{idx}"
                spikes.append(SpikeEvent(utc=stamp, ms=val, source="presentmon", count=1))
    return ms_list, spikes


def analyze_log(
    log_path: str,
    t_from: Optional[str] = None,
    t_to: Optional[str] = None,
    min_draws: int = 300,
    mem_csv_override: Optional[str] = None,
    presentmon_override: Optional[str] = None,
    sheet_path: str = "",
) -> RunSummary:
    p = Path(log_path)
    summary = RunSummary(
        log_path=str(p),
        name=p.stem,
        sheet_path=sheet_path,
    )

    host_rows: List[Tuple[str, float, float, float, float, float, float, float, float, int, int]] = []
    present_rows: List[Tuple[str, int, float, float, float, float, float]] = []
    ft1s_rows: List[Tuple[str, int, float, float, float, float, int, int]] = []
    blob_diag_rows: List[Tuple[str, int]] = []
    e21_active = False
    e21_make_rows: List[Tuple[str, int]] = []
    e21_outside_rows: List[str] = []
    e21_5s_rows: List[Tuple[str, int, int, int]] = []
    mem_log_priv: List[Tuple[str, float, float]] = []
    vram_log_used: List[Tuple[str, float]] = []
    in_env_header = False
    missing_upscalers: Dict[str, str] = {}

    with p.open("r", encoding="utf-8", errors="replace") as fh:
        for line in fh:
            if line.startswith("Note      :"):
                summary.note = line.split(":", 1)[1].strip()
                continue
            if line.startswith("Console   :"):
                summary.console = line.split(":", 1)[1].strip()
                continue
            stripped = line.strip()
            if stripped == "--- Active LARP_* env ---":
                in_env_header = True
                continue
            if in_env_header:
                if stripped.startswith("==="):
                    in_env_header = False
                    continue
                m = R_ENV_UPSCALER.match(stripped)
                if m:
                    summary.asked_upscaler = _normalize_upscaler(m.group(1))
                    continue
                m = R_ENV_RESOLUTION.match(stripped)
                if m:
                    summary.asked_resolution = m.group(1).strip() or None
                    continue
                m = R_ENV_FRAME_RATE.match(stripped)
                if m:
                    summary.frame_rate = m.group(1).strip() or None
                    continue
                m = R_ENV_REFLEX.match(stripped)
                if m:
                    summary.reflex_asked = _normalize_reflex(m.group(1))
                    continue

            m = R_REFLEX_LOG.search(line)
            if m:
                said = m.group(1)
                if said == "low latency mode on":
                    b = R_REFLEX_BOOST.search(line)
                    summary.reflex_state = "boost" if b and b.group(1) == "true" else "on"
                elif said == "low latency mode off":
                    summary.reflex_state = "off"
                elif said == "not available":
                    summary.reflex_state = "unavailable"
                else:
                    summary.reflex_state = "refused"
                continue

            m = R_UPSCALER_NOT_THERE.match(stripped)
            if m:
                missing_upscalers[m.group(1)] = m.group(2).strip()
                continue

            m = R_FFX_CONTEXT.search(line)
            if m:
                summary.active_upscaler = m.group(1)
                summary.max_render = m.group(2)
                summary.max_upscale = m.group(3)
                continue

            m = R_HOST_LARP.search(line)
            if m:
                host_rows.append(
                    (
                        m.group(1),
                        float(m.group(2)),   # fps
                        float(m.group(3)),   # ms/frame
                        float(m.group(4)),   # preparing ms
                        float(m.group(5)),   # copies ms
                        float(m.group(7)),   # gpu ms
                        float(m.group(8)),   # copyback ms
                        float(m.group(6)),   # copy MB
                        float(m.group(9)),   # copyback MB
                        int(m.group(10)),    # draws/frame
                        int(m.group(12)),    # being made
                    )
                )
                continue

            m = R_HOST_VICTORY.search(line)
            if m:
                host_rows.append(
                    (
                        m.group(1),
                        float(m.group(2)),
                        float(m.group(3)),
                        float(m.group(4)),
                        float(m.group(5)),
                        float(m.group(7)),
                        float(m.group(8)),
                        float(m.group(6)),
                        float(m.group(9)),
                        int(m.group(10)),
                        int(m.group(11)),
                    )
                )
                continue

            m = R_PRESENTS.search(line)
            if m:
                present_rows.append(
                    (
                        m.group(1),
                        int(m.group(2)),
                        float(m.group(3)),
                        float(m.group(4)),
                        float(m.group(5)),
                        float(m.group(6)),
                        float(m.group(7)),
                    )
                )
                continue

            m = R_FT_1S.search(line)
            if m:
                ft1s_rows.append(
                    (
                        m.group(1),
                        int(m.group(2)),
                        float(m.group(3)),
                        float(m.group(4)),
                        float(m.group(5)),
                        float(m.group(6)),
                        int(m.group(7)),
                        int(m.group(8)),
                    )
                )
                continue

            m = R_BLOBS_DIAG.search(line)
            if m:
                blob_diag_rows.append((m.group(1), int(m.group(2))))
                continue

            if R_E21_BANNER.search(line):
                e21_active = True
                continue

            m = R_E21_MAKE.search(line)
            if m:
                e21_active = True
                tm = R_E21_MAKE_TRANS.search(line)
                e21_make_rows.append((m.group(1), int(tm.group(1)) if tm else 0))
                continue

            m = R_E21_OUTSIDE.search(line)
            if m:
                e21_active = True
                e21_outside_rows.append(m.group(1))
                continue

            m = R_E21_5S.search(line)
            if m:
                e21_active = True
                makes_5s = int(m.group(2)) + int(m.group(3)) + int(m.group(4))
                e21_5s_rows.append((m.group(1), makes_5s, int(m.group(5)), int(m.group(6))))
                continue

            m = R_SHADER_MISSES.search(line)
            if m:
                summary.shader_misses = int(m.group(1))
                continue

            m = R_MEM_LOG.search(line)
            if m:
                mem_log_priv.append((m.group(1), float(m.group(2)) / 1024.0, float(m.group(3)) / 1024.0))
                continue

            m = R_VRAM_LOG.search(line)
            if m:
                vram_log_used.append((m.group(1), float(m.group(3))))
                continue

    explicit_window = t_from is not None or t_to is not None
    w_from, w_to = t_from, t_to
    if w_from is None or w_to is None:
        scene_rows = [r for r in host_rows if r[9] >= min_draws]
        trimmed = scene_rows[3:] if len(scene_rows) > 6 else scene_rows
        ends = [r[0] for r in (trimmed or host_rows)]
        if ends:
            if w_from is None:
                w_from = ends[0]
            if w_to is None:
                w_to = ends[-1]
    summary.window_from = w_from
    summary.window_to = w_to

    if explicit_window:
        sel_host = [r for r in host_rows if in_window(r[0], w_from, w_to)]
    else:
        sel_host = [r for r in host_rows if in_window(r[0], w_from, w_to) and r[9] >= min_draws]

    summary.n_5s = len(sel_host)
    if sel_host:
        summary.fps = median_or_nan([r[1] for r in sel_host])
        summary.ms_frame = median_or_nan([r[2] for r in sel_host])
        summary.prep_ms = median_or_nan([r[3] for r in sel_host])
        summary.copy_ms = median_or_nan([r[4] for r in sel_host])
        summary.gpu_ms = median_or_nan([r[5] for r in sel_host])
        summary.copyback_ms = median_or_nan([r[6] for r in sel_host])
        summary.draws = median_or_nan([float(r[9]) for r in sel_host])
    else:
        if host_rows and not explicit_window:
            max_d = max(r[9] for r in host_rows)
            summary.warnings.append(
                f"no 5 s host lines at or above min_draws={min_draws} in window (saw {len(host_rows)} lines, max draws={max_d})"
            )
        else:
            summary.warnings.append("no 5 s host lines found in window")

    # Frametime distribution and >100 ms spikes:
    # Prefer PresentMon CSV (per-frame exact), else 1 s frame-time lines, else larp's "times between presents" intervals.
    pm_path = Path(presentmon_override) if presentmon_override else p.with_suffix(".presentmon.csv")
    pm_ms, pm_spikes = _read_presentmon_csv(pm_path, w_from, w_to)
    sel_ft1s = [r for r in ft1s_rows if in_window(r[0], w_from, w_to)]
    sel_presents = [r for r in present_rows if in_window(r[0], w_from, w_to)]

    if pm_ms:
        s_ms = sorted(pm_ms)
        summary.ft_source = "presentmon"
        summary.ft_frames = len(s_ms)
        summary.ft50 = nearest_rank(s_ms, 0.50)
        summary.ft95 = nearest_rank(s_ms, 0.95)
        summary.ft99 = nearest_rank(s_ms, 0.99)
        summary.worst_ms = s_ms[-1]
        summary.over_100_exact = True
        summary.over_100_events = pm_spikes
        summary.over_100_count = len(pm_spikes)
    elif sel_ft1s:
        summary.ft_source = "frame-times-1s"
        summary.ft_frames = sum(r[1] for r in sel_ft1s)
        summary.ft50 = median_or_nan([r[2] for r in sel_ft1s])
        summary.ft95 = median_or_nan([r[3] for r in sel_ft1s])
        summary.ft99 = median_or_nan([r[4] for r in sel_ft1s])
        summary.worst_ms = max_or_nan([r[5] for r in sel_ft1s])
        summary.over_100_exact = True
        summary.over_100_events = [
            SpikeEvent(utc=r[0], ms=r[5], source="frame-times-1s", count=r[7])
            for r in sel_ft1s
            if r[7] > 0
        ]
        summary.over_100_count = sum(r[7] for r in sel_ft1s)
    elif sel_presents:
        summary.ft_source = "larp-presents"
        summary.ft_frames = sum(r[1] for r in sel_presents)
        summary.ft50 = median_or_nan([r[3] for r in sel_presents])
        summary.ft95 = median_or_nan([r[4] for r in sel_presents])
        summary.ft99 = median_or_nan([r[5] for r in sel_presents])
        summary.worst_ms = max_or_nan([r[6] for r in sel_presents])
        summary.over_100_exact = False
        # Each "times between presents" report whose longest > 100 ms records at least 1 frame > 100 ms.
        summary.over_100_events = [
            SpikeEvent(utc=r[0], ms=r[6], source="larp-presents-interval", count=1)
            for r in sel_presents
            if r[6] > 100.0
        ]
        summary.over_100_count = len(summary.over_100_events)

    # Warm check (M26 item 3 & Measurement Rules):
    # "being made" is an instantaneous queue-depth gauge, so report its peak and
    # count of non-zero 5 s lines rather than summing across 5 s snapshots.
    sel_being = [r[10] for r in sel_host if r[10] > 0]
    summary.being_made_peak = max(sel_being) if sel_being else 0
    summary.being_made_lines = len(sel_being)

    # Diagnostics build cumulative made_without delta across [w_from, w_to]:
    blob_before: Optional[int] = None
    blob_in_win: List[int] = []
    seen_blob_in_win = False
    for ts, val in blob_diag_rows:
        if in_window(ts, w_from, w_to):
            blob_in_win.append(val)
            seen_blob_in_win = True
        elif not seen_blob_in_win:
            blob_before = val
    summary.blobs_diag_seen = bool(blob_in_win)
    if blob_in_win:
        base_val = blob_before if blob_before is not None else blob_in_win[0]
        summary.blobs_made_delta = max(0, blob_in_win[-1] - base_val)
    else:
        summary.blobs_made_delta = 0

    # Porto E21 probe (LARP_E21_PROBE=1, PR #15):
    # Quiet 5 s windows emit no lines, so probe presence comes from the full log.
    summary.e21_active = e21_active
    if e21_active:
        sel_makes_ev = [r for r in e21_make_rows if in_window(r[0], w_from, w_to)]
        sel_out_ev = [ts for ts in e21_outside_rows if in_window(ts, w_from, w_to)]
        sel_5s = [r for r in e21_5s_rows if in_window(r[0], w_from, w_to)]
        makes_ev = len(sel_makes_ev)
        outside_ev = len(sel_out_ev)
        trans_ev = sum(r[1] for r in sel_makes_ev) + outside_ev
        makes_5s = sum(r[1] for r in sel_5s)
        trans_5s = sum(r[2] for r in sel_5s)
        outside_5s = sum(r[3] for r in sel_5s)
        summary.e21_makes = max(makes_ev, makes_5s)
        e21_outside = max(outside_ev, outside_5s)
        summary.e21_translations = max(trans_ev, trans_5s)
        summary.e21_probe_count = max(summary.e21_makes + e21_outside, summary.e21_translations)
        summary.warm_blind_spot = "E21 mid-game pipeline/translation probe (LARP_E21_PROBE=1) active in log."
    else:
        summary.e21_makes = 0
        summary.e21_translations = 0
        summary.e21_probe_count = None
        summary.warm_blind_spot = E21_BLIND_SPOT_NOTICE

    counter_parts = ["larp_gpu::host 'being made'"]
    if summary.blobs_diag_seen:
        counter_parts.append("blobs.rs 'made_without' delta")
    if summary.e21_active:
        counter_parts.append("E21 probe (LARP_E21_PROBE=1)")
    summary.warm_counters = " + ".join(counter_parts)

    summary.pipelines_made = max(summary.being_made_peak, summary.blobs_made_delta, summary.e21_makes)
    summary.warm = (
        summary.n_5s > 0
        and summary.pipelines_made == 0
        and (summary.e21_probe_count is None or summary.e21_probe_count == 0)
    )

    # Upscaler & output resolution verification (crates/larp-gpu/src/dlss.rs:128-137,950-959):
    # When LARP_UPSCALER asks for FSR/DLSS/DittoSR but its runtime DLL is missing, larp silently
    # falls back to the title's own TAA2 upscaler and never calls ffxCreateContext on Series X.
    if summary.asked_upscaler in ("FSR", "DLSS", "DittoSR") and summary.n_5s > 0:
        if summary.active_upscaler is None:
            summary.upscaler_valid = False
            why = missing_upscalers.get(summary.asked_upscaler)
            detail = f": {why}" if why else ""
            summary.warnings.append(
                f"upscaler mismatch: requested {summary.asked_upscaler} via LARP_UPSCALER, "
                f"but no FidelityFX context was created (silent fallback to the title's own TAA2 upscaler{detail})"
            )
        elif summary.active_upscaler != summary.asked_upscaler:
            summary.upscaler_valid = False
            summary.warnings.append(
                f"upscaler mismatch: requested {summary.asked_upscaler} via LARP_UPSCALER, "
                f"but FidelityFX context used {summary.active_upscaler} "
                f"(max_render={summary.max_render}, max_upscale={summary.max_upscale})"
            )
    if (
        summary.asked_resolution
        and summary.max_upscale
        and summary.max_upscale.lower() != summary.asked_resolution.lower()
    ):
        summary.upscaler_valid = False
        summary.warnings.append(
            f"upscale resolution mismatch: requested LARP_RESOLUTION={summary.asked_resolution}, "
            f"but FidelityFX context max_upscale={summary.max_upscale} (max_render={summary.max_render})"
        )

    # Reflex (crates/larp-gpu/src/reflex.rs): asked off, the run is valid unless larp turned it on;
    # asked on or boost, only that mode answering counts (not on an AMD card, where it is unavailable).
    if summary.reflex_asked in ("off", "on", "boost"):
        state = summary.reflex_state
        if summary.reflex_asked == "off":
            ok = state in (None, "off", "unavailable", "refused")
        else:
            ok = state == summary.reflex_asked
        if not ok:
            summary.reflex_valid = False
            summary.warnings.append(
                f"reflex mismatch: requested LARP_REFLEX={summary.reflex_asked}, "
                f"but larp's Reflex state was {state or 'not logged (off)'}"
            )

    # Memory & local VRAM: prefer companion <log>.mem.csv, fallback to larp debug memory log lines.
    mem_path = Path(mem_csv_override) if mem_csv_override else p.with_suffix(".mem.csv")
    lv, pg, wg, mem_fell_back = _read_mem_csv(mem_path, w_from, w_to)
    if lv or pg or wg:
        summary.mem_source = f"{mem_path.name} (out-of-window fallback)" if mem_fell_back else str(mem_path.name)
        if mem_fell_back:
            summary.warnings.append(
                f"memory CSV '{mem_path.name}' had no samples inside window {w_from or '?'}-{w_to or '?'} UTC; "
                "fell back to full file (including boot)"
            )
        summary.local_vram_mb_med = median_or_nan(lv)
        summary.local_vram_mb_max = max_or_nan(lv)
        summary.private_gb_med = median_or_nan(pg)
        summary.private_gb_max = max_or_nan(pg)
        summary.ws_gb_med = median_or_nan(wg)
        summary.ws_gb_max = max_or_nan(wg)
    else:
        sel_mlog = [m for m in mem_log_priv if in_window(m[0], w_from, w_to)]
        sel_vlog = [v for v in vram_log_used if in_window(v[0], w_from, w_to)]
        if sel_mlog or sel_vlog:
            summary.mem_source = "larp-log"
            summary.private_gb_med = median_or_nan([m[1] for m in sel_mlog])
            summary.private_gb_max = max_or_nan([m[1] for m in sel_mlog])
            summary.ws_gb_med = median_or_nan([m[2] for m in sel_mlog])
            summary.ws_gb_max = max_or_nan([m[2] for m in sel_mlog])
            summary.local_vram_mb_med = median_or_nan([v[1] for v in sel_vlog])
            summary.local_vram_mb_max = max_or_nan([v[1] for v in sel_vlog])
        else:
            summary.warnings.append(
                f"no memory/VRAM samples in window ({mem_path.name} missing and no diagnostic memory log lines; "
                "release builds cap logging at INFO)"
            )

    return summary


def arm_pool(runs: Sequence[RunSummary]) -> List[RunSummary]:
    """The runs an arm's numbers come from: its valid warm runs, or its valid runs when none is warm."""
    valid_runs = [r for r in runs if run_valid(r)]
    warm_runs = [r for r in valid_runs if r.warm]
    return warm_runs if warm_runs else valid_runs


AB_NOT_COMPARABLE_RC = 3


def ab_condition_problems(off_runs: Sequence[RunSummary], on_runs: Sequence[RunSummary]) -> List[str]:
    """Why the arms are not comparable, empty when they are. The frame limit and the Reflex mode
    asked for must be one declared value across the runs both arms' numbers come from (ADR 0054:
    rows at 30 and at 60 are never compared). Comparing each arm's set of values would miss two arms
    that both mix the same values (30/60 and 30/60). A run an arm leaves out (not warm, or a
    mismatch) is in no number, so it neither trips nor clears the check."""
    off_pool, on_pool = arm_pool(off_runs), arm_pool(on_runs)
    if not off_pool or not on_pool:
        return []  # an arm with no run to count has no numbers to compare (its verdicts read n/a)
    problems: List[str] = []
    for label, attr in (("frame limit", "frame_rate"), ("Reflex", "reflex_asked")):
        off_v = sorted({getattr(r, attr) or "?" for r in off_pool})
        on_v = sorted({getattr(r, attr) or "?" for r in on_pool})
        text = f"{label} off={'/'.join(off_v)} on={'/'.join(on_v)}"
        if "?" in off_v or "?" in on_v:
            problems.append(f"NOT DECLARED: {text}: a run's header does not say its {label}")
        elif len(off_v) > 1 or len(on_v) > 1:
            problems.append(f"MIXED CONDITIONS: {text}: an arm's numbers pool runs under different conditions")
        elif off_v != on_v:
            problems.append(f"ARMS DIFFER: {text}: the arms ran under different conditions")
    return problems


def summarize_arm(runs: Sequence[RunSummary]) -> Dict[str, object]:
    # A run whose upscaler or output size is not the one asked for (upscaler_valid False: larp fell
    # back to the title's own TAA2, or another upscaler or size answered) measured another condition:
    # it is left out of the arm's numbers and of its warm count, like a not-warm run.
    # The same holds for a run whose NVIDIA Reflex is not the one asked for (reflex_valid False).
    valid_runs = [r for r in runs if run_valid(r)]
    warm_runs = [r for r in valid_runs if r.warm]
    pool = arm_pool(runs)
    return {
        "total_runs": len(runs),
        "warm_runs": len(warm_runs),
        "not_warm_runs": len([r for r in runs if not r.warm]),
        "upscaler_mismatch_runs": len([r for r in runs if not r.upscaler_valid]),
        "reflex_mismatch_runs": len([r for r in runs if r.upscaler_valid and not r.reflex_valid]),
        "using_warm_only": bool(warm_runs),
        "fps": median_or_nan([r.fps for r in pool if not math.isnan(r.fps)]),
        "ms_frame": median_or_nan([r.ms_frame for r in pool if not math.isnan(r.ms_frame)]),
        "ft50": median_or_nan([r.ft50 for r in pool if not math.isnan(r.ft50)]),
        "ft95": median_or_nan([r.ft95 for r in pool if not math.isnan(r.ft95)]),
        "ft99": median_or_nan([r.ft99 for r in pool if not math.isnan(r.ft99)]),
        "worst_ms": max_or_nan([r.worst_ms for r in pool if not math.isnan(r.worst_ms)]),
        "over_100_total": sum(r.over_100_count for r in pool),
        "local_vram_mb": median_or_nan([r.local_vram_mb_med for r in pool if not math.isnan(r.local_vram_mb_med)]),
        "local_vram_mb_max": max_or_nan([r.local_vram_mb_max for r in pool if not math.isnan(r.local_vram_mb_max)]),
        "private_gb": median_or_nan([r.private_gb_med for r in pool if not math.isnan(r.private_gb_med)]),
        "private_gb_max": max_or_nan([r.private_gb_max for r in pool if not math.isnan(r.private_gb_max)]),
        "ws_gb": median_or_nan([r.ws_gb_med for r in pool if not math.isnan(r.ws_gb_med)]),
        "ws_gb_max": max_or_nan([r.ws_gb_max for r in pool if not math.isnan(r.ws_gb_max)]),
    }


def pct_delta(base: float, test: float) -> float:
    if math.isnan(base) or math.isnan(test) or base == 0.0:
        return float("nan")
    return 100.0 * (test - base) / base


def format_run_table(runs: Sequence[RunSummary], markdown: bool = False) -> str:
    lines: List[str] = []
    if markdown:
        lines.append(
            "| Log | Window (UTC) | Warm | Pipes | fps | ft50 (ms) | ft95 (ms) | ft99 (ms) | Worst (ms) | >100 ms | Local VRAM (MiB) | Private (GiB) | WS (GiB) | Sheet |"
        )
        lines.append(
            "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|"
        )
        for r in runs:
            win = f"{r.window_from or '?'}-{r.window_to or '?'}"
            warm_s = (
                ("warm" if r.warm else "not-warm")
                if run_valid(r)
                else ("upscaler-mismatch" if not r.upscaler_valid else "reflex-mismatch")
            )
            over_s = f"{r.over_100_count}" if r.over_100_exact else f"{r.over_100_count} intv"
            sheet_s = Path(r.sheet_path).name if r.sheet_path and r.sheet_path != "none" else "-"
            lines.append(
                f"| `{r.name}` | `{win}` | {warm_s} | {r.pipelines_made} | "
                f"{fmt_num(r.fps)} | {fmt_num(r.ft50)} | {fmt_num(r.ft95)} | {fmt_num(r.ft99)} | "
                f"{fmt_num(r.worst_ms)} | {over_s} | {fmt_num(r.local_vram_mb_med, 0)} | "
                f"{fmt_num(r.private_gb_med, 2)} | {fmt_num(r.ws_gb_med, 2)} | `{sheet_s}` |"
            )
    else:
        hdr = "%-12s %-17s %-8s %5s %6s %6s %6s %6s %7s %8s %8s %7s %7s" % (
            "log", "window", "warm", "pipes", "fps", "ft50", "ft95", "ft99", "worst", ">100ms", "vramMB", "privGB", "wsGB"
        )
        lines.append(hdr)
        lines.append("-" * len(hdr))
        for r in runs:
            win = f"{r.window_from or '?'}-{r.window_to or '?'}"
            warm_s = ("warm" if r.warm else "not-warm") if run_valid(r) else "mismatch"
            over_s = f"{r.over_100_count}" if r.over_100_exact else f"{r.over_100_count}i"
            lines.append(
                "%-12s %-17s %-8s %5d %6s %6s %6s %6s %7s %8s %8s %7s %7s"
                % (
                    r.name[:12], win, warm_s, r.pipelines_made,
                    fmt_num(r.fps), fmt_num(r.ft50), fmt_num(r.ft95), fmt_num(r.ft99),
                    fmt_num(r.worst_ms), over_s, fmt_num(r.local_vram_mb_med, 0),
                    fmt_num(r.private_gb_med, 2), fmt_num(r.ws_gb_med, 2),
                )
            )
    return "\n".join(lines)


def format_conditions_line(runs: Sequence[RunSummary]) -> Optional[str]:
    """The frame limit and NVIDIA Reflex each run asked for, and Reflex as larp gave it."""
    def one(r: RunSummary) -> str:
        state = r.reflex_state or "no Reflex line"
        tag = "" if r.reflex_valid else " [MISMATCH]"
        rate = r.frame_rate or "not in the header"
        asked = r.reflex_asked or "not in the header"
        return f"frame limit {rate}, Reflex {asked} (larp: {state}){tag}"

    # Logs from before the harness declared them say nothing: no line. Once one run declares them,
    # every run is listed, so a run that does not is seen rather than counted under the others.
    if not any(r.frame_rate or r.reflex_asked for r in runs):
        return None
    seen = list(runs)
    kinds = sorted({one(r) for r in seen})
    if len(kinds) == 1:
        return f"Run conditions: {kinds[0]} ({len(seen)} run{'s' if len(seen) != 1 else ''})"
    return "Run conditions: " + "; ".join(f"{r.name}={one(r)}" for r in seen)


def format_upscaler_line(runs: Sequence[RunSummary]) -> Optional[str]:
    parts: List[str] = []
    for r in runs:
        if r.active_upscaler:
            tag = "" if r.upscaler_valid else " [MISMATCH]"
            parts.append(f"{r.name}={r.active_upscaler}({r.max_render}->{r.max_upscale}){tag}")
        elif r.asked_upscaler == "OWN":
            parts.append(f"{r.name}=OWN(title TAA2)")
        elif r.asked_upscaler:
            tag = "" if r.upscaler_valid else " [MISMATCH]"
            parts.append(f"{r.name}=NONE(asked {r.asked_upscaler}){tag}")
    return f"Upscaler context: {', '.join(parts)}" if parts else None


def format_spikes(runs: Sequence[RunSummary]) -> List[str]:
    out: List[str] = []
    for r in runs:
        if not r.over_100_events:
            out.append(f"- `{r.name}`: 0 frames/intervals > 100 ms")
            continue
        kind = "exact frames" if r.over_100_exact else "present-interval reports with longest > 100 ms"
        shown = ", ".join(
            f"{ev.utc} ({ev.ms:.1f} ms" + (f", x{ev.count}" if ev.count > 1 else "") + ")"
            for ev in r.over_100_events[:15]
        )
        extra = f" (+{len(r.over_100_events) - 15} more)" if len(r.over_100_events) > 15 else ""
        out.append(f"- `{r.name}` ({r.over_100_count} {kind}): {shown}{extra}")
    return out


def format_ab_report(
    off_runs: Sequence[RunSummary],
    on_runs: Sequence[RunSummary],
    markdown: bool = False,
) -> str:
    off_s = summarize_arm(off_runs)
    on_s = summarize_arm(on_runs)

    fps_d = pct_delta(float(off_s["fps"]), float(on_s["fps"]))
    ft50_d = pct_delta(float(off_s["ft50"]), float(on_s["ft50"]))
    ft95_d = pct_delta(float(off_s["ft95"]), float(on_s["ft95"]))
    ft99_d = pct_delta(float(off_s["ft99"]), float(on_s["ft99"]))
    vram_d = pct_delta(float(off_s["local_vram_mb"]), float(on_s["local_vram_mb"]))
    priv_d = pct_delta(float(off_s["private_gb"]), float(on_s["private_gb"]))
    ws_d = pct_delta(float(off_s["ws_gb"]), float(on_s["ws_gb"]))

    problems = ab_condition_problems(off_runs, on_runs)
    comparable = not problems

    def _delta(delta: float) -> str:
        return f"{fmt_num(delta, 1)}%" if comparable else "-"

    def _verdict(delta: float, higher_is_better: bool = True) -> str:
        if not comparable:
            return "not comparable"
        if math.isnan(delta):
            return "n/a"
        if abs(delta) < NOISE_THRESHOLD_PCT:
            return f"noise (< {NOISE_THRESHOLD_PCT:.0f}%)"
        improved = (delta > 0) if higher_is_better else (delta < 0)
        return "gain" if improved else "regression"

    vram_verdict = (
        "not comparable"
        if problems
        else "n/a"
        if math.isnan(vram_d)
        else ("within +-5% budget" if abs(vram_d) <= VRAM_BUDGET_PCT else "EXCEEDS +-5% budget")
    )

    # The runs behind both arms' numbers must share one declared frame limit and one declared Reflex
    # mode (ADR 0054: rows at 30 and at 60 are never compared). A problem is said first, and every
    # delta and verdict below is withheld, since each number then mixes or compares two conditions.
    lines: List[str] = []
    bold = "**" if markdown else ""
    for problem in problems:
        lines.append(f"{bold}{problem}: no delta or verdict is given{bold}")
    if problems:
        lines.append("")
    if markdown:
        lines.append("### Arm summary (warm runs only when available; upscaler- and Reflex-mismatch runs left out)")
        lines.append("")
        lines.append("| Metric | Control (`off`) | Test (`on`) | Delta | Assessment |")
        lines.append("|---|---:|---:|---:|---|")
        lines.append(
            f"| Warm runs / total | {off_s['warm_runs']}/{off_s['total_runs']} | {on_s['warm_runs']}/{on_s['total_runs']} | - | "
            + (
                "not comparable (conditions differ)"
                if not comparable
                else ("ok (>= 3 warm/arm)" if off_s["warm_runs"] >= 3 and on_s["warm_runs"] >= 3 else "INCOMPLETE (< 3 warm/arm)")
            )
            + " |"
        )
        if off_s["upscaler_mismatch_runs"] or on_s["upscaler_mismatch_runs"]:
            lines.append(
                f"| Upscaler-mismatch runs (left out) | {off_s['upscaler_mismatch_runs']} | {on_s['upscaler_mismatch_runs']} | - | "
                "not the asked upscaler or output size: see the warnings |"
            )
        if off_s["reflex_mismatch_runs"] or on_s["reflex_mismatch_runs"]:
            lines.append(
                f"| Reflex-mismatch runs (left out) | {off_s['reflex_mismatch_runs']} | {on_s['reflex_mismatch_runs']} | - | "
                "not the asked NVIDIA Reflex mode: see the warnings |"
            )
        lines.append(
            f"| fps (median) | {fmt_num(off_s['fps'])} | {fmt_num(on_s['fps'])} | {_delta(fps_d)} | {_verdict(fps_d, True)} |"
        )
        lines.append(
            f"| ft50 (ms) | {fmt_num(off_s['ft50'])} | {fmt_num(on_s['ft50'])} | {_delta(ft50_d)} | {_verdict(ft50_d, False)} |"
        )
        lines.append(
            f"| ft95 (ms) | {fmt_num(off_s['ft95'])} | {fmt_num(on_s['ft95'])} | {_delta(ft95_d)} | {_verdict(ft95_d, False)} |"
        )
        lines.append(
            f"| ft99 (ms) | {fmt_num(off_s['ft99'])} | {fmt_num(on_s['ft99'])} | {_delta(ft99_d)} | {_verdict(ft99_d, False)} |"
        )
        lines.append(
            f"| Worst frame (ms) | {fmt_num(off_s['worst_ms'])} | {fmt_num(on_s['worst_ms'])} | - | - |"
        )
        lines.append(
            f"| Frames/intervals > 100 ms | {off_s['over_100_total']} | {on_s['over_100_total']} | - | see timestamps below |"
        )
        lines.append(
            f"| Local VRAM median (MiB) | {fmt_num(off_s['local_vram_mb'], 0)} | {fmt_num(on_s['local_vram_mb'], 0)} | {_delta(vram_d)} | {vram_verdict} |"
        )
        lines.append(
            f"| Private commit median (GiB) | {fmt_num(off_s['private_gb'], 2)} | {fmt_num(on_s['private_gb'], 2)} | {_delta(priv_d)} | {_verdict(priv_d, False)} |"
        )
        lines.append(
            f"| Working set median (GiB) | {fmt_num(off_s['ws_gb'], 2)} | {fmt_num(on_s['ws_gb'], 2)} | {_delta(ws_d)} | {_verdict(ws_d, False)} |"
        )
        lines.append("")
        lines.append("#### Control (`off`) runs")
        lines.append(format_run_table(off_runs, markdown=True))
        lines.append("")
        lines.append("#### Test (`on`) runs")
        lines.append(format_run_table(on_runs, markdown=True))
    else:
        lines.append("=== A/B COMPARISON (Control 'off' vs Test 'on') ===")
        lines.append(
            f"Warm runs  : off={off_s['warm_runs']}/{off_s['total_runs']}  on={on_s['warm_runs']}/{on_s['total_runs']}"
            + (
                f"  (upscaler-mismatch, left out: off={off_s['upscaler_mismatch_runs']} on={on_s['upscaler_mismatch_runs']})"
                if off_s["upscaler_mismatch_runs"] or on_s["upscaler_mismatch_runs"]
                else ""
            )
            + (
                f"  (reflex-mismatch, left out: off={off_s['reflex_mismatch_runs']} on={on_s['reflex_mismatch_runs']})"
                if off_s["reflex_mismatch_runs"] or on_s["reflex_mismatch_runs"]
                else ""
            )
        )
        lines.append(
            f"fps        : off={fmt_num(off_s['fps'])}  on={fmt_num(on_s['fps'])}  delta={_delta(fps_d)} ({_verdict(fps_d, True)})"
        )
        lines.append(
            f"ft50/95/99 : off={fmt_num(off_s['ft50'])}/{fmt_num(off_s['ft95'])}/{fmt_num(off_s['ft99'])} ms  "
            f"on={fmt_num(on_s['ft50'])}/{fmt_num(on_s['ft95'])}/{fmt_num(on_s['ft99'])} ms"
        )
        lines.append(
            f"Local VRAM : off={fmt_num(off_s['local_vram_mb'], 0)} MiB  on={fmt_num(on_s['local_vram_mb'], 0)} MiB  delta={_delta(vram_d)} ({vram_verdict})"
        )
        lines.append(
            f"Private/WS : off={fmt_num(off_s['private_gb'], 2)}/{fmt_num(off_s['ws_gb'], 2)} GiB  "
            f"on={fmt_num(on_s['private_gb'], 2)}/{fmt_num(on_s['ws_gb'], 2)} GiB"
        )
        lines.append("")
        lines.append("Control (off):")
        lines.append(format_run_table(off_runs, markdown=False))
        lines.append("")
        lines.append("Test (on):")
        lines.append(format_run_table(on_runs, markdown=False))

    all_runs = list(off_runs) + list(on_runs)
    warn_lines = [f"- `{r.name}`: {w}" for r in all_runs for w in r.warnings]
    if warn_lines:
        lines.append("")
        lines.append("#### Warnings")
        lines.extend(warn_lines)
    lines.append("")
    lines.append("#### Frames / intervals > 100 ms (UTC)")
    lines.extend(format_spikes(all_runs))
    lines.append("")
    conditions_line = format_conditions_line(all_runs)
    if conditions_line:
        lines.append(conditions_line)
    upscaler_line = format_upscaler_line(all_runs)
    if upscaler_line:
        lines.append(upscaler_line)
    counters = all_runs[0].warm_counters if all_runs else "larp_gpu::host 'being made'"
    blind = all_runs[0].warm_blind_spot if all_runs else E21_BLIND_SPOT_NOTICE
    lines.append(f"Warm check counter: {counters}")
    lines.append(f"Warm check blind spot: {blind}")
    return "\n".join(lines)


def _parse_args(argv: Sequence[str]) -> Dict[str, object]:
    opts: Dict[str, object] = {
        "ab": False,
        "markdown": False,
        "as_json": False,
        "t_from": None,
        "t_to": None,
        "min_draws": 300,
        "logs": [],
        "off": [],
        "on": [],
        "sheets": {},
    }
    mode = "logs"
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--ab":
            opts["ab"] = True
            i += 1
        elif a == "--markdown":
            opts["markdown"] = True
            i += 1
        elif a == "--json":
            opts["as_json"] = True
            i += 1
        elif a == "--from":
            val = argv[i + 1] if i + 1 < len(argv) else None
            opts["t_from"] = parse_clock(val, "--from")
            i += 2
        elif a == "--to":
            val = argv[i + 1] if i + 1 < len(argv) else None
            opts["t_to"] = parse_clock(val, "--to")
            i += 2
        elif a == "--min-draws":
            if i + 1 >= len(argv):
                raise ValueError("--min-draws requires an integer")
            opts["min_draws"] = int(argv[i + 1])
            i += 2
        elif a == "--sheet":
            if i + 1 >= len(argv) or "=" not in argv[i + 1]:
                raise ValueError("--sheet expects <log_stem>=<sheet_path>")
            k, v = argv[i + 1].split("=", 1)
            opts["sheets"][k] = v  # type: ignore[index]
            i += 2
        elif a == "--off":
            mode = "off"
            i += 1
        elif a == "--on":
            mode = "on"
            i += 1
        else:
            opts[mode].append(a)  # type: ignore[union-attr]
            i += 1
    return opts


def main(argv: Optional[Sequence[str]] = None) -> int:
    try:
        opts = _parse_args(sys.argv[1:] if argv is None else argv)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    sheets: Dict[str, str] = opts["sheets"]  # type: ignore[assignment]
    t_from: Optional[str] = opts["t_from"]  # type: ignore[assignment]
    t_to: Optional[str] = opts["t_to"]  # type: ignore[assignment]
    min_draws: int = opts["min_draws"]  # type: ignore[assignment]

    def _run_spec(spec: str) -> RunSummary:
        path, sf, st_ = split_log_spec(spec)
        stem = Path(path).stem
        return analyze_log(
            path,
            t_from=sf if sf is not None else t_from,
            t_to=st_ if st_ is not None else t_to,
            min_draws=min_draws,
            sheet_path=sheets.get(stem, ""),
        )

    if opts["ab"]:
        off_specs: List[str] = opts["off"]  # type: ignore[assignment]
        on_specs: List[str] = opts["on"]  # type: ignore[assignment]
        if not off_specs or not on_specs:
            print("error: --ab requires at least one --off log and one --on log", file=sys.stderr)
            return 2
        off_runs = [_run_spec(s) for s in off_specs]
        on_runs = [_run_spec(s) for s in on_specs]
        problems = ab_condition_problems(off_runs, on_runs)
        if opts["as_json"]:
            payload = {
                "comparable": not problems,
                "condition_problems": problems,
                "off": summarize_arm(off_runs),
                "on": summarize_arm(on_runs),
                "off_runs": [r.__dict__ for r in off_runs],
                "on_runs": [r.__dict__ for r in on_runs],
            }
            print(json.dumps(payload, indent=2, default=lambda o: o.__dict__))
        else:
            print(format_ab_report(off_runs, on_runs, markdown=bool(opts["markdown"])))
        return AB_NOT_COMPARABLE_RC if problems else 0

    log_specs: List[str] = opts["logs"] or opts["off"]  # type: ignore[assignment]
    if not log_specs:
        print("usage: summarize_run.py <log> [<log> ...] [--from HH:MM:SS] [--to HH:MM:SS] [--markdown]", file=sys.stderr)
        return 2

    runs = [_run_spec(s) for s in log_specs]
    if opts["as_json"]:
        print(json.dumps([r.__dict__ for r in runs], indent=2, default=lambda o: o.__dict__))
        return 0

    print(format_run_table(runs, markdown=bool(opts["markdown"])))
    if len(runs) > 1:
        arm = summarize_arm(runs)
        print("")
        print(
            f"Arm median ({arm['warm_runs']}/{arm['total_runs']} warm): "
            f"fps={fmt_num(arm['fps'])}  ft50/95/99={fmt_num(arm['ft50'])}/{fmt_num(arm['ft95'])}/{fmt_num(arm['ft99'])} ms  "
            f"worst={fmt_num(arm['worst_ms'])} ms  >100ms={arm['over_100_total']}  "
            f"local_vram={fmt_num(arm['local_vram_mb'], 0)} MiB  private={fmt_num(arm['private_gb'], 2)} GiB  ws={fmt_num(arm['ws_gb'], 2)} GiB"
        )
    warn_lines = [f"- `{r.name}`: {w}" for r in runs for w in r.warnings]
    if warn_lines:
        print("")
        print("Warnings:")
        for line in warn_lines:
            print(line)
    print("")
    print("Frames / intervals > 100 ms (UTC):")
    for line in format_spikes(runs):
        print(line)
    print("")
    conditions_line = format_conditions_line(runs)
    if conditions_line:
        print(conditions_line)
    upscaler_line = format_upscaler_line(runs)
    if upscaler_line:
        print(upscaler_line)
    print(f"Warm check counter: {runs[0].warm_counters}")
    print(f"Warm check blind spot: {runs[0].warm_blind_spot}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
