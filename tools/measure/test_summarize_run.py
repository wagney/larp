"""Offline unit tests for tools/measure/summarize_run.py (Porto task M26, GPL-3.0-or-later)."""

from __future__ import annotations

import io
import json
import math
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import summarize_run as sr


def _host_line(ts: str, fps: float, draws: int = 4200, being_made: int = 0) -> str:
    ms = 1000.0 / fps
    return (
        f"2026-12-06T{ts}.123456Z  INFO larp_gpu::host: {fps:.1f} fps, {ms:.1f} ms/frame "
        f"(18.0 ms preparing: copies 1.2 ms 10.0 MB; 20.0 ms on the GPU; 0.3 ms copying back 0.4 MB), "
        f"{draws} draws/frame; dropped per frame: 0 without a host pipeline ({being_made} being made), 0 indirect executions"
    )


def _presents_line(ts: str, frames: int, med: float, p95: float, p99: float, longest: float) -> str:
    return (
        f"2026-12-06T{ts}.500000Z  INFO larp_gpu::host: times between presents over {frames} frames: "
        f"shortest 31.0 ms, median {med:.1f}, 95th percentile {p95:.1f}, 99th {p99:.1f}, longest {longest:.1f}; "
        f"change from one to the next: median 2.0 ms, 95th percentile 7.5, largest 30.0"
    )


class TestSummarizeRun(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="m26-summarize-test-")
        self.tmp = Path(self._td.name)

    def tearDown(self) -> None:
        self._td.cleanup()

    def _write_run(
        self,
        name: str,
        fps: float,
        being_made: int = 0,
        blobs_before: int | None = None,
        blobs_in_win: int | None = None,
        longest_ms: float = 72.0,
        vram_mb: float = 6100.0,
        priv_gb: float = 12.4,
        ws_gb: float = 10.8,
        extra_lines: list[str] | None = None,
        env_lines: list[str] | None = None,
        write_mem_csv: bool = True,
        mem_ts: tuple[str, str] = ("10:01:02", "10:01:08"),
        write_pm_csv: bool = False,
        conditions: bool = True,
    ) -> Path:
        log = self.tmp / f"{name}.txt"
        lines = [
            "=== RUN HEADER ===",
            "Console   : series-x",
            f"Note      : test {name}",
            "--- Active LARP_* env ---",
            "LARP_FRAME_GENERATION=off",
        ]
        if env_lines:
            lines.extend(env_lines)
        if conditions:  # the harness always declares both (control.cmd); a test that sets one keeps its value
            given = {line.split("=", 1)[0] for line in env_lines or []}
            lines.extend(f"{k}={v}" for k, v in (("LARP_FRAME_RATE", "60"), ("LARP_REFLEX", "off")) if k not in given)
        lines.extend(
            [
                "==================",
                # Load line outside measurement window with pipelines being made: must NOT poison window warm check
                _host_line("10:00:05", 10.0, draws=20, being_made=5),
            ]
        )
        if blobs_before is not None:
            lines.append(
                f'2026-12-06T10:00:30.000000Z DEBUG larp_gpu::pipeline::blobs: pipeline blobs since the start: '
                f'at="the diagnostics report" loaded_with_blob=100 made_without={blobs_before}'
            )
        lines.extend(
            [
                _host_line("10:01:00", fps - 0.5, draws=4200, being_made=0),
                _host_line("10:01:05", fps, draws=4250, being_made=being_made),
                _host_line("10:01:10", fps + 0.5, draws=4300, being_made=0),
                _presents_line("10:01:05", 120, 1000.0 / fps, (1000.0 / fps) * 1.2, (1000.0 / fps) * 1.4, longest_ms),
                _presents_line("10:01:10", 120, 1000.0 / fps, (1000.0 / fps) * 1.2, (1000.0 / fps) * 1.4, 65.0),
            ]
        )
        if blobs_in_win is not None:
            lines.append(
                f'2026-12-06T10:01:07.000000Z DEBUG larp_gpu::pipeline::blobs: pipeline blobs since the start: '
                f'at="the diagnostics report" loaded_with_blob=100 made_without={blobs_in_win}'
            )
        if extra_lines:
            lines.extend(extra_lines)
        log.write_text("\n".join(lines) + "\n", encoding="utf-8")

        if write_mem_csv:
            mem = log.with_suffix(".mem.csv")
            mem.write_text(
                "utc,t_s,pid,private_gb,ws_gb,local_vram_mb,nonlocal_vram_mb,sys_commit_gb,sys_avail_mb\n"
                f"2026-12-06T{mem_ts[0]}.000Z,62.0,1234,{priv_gb:.3f},{ws_gb:.3f},{vram_mb:.1f},120.0,18.0,14000\n"
                f"2026-12-06T{mem_ts[1]}.000Z,68.0,1234,{priv_gb + 0.2:.3f},{ws_gb + 0.1:.3f},{vram_mb + 40.0:.1f},125.0,18.2,13900\n",
                encoding="utf-8",
            )

        if write_pm_csv:
            pm = log.with_suffix(".presentmon.csv")
            pm.write_text(
                "CPUStartTime,MsBetweenPresents,MsUntilDisplayed\n"
                "10:01:01.100,40.0,10.0\n"
                "10:01:03.200,42.0,10.0\n"
                "10:01:05.300,115.5,12.0\n"
                "10:01:07.400,41.0,10.0\n"
                "10:01:09.500,132.2,15.0\n",
                encoding="utf-8",
            )
        return log

    def test_parses_larp_host_presents_memory_and_warm_with_e21_notice(self) -> None:
        log = self._write_run("log01", fps=25.0, longest_ms=118.4, vram_mb=6200.0, priv_gb=12.0, ws_gb=10.5)
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertTrue(r.warm)
        self.assertEqual(r.pipelines_made, 0)
        self.assertIsNone(r.e21_probe_count)
        self.assertIn("E21", r.warm_blind_spot)
        self.assertAlmostEqual(r.fps, 25.0, places=1)
        self.assertEqual(r.ft_source, "larp-presents")
        self.assertAlmostEqual(r.ft50, 40.0, places=1)
        self.assertAlmostEqual(r.worst_ms, 118.4, places=1)
        self.assertEqual(r.over_100_count, 1)
        self.assertEqual(r.over_100_events[0].utc, "10:01:05.500000")
        self.assertAlmostEqual(r.local_vram_mb_med, 6220.0, places=1)
        self.assertAlmostEqual(r.private_gb_med, 12.1, places=2)
        self.assertAlmostEqual(r.ws_gb_med, 10.55, places=2)

    def test_not_warm_when_being_made_or_diag_made_without_increases(self) -> None:
        log1 = self._write_run("cold1", fps=24.0, being_made=2)
        r1 = sr.analyze_log(str(log1), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r1.warm)
        self.assertEqual(r1.pipelines_made, 2)
        self.assertEqual(r1.warm_counters, "larp_gpu::host 'being made'")

        # Diagnostics build: cumulative made_without jumps from 12 before window to 15 inside window -> delta 3
        log2 = self._write_run("cold2", fps=24.0, being_made=0, blobs_before=12, blobs_in_win=15)
        r2 = sr.analyze_log(str(log2), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r2.warm)
        self.assertTrue(r2.blobs_diag_seen)
        self.assertEqual(r2.blobs_made_delta, 3)
        self.assertEqual(r2.pipelines_made, 3)
        self.assertIn("made_without", r2.warm_counters)

        # Diagnostics build: cumulative made_without flat (12 -> 12) -> delta 0 -> warm
        log3 = self._write_run("warm_diag", fps=24.0, being_made=0, blobs_before=12, blobs_in_win=12)
        r3 = sr.analyze_log(str(log3), t_from="10:01:00", t_to="10:01:15")
        self.assertTrue(r3.warm)
        self.assertTrue(r3.blobs_diag_seen)
        self.assertEqual(r3.blobs_made_delta, 0)
        self.assertEqual(r3.pipelines_made, 0)

    def test_being_made_tracks_peak_gauge_not_sum(self) -> None:
        log = self.tmp / "gauge.txt"
        log.write_text(
            "\n".join(
                [
                    "=== RUN HEADER ===",
                    "Console   : series-x",
                    "==================",
                    _host_line("10:01:00", 24.0, draws=4200, being_made=500),
                    _host_line("10:01:05", 24.0, draws=4200, being_made=300),
                    _host_line("10:01:10", 24.0, draws=4200, being_made=100),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r.warm)
        self.assertEqual(r.being_made_peak, 500)
        self.assertEqual(r.being_made_lines, 3)
        self.assertEqual(r.pipelines_made, 500)

    def test_warns_explicitly_when_no_lines_meet_min_draws(self) -> None:
        log = self.tmp / "menu_only.txt"
        log.write_text(
            "\n".join(
                [
                    "=== RUN HEADER ===",
                    "Console   : series-x",
                    "==================",
                    _host_line("10:01:00", 30.0, draws=13, being_made=0),
                    _host_line("10:01:05", 30.0, draws=13, being_made=0),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        r = sr.analyze_log(str(log), min_draws=300)
        self.assertEqual(r.n_5s, 0)
        self.assertFalse(r.warm)
        self.assertTrue(any("min_draws=300" in w and "max draws=13" in w for w in r.warnings), r.warnings)

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--markdown", str(log)])
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("Warnings:", out)
        self.assertIn("min_draws=300", out)

    def test_e21_probe_pr15_silent_zero_make_and_outside_translation(self) -> None:
        # Active probe banner + boot summary + silent window -> warm with e21_probe_count=0
        log_ok = self._write_run(
            "e21_zero",
            fps=25.0,
            extra_lines=[
                "2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play",
                "2026-12-06T10:00:40.000000Z  INFO porto_e21probe: e21: the boot, until the title got its input: makes: drawing threads 0 in 0.0 ms (longest 0.0), workers 50 in 120.0 ms (longest 5.0), other 0 in 0.0 ms (longest 0.0); drawing threads' waits 0 in 0.0 ms (longest 0.0); translations 10 in 8.0 ms (longest 1.0) (cache 10 found, 0 missed, 0 written), 0 in 0.0 ms (longest 0.0) of them outside a make; driver: with a blob 50 in 90.0 ms (longest 3.0), compiled 0 in 0.0 ms (longest 0.0); blob reads 50 in 2.0 ms (longest 0.1); new blobs 0 in 0.0 ms (longest 0.0)",
            ],
        )
        r_ok = sr.analyze_log(str(log_ok), t_from="10:01:00", t_to="10:01:15")
        self.assertTrue(r_ok.warm)
        self.assertTrue(r_ok.e21_active)
        self.assertEqual(r_ok.e21_probe_count, 0)
        self.assertIn("E21 probe (LARP_E21_PROBE=1)", r_ok.warm_counters)
        self.assertIn("active in log", r_ok.warm_blind_spot)

        # Per-make line + matching real 5 s line (lib.rs:260-264): must NOT double-count, must mark not-warm
        log_make = self._write_run(
            "e21_make",
            fps=25.0,
            extra_lines=[
                "2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play",
                '2026-12-06T10:01:04.000000Z  INFO porto_e21probe: e21: a pipeline made in play kind="graphics" who="drawing" translations=2 cache_found=0 cache_missed=2',
                "2026-12-06T10:01:05.000000Z  INFO porto_e21probe: e21: the last 5 s: makes: drawing threads 1 in 42.0 ms (longest 42.0), workers 0 in 0.0 ms (longest 0.0), other 0 in 0.0 ms (longest 0.0); drawing threads' waits 1 in 42.0 ms (longest 42.0); translations 2 in 15.0 ms (longest 8.0) (cache 0 found, 2 missed, 2 written), 0 of them outside a make; driver: with a blob 0 in 0.0 ms (longest 0.0), compiled 1 in 27.0 ms (longest 27.0); blob reads 1 in 0.1 ms (longest 0.1); new blobs 1; draws skipped for a pipeline being made (async world pipelines) 0 (draws skipped since the hold: 0)",
            ],
        )
        r_make = sr.analyze_log(str(log_make), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r_make.warm)
        self.assertEqual(r_make.e21_makes, 1)
        self.assertEqual(r_make.e21_translations, 2)
        self.assertEqual(r_make.pipelines_made, 1)

        # Real 5 s summary line alone (no per-make lines): verifies R_E21_5S matches lib.rs:260-264 directly
        log_5s_only = self._write_run(
            "e21_5s_only",
            fps=25.0,
            extra_lines=[
                "2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play",
                "2026-12-06T10:01:05.000000Z  INFO porto_e21probe: e21: the last 5 s: makes: drawing threads 2 in 37.7 ms (longest 24.1), workers 1 in 12.0 ms (longest 12.0), other 0 in 0.0 ms (longest 0.0); drawing threads' waits 2 in 37.8 ms (longest 24.2); translations 3 in 15.0 ms (longest 8.0) (cache 1 found, 2 missed, 2 written), 1 of them outside a make; driver: with a blob 3 in 18.6 ms (longest 14.7), compiled 0 in 0.0 ms (longest 0.0); blob reads 3 in 18.7 ms (longest 9.4); new blobs 0; draws skipped for a pipeline being made (async world pipelines) 0 (draws skipped since the hold: 0)",
            ],
        )
        r_5s = sr.analyze_log(str(log_5s_only), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r_5s.warm)
        self.assertEqual(r_5s.e21_makes, 3)
        self.assertEqual(r_5s.e21_translations, 3)
        self.assertEqual(r_5s.e21_probe_count, 4)
        self.assertEqual(r_5s.pipelines_made, 3)

        # Loose translation outside a make inside the window -> not-warm
        log_out = self._write_run(
            "e21_outside",
            fps=25.0,
            extra_lines=[
                "2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play",
                "2026-12-06T10:01:06.000000Z  INFO porto_e21probe: ms=3.5 cache_found=0 cache_missed=1 cache_written=1 e21: a translation outside a pipeline make",
            ],
        )
        r_out = sr.analyze_log(str(log_out), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r_out.warm)
        self.assertEqual(r_out.e21_makes, 0)
        self.assertEqual(r_out.e21_translations, 1)
        self.assertEqual(r_out.e21_probe_count, 1)

    def test_mem_csv_out_of_window_fallback_emits_explicit_warning(self) -> None:
        log = self._write_run(
            "mem_boot_only",
            fps=25.0,
            mem_ts=("09:58:02", "09:58:08"),
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertIn("out-of-window fallback", r.mem_source)
        self.assertTrue(any("fell back to full file (including boot)" in w for w in r.warnings), r.warnings)
        self.assertFalse(math.isnan(r.local_vram_mb_med))

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--markdown", f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("Warnings:", out)
        self.assertIn("fell back to full file (including boot)", out)

    def test_presentmon_exact_over_100ms_and_fallback_log_memory(self) -> None:
        log = self._write_run(
            "pm_run",
            fps=24.0,
            write_mem_csv=False,
            write_pm_csv=True,
            extra_lines=[
                # Real log level is DEBUG (copystat.rs:738 #[cfg(feature = "diagnostics")] and host.rs:14371)
                "2026-12-06T10:01:04.000000Z DEBUG larp_gpu::copystat: memory: 12288 MB private (10240 MB of it in memory; working set)",
                "2026-12-06T10:01:06.000000Z DEBUG larp_gpu::host: video memory as the system counts it, adapter 0: the card's own: budget 15000 MB, in use 6400 MB, reserved 0 MB",
            ],
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r.ft_source, "presentmon")
        self.assertTrue(r.over_100_exact)
        self.assertEqual(r.over_100_count, 2)
        self.assertEqual([ev.utc for ev in r.over_100_events], ["10:01:05.300", "10:01:09.500"])
        self.assertEqual(r.mem_source, "larp-log")
        self.assertAlmostEqual(r.private_gb_med, 12.0, places=2)
        self.assertAlmostEqual(r.ws_gb_med, 10.0, places=2)
        self.assertAlmostEqual(r.local_vram_mb_med, 6400.0, places=1)

    def test_presentmon_qpc_capture_uses_annotated_utc_for_the_window(self) -> None:
        # The real capture uses --qpc_time: CPUStartQPC replaces CPUStartTime, while
        # TimeInSeconds is relative and carries no wall clock. auto-run annotates
        # CPUStartDateTime from its paired UTC/QPC measurement endpoints; the numeric
        # TimeInSeconds must not hide that clock, and settle frames outside the window
        # must not enter the exact frame-time distribution.
        log = self._write_run("pm_qpc", fps=24.0, write_pm_csv=False)
        pm = log.with_suffix(".presentmon.csv")
        pm.write_text(
            "TimeInSeconds,CPUStartQPC,CPUStartDateTime,MsBetweenPresents\n"
            "0.100,900000,2026-12-06T10:00:55.0000000Z,130.0\n"
            "5.100,1000000,2026-12-06T10:01:05.0000000Z,42.0\n"
            "9.100,1150000,2026-12-06T10:01:16.0000000Z,135.0\n",
            encoding="utf-8",
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r.ft_source, "presentmon")
        self.assertEqual(r.ft_frames, 1)
        self.assertAlmostEqual(r.ft50, 42.0, places=1)
        self.assertEqual(r.over_100_count, 0)

    def test_presentmon_in_measurement_cuts_to_the_exact_endpoints(self) -> None:
        # The clock columns truncate to whole seconds, so a clock compare alone
        # keeps up to ~2 s of frames the measurement never ran. When the harness
        # writes InMeasurement from the exact QPC endpoints, it is the cut: a
        # spike half a second before the measurement start, inside its whole
        # second, must not be counted.
        log = self._write_run("pm_exact", fps=24.0, write_pm_csv=False)
        pm = log.with_suffix(".presentmon.csv")
        pm.write_text(
            "TimeInSeconds,CPUStartQPC,CPUStartDateTime,InMeasurement,MsBetweenPresents\n"
            "4.400,994000,2026-12-06T10:00:59.5000000Z,0,140.0\n"
            "4.900,999000,2026-12-06T10:01:00.0000000Z,1,42.0\n"
            "9.400,1140000,2026-12-06T10:01:15.5000000Z,0,150.0\n",
            encoding="utf-8",
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r.ft_source, "presentmon")
        self.assertEqual(r.ft_frames, 1)
        self.assertAlmostEqual(r.ft50, 42.0, places=1)
        self.assertEqual(r.over_100_count, 0)
        # Without the column the same rows fall back to the whole-second clock
        # compare: the first frame shares t_from's second and stays in.
        pm.write_text(
            "TimeInSeconds,CPUStartQPC,CPUStartDateTime,MsBetweenPresents\n"
            "4.400,994000,2026-12-06T10:00:59.5000000Z,140.0\n"
            "4.900,999000,2026-12-06T10:01:00.0000000Z,42.0\n"
            "9.400,1140000,2026-12-06T10:01:15.5000000Z,150.0\n",
            encoding="utf-8",
        )
        r2 = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r2.ft_frames, 2)
        self.assertEqual(r2.over_100_count, 1)

    def test_shader_misses_real_colon_format_and_unknown_when_absent(self) -> None:
        # Plain release log (no DEBUG shaders: line): shader_misses must be None (JSON null), never 0
        log_rel = self._write_run("rel_no_misses", fps=25.0)
        r_rel = sr.analyze_log(str(log_rel), t_from="10:01:00", t_to="10:01:15")
        self.assertIsNone(r_rel.shader_misses)

        jbuf = io.StringIO()
        with redirect_stdout(jbuf):
            rc = sr.main(["--json", f"{log_rel}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        parsed = json.loads(jbuf.getvalue())
        self.assertIsNone(parsed[0]["shader_misses"])

        # Real larp diagnostics line (crates/larp-gpu/src/queue.rs:1069): colon after "shaders"
        log_diag = self._write_run(
            "diag_misses",
            fps=25.0,
            extra_lines=[
                "2026-12-06T10:01:08.000000Z DEBUG larp_gpu::queue: shaders: from the cache and translated so far hits=420 misses=7"
            ],
        )
        r_diag = sr.analyze_log(str(log_diag), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r_diag.shader_misses, 7)

    def test_warns_explicitly_when_mem_csv_and_fallback_both_missing(self) -> None:
        log = self._write_run("no_mem_at_all", fps=25.0, write_mem_csv=False)
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertEqual(r.mem_source, "none")
        self.assertTrue(any("no memory/VRAM samples in window" in w for w in r.warnings), r.warnings)

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--markdown", f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("Warnings:", out)
        self.assertIn("no memory/VRAM samples in window", out)

    def test_midnight_wrap_and_window_spec(self) -> None:
        path, f, t = sr.split_log_spec(r"X:\logs\log01.txt@23:58:00-00:03:00")
        self.assertEqual(path, r"X:\logs\log01.txt")
        self.assertEqual((f, t), ("23:58:00", "00:03:00"))
        self.assertTrue(sr.in_window("23:59:30", f, t))
        self.assertTrue(sr.in_window("00:01:15", f, t))
        self.assertFalse(sr.in_window("12:00:00", f, t))

    def test_ab_report_excludes_not_warm_and_applies_5pct_rules(self) -> None:
        off1 = self._write_run("off1", fps=20.0, vram_mb=6000.0)
        off2 = self._write_run("off2", fps=20.0, vram_mb=6000.0)
        off3 = self._write_run("off3", fps=20.0, vram_mb=6000.0)
        # Include an extra not-warm run on the test arm with bad fps: arm median must exclude it!
        on_cold = self._write_run("on_cold", fps=12.0, being_made=5, vram_mb=7000.0)
        on1 = self._write_run("on1", fps=22.0, vram_mb=6100.0)  # +10% fps (gain), +1.7% VRAM (within +-5%)
        on2 = self._write_run("on2", fps=22.0, vram_mb=6100.0)
        on3 = self._write_run("on3", fps=22.0, vram_mb=6100.0)

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(
                [
                    "--ab",
                    "--markdown",
                    "--sheet",
                    "off1=X:\\shots\\off1-sheet.jpg",
                    "--off",
                    f"{off1}@10:01:00-10:01:15",
                    f"{off2}@10:01:00-10:01:15",
                    f"{off3}@10:01:00-10:01:15",
                    "--on",
                    f"{on_cold}@10:01:00-10:01:15",
                    f"{on1}@10:01:00-10:01:15",
                    f"{on2}@10:01:00-10:01:15",
                    f"{on3}@10:01:00-10:01:15",
                ]
            )
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("3/3", out)
        self.assertIn("3/4", out)
        self.assertIn("10.0%", out)
        self.assertIn("gain", out)
        self.assertIn("within +-5% budget", out)
        self.assertIn("off1-sheet.jpg", out)
        self.assertIn("E21", out)

    def test_ab_json_output_and_noise_verdict(self) -> None:
        off1 = self._write_run("n_off1", fps=20.0, vram_mb=6000.0)
        on1 = self._write_run("n_on1", fps=20.4, vram_mb=6500.0)  # +2% fps (noise), +8.3% VRAM (exceeds +-5%)

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab", "--markdown", "--off", f"{off1}@10:01:00-10:01:15", "--on", f"{on1}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        md = buf.getvalue()
        self.assertIn("noise (< 5%)", md)
        self.assertIn("EXCEEDS +-5% budget", md)
        self.assertIn("INCOMPLETE (< 3 warm/arm)", md)

        jbuf = io.StringIO()
        with redirect_stdout(jbuf):
            rc2 = sr.main(["--ab", "--json", "--off", f"{off1}@10:01:00-10:01:15", "--on", f"{on1}@10:01:00-10:01:15"])
        self.assertEqual(rc2, 0)
        data = json.loads(jbuf.getvalue())
        self.assertAlmostEqual(data["off"]["fps"], 20.0, places=1)
        self.assertAlmostEqual(data["on"]["fps"], 20.4, places=1)

    def test_upscaler_valid_fsr_4k_context(self) -> None:
        log = self._write_run(
            "fsr_ok",
            fps=25.0,
            env_lines=["LARP_UPSCALER=fsr", "LARP_RESOLUTION=3840x2160"],
            extra_lines=[
                '2026-12-06T10:00:10.000000Z  INFO larp_gpu::dlss: upscaler: the title made its FidelityFX context upscaler="FSR" flags=0x29 hdr=true depth_inverted=true auto_exposure=true max_render=1920x1080 max_upscale=3840x2160'
            ],
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertTrue(r.upscaler_valid)
        self.assertEqual(r.asked_upscaler, "FSR")
        self.assertEqual(r.asked_resolution, "3840x2160")
        self.assertEqual(r.active_upscaler, "FSR")
        self.assertEqual(r.max_render, "1920x1080")
        self.assertEqual(r.max_upscale, "3840x2160")
        self.assertEqual(r.warnings, [])

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--markdown", f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("Upscaler context: fsr_ok=FSR(1920x1080->3840x2160)", out)
        self.assertNotIn("MISMATCH", out)

    def test_upscaler_silent_taa2_fallback_warns(self) -> None:
        log = self._write_run(
            "fsr_fallback",
            fps=25.0,
            env_lines=["LARP_UPSCALER=fsr", "LARP_RESOLUTION=3840x2160"],
            extra_lines=[
                "dlss           FSR not there: LARP_FSR_PATH unset (the folder of amd_fidelityfx_loader_dx12.dll)"
            ],
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r.upscaler_valid)
        self.assertEqual(r.asked_upscaler, "FSR")
        self.assertIsNone(r.active_upscaler)
        self.assertTrue(
            any("silent fallback" in w and "LARP_FSR_PATH unset" in w for w in r.warnings),
            r.warnings,
        )

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--markdown", f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("Warnings:", out)
        self.assertIn("silent fallback", out)
        self.assertIn("[MISMATCH]", out)

    def test_upscaler_provider_and_resolution_mismatch_warns(self) -> None:
        log = self._write_run(
            "fsr_wrong",
            fps=25.0,
            env_lines=["LARP_UPSCALER=2", "LARP_RESOLUTION=3840x2160"],
            extra_lines=[
                '2026-12-06T10:00:10.000000Z  INFO larp_gpu::dlss: upscaler: the title made its FidelityFX context upscaler="DLSS" flags=0x29 hdr=true depth_inverted=true auto_exposure=true max_render=1280x720 max_upscale=1920x1080'
            ],
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertFalse(r.upscaler_valid)
        self.assertEqual(r.asked_upscaler, "FSR")
        self.assertEqual(r.active_upscaler, "DLSS")
        self.assertTrue(any("requested FSR" in w and "used DLSS" in w for w in r.warnings), r.warnings)
        self.assertTrue(any("LARP_RESOLUTION=3840x2160" in w and "max_upscale=1920x1080" in w for w in r.warnings), r.warnings)

        jbuf = io.StringIO()
        with redirect_stdout(jbuf):
            rc = sr.main(["--json", f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        parsed = json.loads(jbuf.getvalue())
        self.assertFalse(parsed[0]["upscaler_valid"])
        self.assertEqual(parsed[0]["active_upscaler"], "DLSS")

    def test_ab_report_leaves_out_upscaler_mismatch_runs(self) -> None:
        fsr_env = ["LARP_UPSCALER=fsr", "LARP_RESOLUTION=3840x2160"]
        fsr_ctx = [
            '2026-12-06T10:00:10.000000Z  INFO larp_gpu::dlss: upscaler: the title made its FidelityFX context upscaler="FSR" flags=0x29 hdr=true depth_inverted=true auto_exposure=true max_render=1920x1088 max_upscale=3840x2160'
        ]
        off = [self._write_run(f"off{i}", fps=20.0, env_lines=fsr_env, extra_lines=fsr_ctx) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=20.4, env_lines=fsr_env, extra_lines=fsr_ctx) for i in (1, 2, 3)]
        # Warm, but larp fell back to the title's own TAA2: a faster run that must not reach the median.
        on_taa2 = self._write_run(
            "on_taa2",
            fps=40.0,
            longest_ms=300.0,
            env_lines=fsr_env,
            extra_lines=["dlss           FSR not there: the FidelityFX runtime offers no upscaler on this device"],
        )
        runs = [sr.analyze_log(str(p), t_from="10:01:00", t_to="10:01:15") for p in on + [on_taa2]]
        arm = sr.summarize_arm(runs)
        self.assertEqual(arm["total_runs"], 4)
        self.assertEqual(arm["warm_runs"], 3)
        self.assertEqual(arm["upscaler_mismatch_runs"], 1)
        self.assertAlmostEqual(arm["fps"], 20.4, places=1)
        self.assertLess(arm["worst_ms"], 100.0)  # the TAA2 run's 300 ms frame is not the arm's

        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(
                ["--ab", "--markdown", "--off"]
                + [f"{p}@10:01:00-10:01:15" for p in off]
                + ["--on"]
                + [f"{p}@10:01:00-10:01:15" for p in on + [on_taa2]]
            )
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("| Warm runs / total | 3/3 | 3/4 |", out)
        self.assertIn("| Upscaler-mismatch runs (left out) | 0 | 1 |", out)
        self.assertIn("upscaler-mismatch", out)
        self.assertIn("noise", out)  # +2% on the three valid runs; the TAA2 run would have made it a gain

    REFLEX_ON = (
        "2026-12-06T10:00:09.000000Z  INFO larp_gpu::reflex: Reflex: low latency mode on; the update thread "
        "sleeps before each game tick for as long as the driver says boost={boost}"
    )

    def test_reflex_states_against_the_asked_mode(self) -> None:
        cases = [
            # (asked, log lines, expected state, valid)
            ("off", [], None, True),  # asked off, NVAPI never loaded: larp says nothing
            ("off", ["2026-12-06T10:00:09.000000Z  INFO larp_gpu::reflex: Reflex: low latency mode off"], "off", True),
            ("off", ["2026-12-06T10:00:09.000000Z  INFO larp_gpu::reflex: Reflex: not available: no nvapi64.dll"], "unavailable", True),
            ("off", [self.REFLEX_ON.format(boost="false")], "on", False),
            ("on", [self.REFLEX_ON.format(boost="false")], "on", True),
            ("boost", [self.REFLEX_ON.format(boost="true")], "boost", True),
            ("on", ["2026-12-06T10:00:09.000000Z  INFO larp_gpu::reflex: Reflex: not available: no nvapi64.dll"], "unavailable", False),
        ]
        for i, (asked, extra, state, valid) in enumerate(cases):
            log = self._write_run(
                f"reflex{i}", fps=25.0, env_lines=["LARP_FRAME_RATE=60", f"LARP_REFLEX={asked}"], extra_lines=extra
            )
            r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
            self.assertEqual(r.frame_rate, "60", i)
            self.assertEqual(r.reflex_asked, asked, i)
            self.assertEqual(r.reflex_state, state, i)
            self.assertEqual(r.reflex_valid, valid, i)
            self.assertEqual(any("reflex mismatch" in w for w in r.warnings), not valid, (i, r.warnings))

    def test_ab_report_leaves_out_reflex_mismatch_and_prints_conditions(self) -> None:
        env = ["LARP_FRAME_RATE=60", "LARP_REFLEX=off"]
        off = [self._write_run(f"off{i}", fps=20.0, env_lines=env) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=20.2, env_lines=env) for i in (1, 2, 3)]
        on_reflex = self._write_run(
            "on_reflex", fps=20.2, longest_ms=300.0, env_lines=env, extra_lines=[self.REFLEX_ON.format(boost="false")]
        )
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(
                ["--ab", "--markdown", "--off"]
                + [f"{p}@10:01:00-10:01:15" for p in off]
                + ["--on"]
                + [f"{p}@10:01:00-10:01:15" for p in on + [on_reflex]]
            )
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("| Warm runs / total | 3/3 | 3/4 |", out)
        self.assertIn("| Reflex-mismatch runs (left out) | 0 | 1 |", out)
        self.assertIn("reflex-mismatch", out)
        self.assertNotIn("ARMS DIFFER", out)
        self.assertIn("Run conditions: ", out)
        self.assertIn("on_reflex=frame limit 60, Reflex off (larp: on) [MISMATCH]", out)
        self.assertIn("off1=frame limit 60, Reflex off (larp: no Reflex line)", out)
        arm = sr.summarize_arm([sr.analyze_log(str(p), t_from="10:01:00", t_to="10:01:15") for p in on + [on_reflex]])
        self.assertLess(arm["worst_ms"], 100.0)  # the Reflex run's 300 ms frame is not the arm's

    def test_ab_report_says_when_the_arms_ran_under_different_conditions(self) -> None:
        off = [self._write_run(f"off{i}", fps=30.0, env_lines=["LARP_FRAME_RATE=30", "LARP_REFLEX=off"]) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=31.0, env_lines=["LARP_FRAME_RATE=60", "LARP_REFLEX=off"]) for i in (1, 2, 3)]
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(
                ["--ab", "--off"]
                + [f"{p}@10:01:00-10:01:15" for p in off]
                + ["--on"]
                + [f"{p}@10:01:00-10:01:15" for p in on]
            )
        self.assertEqual(rc, sr.AB_NOT_COMPARABLE_RC)
        out = buf.getvalue()
        self.assertIn("ARMS DIFFER: frame limit off=30 on=60", out)
        self.assertNotIn("Reflex off=", out)
        self.assertNotIn("gain", out)
        self.assertNotIn("noise", out)
        self.assertIn("fps        : off=30.0  on=31.0  delta=- (not comparable)", out)

    def test_ab_report_withholds_the_verdict_when_an_arm_mixes_frame_limits(self) -> None:
        # The same two limits in both arms (30, 60, 60 each): the arms' sets of limits match, yet
        # each arm's medians pool runs at 30 and at 60 (ADR 0054), so no verdict may be printed.
        def arm(prefix: str, fps: float) -> list:
            return [
                self._write_run(f"{prefix}{i}", fps=fps, env_lines=[f"LARP_FRAME_RATE={rate}", "LARP_REFLEX=off"])
                for i, rate in ((1, 30), (2, 60), (3, 60))
            ]

        off, on = arm("off", 30.0), arm("on", 42.0)
        args = ["--off"] + [f"{p}@10:01:00-10:01:15" for p in off] + ["--on"] + [f"{p}@10:01:00-10:01:15" for p in on]
        for markdown in (False, True):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = sr.main(["--ab"] + (["--markdown"] if markdown else []) + args)
            self.assertEqual(rc, sr.AB_NOT_COMPARABLE_RC)
            out = buf.getvalue()
            self.assertIn("MIXED CONDITIONS: frame limit off=30/60 on=30/60", out)
            self.assertNotIn("ARMS DIFFER", out)
            self.assertNotIn("gain", out)
            self.assertNotIn("40.0%", out)
            self.assertNotIn("ok (>= 3 warm/arm)", out)
            self.assertIn("not comparable", out)

        # --json: the same refusal, said at the top level
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab", "--json"] + args)
        self.assertEqual(rc, sr.AB_NOT_COMPARABLE_RC)
        payload = json.loads(buf.getvalue())
        self.assertFalse(payload["comparable"])
        self.assertEqual(len(payload["condition_problems"]), 1)
        self.assertTrue(payload["condition_problems"][0].startswith("MIXED CONDITIONS: frame limit off=30/60 on=30/60"))

    def test_ab_report_needs_declared_conditions(self) -> None:
        off = [self._write_run(f"off{i}", fps=30.0, conditions=False) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=42.0, conditions=False) for i in (1, 2, 3)]
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab", "--off"] + [f"{p}@10:01:00-10:01:15" for p in off] + ["--on"] + [f"{p}@10:01:00-10:01:15" for p in on])
        self.assertEqual(rc, sr.AB_NOT_COMPARABLE_RC)
        out = buf.getvalue()
        self.assertIn("NOT DECLARED: frame limit off=? on=?", out)
        self.assertIn("NOT DECLARED: Reflex off=? on=?", out)
        self.assertNotIn("gain", out)

    def test_a_run_from_before_the_pin_does_not_pool_with_new_runs(self) -> None:
        # A log from before this harness has no LARP_FRAME_RATE or LARP_REFLEX line, and larp's
        # Reflex default is on: pooled with new "off" runs, it would mix two pacing conditions.
        old = self._write_run("on_old", fps=42.0, conditions=False, extra_lines=[self.REFLEX_ON.format(boost="false")])
        off = [self._write_run(f"off{i}", fps=30.0) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=42.0) for i in (1, 2)]
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab", "--off"] + [f"{p}@10:01:00-10:01:15" for p in off] + ["--on"] + [f"{p}@10:01:00-10:01:15" for p in on + [old]])
        self.assertEqual(rc, sr.AB_NOT_COMPARABLE_RC)
        out = buf.getvalue()
        self.assertIn("NOT DECLARED: frame limit off=60 on=60/?", out)
        self.assertIn("NOT DECLARED: Reflex off=off on=?/off", out)
        self.assertIn("on_old=frame limit not in the header, Reflex not in the header (larp: on)", out)
        self.assertNotIn("gain", out)

    def test_a_left_out_run_does_not_trip_the_conditions_check(self) -> None:
        # A Reflex-mismatch run at another frame limit is in no number: the A/B stays comparable.
        off = [self._write_run(f"off{i}", fps=30.0) for i in (1, 2, 3)]
        on = [self._write_run(f"on{i}", fps=30.5) for i in (1, 2, 3)]
        stray = self._write_run(
            "on_stray", fps=60.0, env_lines=["LARP_FRAME_RATE=30"], extra_lines=[self.REFLEX_ON.format(boost="false")]
        )
        args = ["--off"] + [f"{p}@10:01:00-10:01:15" for p in off] + ["--on"] + [f"{p}@10:01:00-10:01:15" for p in on + [stray]]
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab"] + args)
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertNotIn("MIXED CONDITIONS", out)
        self.assertNotIn("ARMS DIFFER", out)
        self.assertIn("(noise (< 5%))", out)
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main(["--ab", "--json"] + args)
        self.assertEqual(rc, 0)
        self.assertTrue(json.loads(buf.getvalue())["comparable"])

    def test_single_run_prints_its_conditions(self) -> None:
        log = self._write_run("cond", fps=25.0, env_lines=["LARP_FRAME_RATE=60", "LARP_REFLEX=off"])
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = sr.main([f"{log}@10:01:00-10:01:15"])
        self.assertEqual(rc, 0)
        self.assertIn("Run conditions: frame limit 60, Reflex off (larp: no Reflex line) (1 run)", buf.getvalue())

    def test_upscaler_off_emits_no_mismatch_warning(self) -> None:
        log = self._write_run(
            "upscaler_off",
            fps=25.0,
            env_lines=["LARP_UPSCALER=off", "LARP_RESOLUTION=3840x2160"],
        )
        r = sr.analyze_log(str(log), t_from="10:01:00", t_to="10:01:15")
        self.assertTrue(r.upscaler_valid)
        self.assertEqual(r.asked_upscaler, "OWN")
        self.assertEqual(r.warnings, [])


if __name__ == "__main__":
    unittest.main()
