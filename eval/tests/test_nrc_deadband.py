"""Offline tests for eval/nrc_deadband.py.

All fixtures are synthetic: no client, GPU, DLL, jar or benchmark is launched. Log lines
mirror the formats emitted by renderer/crates/ffx/src/radiance_cache.rs and
java-mod Dx12RtShadowDriver.java; bench rows mirror the harness/1 JSONL schema.
"""

from __future__ import annotations

import copy
import json
import math
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

EVAL_DIR = Path(__file__).resolve().parents[1]
ROOT = EVAL_DIR.parent
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))
import nrc_deadband as nd  # noqa: E402

WIDTH, HEIGHT = 24, 12
BASE_RGB = bytes(v for i in range(WIDTH * HEIGHT)
                 for v in (100 + (i * 7) % 40, 110 + (i * 3) % 30, 120 + (i % 17)))
MAX_FRAME = 4200
CHECKPOINTS = [1] + list(range(60, MAX_FRAME + 1, 60))


def _chunk(kind: bytes, payload: bytes) -> bytes:
    return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)


def write_png(path: Path, rgb: bytes, width: int = WIDTH, height: int = HEIGHT) -> None:
    assert len(rgb) == width * height * 3
    raw = bytearray()
    for y in range(height):
        raw.append(0)  # filter type 0
        raw.extend(rgb[y * width * 3:(y + 1) * width * 3])
    data = (b"\x89PNG\r\n\x1a\n"
            + _chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + _chunk(b"IDAT", zlib.compress(bytes(raw)))
            + _chunk(b"IEND", b""))
    path.write_bytes(data)


def shifted(rgb: bytes, delta: int, count: int = 1) -> bytes:
    out = bytearray(rgb)
    for i in range(min(count, len(out))):
        out[i] = max(0, min(255, out[i] + delta))
    return bytes(out)


def raw_gate(arm: str, frame: int) -> float:
    """Synthetic gate timeline per arm."""
    if arm == "D":
        return 0.0
    if arm == "B":
        if frame < 1800:
            return 0.0
        if frame < 3900:
            return 0.0100
        return 0.3000
    # A and C share a natural timeline: tiny gates, inclusive 0.02, then a sustained crossing.
    if frame < 60:
        return 0.0
    if frame < 1140:
        return 0.0014
    if frame < 1740:
        return 0.0064
    if frame < 1980:
        return 0.0200
    if frame < 2400:
        return 0.0201
    return 0.3364


def _metric_values(mode: str, frame: int) -> tuple[float, float, float, float]:
    if mode == "flat":
        return 0.6000, 0.6000, 1.0000, 0.0500
    if mode == "rise":
        return 0.2000 + 0.0002 * frame, 0.2000 + 0.0002 * frame, 0.8000, 0.0500
    held = 0.08 + 0.75 * math.exp(-frame / 1400.0)
    rolling = 0.09 + 0.70 * math.exp(-frame / 1500.0)
    train = 0.50 + 1.80 * math.exp(-frame / 2500.0)
    return held, rolling, train, 0.0500


def make_log(arm: str, *, provider_counters: bool = True, metric_mode: str = "decay",
             stale: bool = False, include_java: bool = True, include_native: bool = True,
             gate_override=None) -> list[str]:
    cadence = 16
    max_gate = {"A": 0.0, "B": 0.0, "C": 0.02, "D": 0.0}[arm]
    checkpoints = set(CHECKPOINTS)
    lines: list[str] = []
    infer = train = skipped = 0
    counters_at: dict[int, tuple[int, int]] = {}
    for frame in range(1, MAX_FRAME + 1):
        raw = gate_override(frame) if gate_override is not None else raw_gate(arm, frame)
        closed = raw <= max_gate + 1e-9
        if arm == "A":
            inference = True
            train += 1
            infer += 1
        else:
            inference = (not closed) or (frame % cadence == 0)
            train += 1
            if inference:
                infer += 1
            else:
                skipped += 1
        counters_at[frame] = (infer, train)
        if frame not in checkpoints:
            continue
        if arm == "A":
            lines.append(
                f"[t=  {frame * 10:.1f}ms] [dx12-nrc-gi] frame {frame}: 2560x1440 grid=2560x1440 (3686400) "
                f"inference~3686400 train=2048 reset=0 lr=0.002000 provider='0.9.0' frames={frame} "
                f"bridgeGate={raw:.4f} targets=full-grid calib=0 predCopy=0 guides=path-primary")
            continue
        effective = 0.0 if closed else raw
        targets = "sampled-only" if closed else "full-grid"
        line = (
            f"[t=  {frame * 10:.1f}ms] [dx12-nrc-gi] frame {frame}: 2560x1440 grid=2560x1440 (3686400) "
            f"inference~{3686400 if inference else 0} train=2048 reset=0 lr=0.002000 provider='0.9.0' "
            f"frames={frame} bridgeGate={effective:.4f} targets={targets} calib=0 predCopy=0 guides=path-primary")
        if provider_counters:
            mode = "infer+train" if inference else "train-only"
            line += (f" provider={mode} cadence={cadence} maxGate={max_gate:.4f} gateRaw={raw:.4f} "
                     f"inferPass={infer} trainPass={train} skippedInfer={skipped} skippedIdle=0")
        lines.append(line)

    if include_native:
        for frame in range(20, MAX_FRAME + 1, 20):
            held, rolling, train_err, _drift = _metric_values(metric_mode, frame)
            ci, ct = counters_at[frame]
            lines.append(
                f"[t=  {frame * 10:.1f}ms] [dx12-nrc-gi] metric f=frame={frame} counters={ci}/{ct} "
                f"canary=0x00C0FFEE grid=3686400 metric[held relL1={held:.4f} roll={rolling:.4f} n=255 "
                f"train relL1={train_err:.4f} n=2040] lr=0.002000 resets=0 | gi ratio=1.0000 kAmb=0.2000 "
                f"kSun=0.5500 n=8108 term/scene flat=0.000/0.000 | state shift=0.0000 dcam=0.00 "
                f"sunJump=0.000 motion=0 box=[-64,-64,-1408..6400,256,6464]")
    if include_java:
        for frame in range(60, MAX_FRAME + 1, 60):
            held, rolling, train_err, drift = _metric_values(metric_mode, frame)
            ci, ct = counters_at[frame]
            if stale:
                # Identical diagnostic repeated over advancing counters: a frozen readback.
                held, rolling, train_err, drift = 0.5000, 0.5000, 1.0000, 0.0500
                ci, ct = 100, 60
            lines.append(
                f"[t=  {frame * 10:.1f}ms] [dx12-nrc] nrc diag: counters={ci}/{ct} canary=0x00c0ffee | "
                f"heldout relL1={held:.4f} absL1=0.1000 meanTarget=0.5000 n=255 | train relL1={train_err:.4f} "
                f"n=2040 roll={rolling:.4f} lr=0.002000 resets=0 drift={drift:.4f} n=30 | "
                f"GI ratio=1.0000 kAmb=0.2000 kSun=0.5500 flat=0.000/0.000 n=8108 | frames={frame}")
    return lines


DEFAULT_TIMINGS = {
    "A": {"nrc_mean": 8.50, "nrc_p50": 8.00, "gpu_mean": 18.00, "gpu_p50": 17.00, "fps": 45.0},
    "B": {"nrc_mean": 8.40, "nrc_p50": 7.90, "gpu_mean": 17.90, "gpu_p50": 16.90, "fps": 45.3},
    "C": {"nrc_mean": 1.50, "nrc_p50": 0.60, "gpu_mean": 10.50, "gpu_p50": 9.80, "fps": 72.0},
    "D": {"nrc_mean": 1.20, "nrc_p50": 0.50, "gpu_mean": 10.00, "gpu_p50": 9.40, "fps": 74.0},
}


def make_row(arm: str, png: Path) -> dict:
    t = DEFAULT_TIMINGS[arm]
    geometry = {"sections": 423, "built": 969, "tris": 790824, "tlas": True,
                "uploadTry": 1916, "uploadOk": 1916, "uploadRejected": 0}
    zero_delta = {"sections": 0, "built": 0, "tris": 0, "tlasChanged": False, "uploadTry": 0,
                  "uploadOk": 0, "uploadRejected": 0}
    return {
        "schema": "harness/1", "mode": "matrix", "runTag": f"nrc-deadband-ab-{arm}",
        "instance": 1, "index": 0, "id": "nrc-deadband-long-forest",
        "timestamp": "2026-12-21T12:00:00.000000Z",
        "wallSec": 120.0, "frames": 900, "fps": t["fps"], "fpsValid": True, "seconds": 12.5,
        "fpsRendered": t["fps"],
        "frameTimesMs": {"p50": 1000.0 / t["fps"], "p95": 30.0, "p99": 40.0, "max": 50.0, "count": 900},
        "windowFocused": True,
        "windowFocus": {"method": "Minecraft.isWindowActive() (Window.isFocused())", "atStart": True,
                        "atEnd": True, "allFrames": True, "focusedFrames": 900, "unfocusedFrames": 0},
        "fgEnabled": False,
        "gpuTimingEnabled": True,
        "gpuPassMs": {
            "path_trace": {"count": 900, "mean": 5.0, "p50": 4.9, "p95": 6.5, "max": 7.0, "share": 0.28},
            "nrc_update": {"count": 900, "mean": t["nrc_mean"], "p50": t["nrc_p50"],
                           "p95": t["nrc_mean"] * 1.8, "max": t["nrc_mean"] * 2.5,
                           "share": t["nrc_mean"] / t["gpu_mean"]},
        },
        "gpuFrameMs": {"count": 900, "mean": t["gpu_mean"], "p50": t["gpu_p50"],
                       "p95": t["gpu_mean"] * 1.35, "max": t["gpu_mean"] * 1.7},
        "gpuTiming": {
            "requested": True, "nativeEnabled": True, "nativeDisabledSeen": False,
            "frequencyHz": 100000000, "windowFrames": 900, "headerFrames": 10420,
            "droppedNoSlot": 0, "droppedOverflow": 0, "droppedAbandoned": 0, "droppedEmpty": 0,
            "pending": 1, "anomalies": 0, "reportDropped": 42,
            "caveat": "Native async timestamp ring; dropped* and anomalies gate, reportDropped is ring rollover.",
        },
        "poseRequested": "130.65,66.00,-484.32", "camPose": "130.65,67.62,-484.32",
        "playerHealth": 20.0, "playerAlive": True, "yaw": -104.099998, "pitch": 38.700001,
        "motion": {"active": False, "framesApplied": 0},
        "worldTime": 9000, "sunDeg": 34.598562, "warmupFrames": 4000, "sampleCount": 5,
        "sampleStride": 30, "settle": {"mode": "stable", "k": 5, "checkFrames": 10, "epsilon": 0,
                                        "timeoutFrames": 900, "wallSec": 30, "frames": 100,
                                        "elapsedMs": 3167, "checks": 5, "settled": True,
                                        "timedOut": False, "stableWindowFrames": 60},
        "scene": {"atFirstSample": dict(geometry), "atLastSample": dict(geometry),
                  "atCapture": dict(geometry), "sampleDelta": dict(zero_delta),
                  "captureDelta": dict(zero_delta)},
        "maskRaw": "750=1.000", "maskHand": "", "maskResolved": "750=1.000",
        "radiance": "unchanged",
        "rt": "sections=423 built=969 tris=790824 tlas=yes",
        "built": 969,
        "effectiveConfig": {"amd_fg": "0", "hdr": "1", "hud_native": "1", "lod_enabled": "0",
                             "nrc_res_div": "1", "nrc_gain": "100", "nrc_train_every": "1",
                             "render_scale": "100", "rt_denoise": "1", "rt_nrc": "1",
                             "rt_path_trace": "1", "rt_samples": "8", "rtx_lights": "1",
                             "rtx_sky": "1", "rtx_reflections": "1"},
        "build": {"dllSha256": "a" * 64, "jarName": "redstonerender-1.6-ourDLL.jar",
                  "jarSha256": "b" * 64, "adapter": "AMD Radeon RX 9060 XT", "java": "25.0.5.1"},
        "capture": {"png": str(png), "ok": True},
        "warnings": [],
    }


def build_fixture(tmp: Path, arms: tuple[str, ...] = ("A", "B", "C"), *, log_modes: dict | None = None,
                  row_mutators: dict | None = None, png_overrides: dict | None = None,
                  flicker: bool = True, flicker_override: list[bytes] | None = None,
                  flicker_indices: list[int] | None = None) -> dict:
    log_modes = log_modes or {}
    row_mutators = row_mutators or {}
    png_overrides = png_overrides or {}
    images = {"A": BASE_RGB, "B": BASE_RGB, "C": shifted(BASE_RGB, 1, 1), "D": BASE_RGB}
    images.update(png_overrides)
    manifest: dict = {"schema": nd.SCHEMA_MANIFEST, "scenarioId": "nrc-deadband-long-forest",
                      "arms": {}, "captures": {}}
    for arm in arms:
        png = tmp / f"arm-{arm}.png"
        write_png(png, images[arm])
        row = make_row(arm, png)
        if arm in row_mutators:
            row_mutators[arm](row)
        bench = tmp / f"matrix-{arm}.jsonl"
        bench.write_text(json.dumps(row) + "\n", encoding="utf-8")
        diag = tmp / f"{arm}-dll-diag.log"
        lines = make_log(arm, **log_modes.get(arm, {}))
        # dll-diag.log is the native Rust sink; latest.log carries the Java System.err diag line.
        diag.write_text("\n".join(line for line in lines if "nrc diag:" not in line) + "\n", encoding="utf-8")
        latest = tmp / f"{arm}-latest.log"
        latest.write_text("\n".join(line for line in lines if "nrc diag:" in line) + "\n", encoding="utf-8")
        manifest["arms"][arm] = {"bench": str(bench), "logs": [str(diag), str(latest)]}
        manifest["captures"][arm] = str(png)
    if flicker:
        base = images["C"] if flicker_override is None else None
        frames = []
        if flicker_override is not None:
            for i, rgb in enumerate(flicker_override):
                p = tmp / f"flicker-C-{i}.png"
                write_png(p, rgb)
                frames.append(str(p))
        else:
            for i in range(5):
                p = tmp / f"flicker-C-{i}.png"
                frame = bytearray(base)
                if i == 2:
                    frame[0] = max(0, min(255, frame[0] + 1))
                write_png(p, bytes(frame))
                frames.append(str(p))
        manifest["flicker"] = [{"arm": "C", "frames": frames,
                                "frameIndices": flicker_indices or [3999, 4000, 4001, 4002, 4003]}]
    return manifest


def analyze(manifest: dict, *, require_d: bool = False) -> dict:
    normalized = nd._normalize_manifest(manifest, {}, {}, {}, {}, require_d)
    return nd.analyze_manifest(normalized)


def gate_by_id(report: dict, gate_id: str) -> dict:
    for gate in report["gates"]:
        if gate["id"] == gate_id:
            return gate
    raise AssertionError(f"gate {gate_id} not found; have {[g['id'] for g in report['gates']]}")


class PlanTests(unittest.TestCase):
    def test_plan_defines_serial_four_arms_and_no_launch(self) -> None:
        plan = nd.build_plan(run_id="unit")
        self.assertEqual(plan["schema"], nd.SCHEMA_PLAN)
        self.assertTrue(plan["serial"])
        self.assertTrue(plan["exclusive"])
        self.assertFalse(plan["gpuLaunchedByPlanner"])
        self.assertEqual([a["id"] for a in plan["arms"]], ["A", "B", "C"])
        self.assertEqual(plan["launchCount"], 3)
        by_id = {a["id"]: a for a in plan["arms"]}
        self.assertEqual(by_id["A"]["env"], {})
        self.assertEqual(by_id["A"]["unset"], [nd.ENV_CADENCE, nd.ENV_MAX_GATE, nd.ENV_FIXED_GATE])
        self.assertEqual(by_id["B"]["env"], {nd.ENV_CADENCE: "16", nd.ENV_MAX_GATE: "0"})
        self.assertEqual(by_id["C"]["env"], {nd.ENV_CADENCE: "16", nd.ENV_MAX_GATE: "0.02"})
        self.assertEqual(by_id["C"]["expected"], {"cadence": 16, "max_gate": 0.02, "fixed_gate": None,
                                                  "provider_counters": True})
        for arm in plan["arms"]:
            self.assertTrue(arm["commands"][-1].startswith("powershell.exe "))
            self.assertIn("scripts\\bench.ps1", arm["commands"][-1].replace("/", "\\"))
            self.assertIn("-PidScoped", arm["commands"][-1])
            self.assertIn("-GpuTiming", arm["commands"][-1])
            self.assertIn("-StableSettle", arm["commands"][-1])
            self.assertIn("-FpsFrames 480", arm["commands"][-1])
            self.assertIn("-NoBuild", arm["commands"][-1])
        self.assertEqual(len({a["tag"] for a in plan["arms"]}), 3)

    def test_optional_ceiling_arm_d_is_diagnostic_only(self) -> None:
        plan3 = nd.build_plan(run_id="unit")
        self.assertNotIn("D", [a["id"] for a in plan3["arms"]])
        plan4 = nd.build_plan(run_id="unit", include_d=True)
        self.assertEqual([a["id"] for a in plan4["arms"]], ["A", "B", "C", "D"])
        d = plan4["arms"][3]
        self.assertEqual(d["env"][nd.ENV_FIXED_GATE], "0")
        self.assertEqual(d["env"][nd.ENV_MAX_GATE], "0")
        self.assertEqual(d["env"][nd.ENV_CADENCE], "16")
        self.assertNotIn(nd.ENV_FIXED_GATE, d["unset"])
        self.assertIn("-IncludeD", plan4["driver"]["execute"])
        self.assertNotIn("-Execute", plan4["driver"]["dryRun"])

    def test_plan_warmup_and_scenario_contract(self) -> None:
        plan = nd.build_plan(run_id="unit")
        # The analyzer accepts the manifest as a positional argument; `--manifest` is not
        # a CLI option (the serial driver must use the same invocation as the plan).
        self.assertNotIn("analyze --manifest", plan["analysis"]["command"])
        self.assertIn("analyze ", plan["analysis"]["command"])
        driver = (Path(__file__).resolve().parents[2] / "scripts" / "nrc-deadband-ab.ps1").read_text(
            encoding="utf-8")
        self.assertNotIn("'--manifest', $manifestPath", driver)
        self.assertIn("@($analyzer, 'analyze', $manifestPath, '--output', $reportPath)", driver)
        warm = plan["warmup"]
        self.assertGreaterEqual(warm["recommendedFrames"], 3000)
        self.assertLessEqual(warm["recommendedFrames"], 5000)
        self.assertEqual(warm["coverageRampFrames"], 1800)
        self.assertEqual(warm["postRampFrames"], warm["recommendedFrames"] - 1800)
        self.assertEqual(warm["cadenceInferencesInCoverageRamp"], 112)
        self.assertEqual(warm["cadenceSkipsInCoverageRamp"], 1688)
        self.assertGreater(warm["holdoutEpochsAtRecommendedWarmup"], 30)
        scenario = json.loads(Path(plan["scenario"]["path"]).read_text(encoding="utf-8"))
        row = scenario["scenarios"][0]
        self.assertEqual(row["id"], "nrc-deadband-long-forest")
        self.assertEqual(row["warmup"], 4000)
        self.assertEqual(row["settle"], "stable")
        profile = scenario["profile"]
        self.assertEqual(profile["rt_nrc"], 1)
        self.assertEqual(profile["rt_path_trace"], 1)
        self.assertEqual(profile["lod_enabled"], 0)
        self.assertEqual(profile["amd_fg"], 0)
        self.assertEqual(profile["nrc_res_div"], 1)
        self.assertEqual(scenario["pose"], [130.65, 66.0, -484.32, -104.10, 38.70])

    def test_plan_cli_exits_zero_and_is_json(self) -> None:
        proc = subprocess.run([sys.executable, str(EVAL_DIR / "nrc_deadband.py"), "plan", "--run-id", "cli", "--json"],
                              cwd=str(ROOT), capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        parsed = json.loads(proc.stdout)
        self.assertEqual(parsed["schema"], nd.SCHEMA_PLAN)
        self.assertEqual([a["id"] for a in parsed["arms"]], ["A", "B", "C"])


class AnalyzerTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="nrc-deadband-test-")
        self.tmp = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_valid_fixture_passes(self) -> None:
        manifest = build_fixture(self.tmp)
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "pass", report["summary"] + "\n" + "\n".join(
            f"{g['id']}={g['status']}: {g['detail']}" for g in report["gates"] if g["status"] != "pass"))
        self.assertEqual(report["gateCounts"]["fail"], 0)
        self.assertEqual(report["gateCounts"]["inconclusive"], 0)
        mech_c = gate_by_id(report, "mechanism.C")
        self.assertEqual(mech_c["status"], "pass")
        self.assertEqual(mech_c["evidence"]["beforeAfter"]["crossingFrame"], 1980)
        self.assertGreater(mech_c["evidence"]["beforeAfter"]["closedLines"], 10)
        self.assertGreater(mech_c["evidence"]["beforeAfter"]["openLines"], 10)
        mech_b = gate_by_id(report, "mechanism.B")
        self.assertEqual(mech_b["evidence"]["beforeAfter"]["crossingFrame"], 1800)
        self.assertEqual(gate_by_id(report, "visual.A_B_identity")["status"], "pass")
        self.assertEqual(gate_by_id(report, "visual.A_C_deadband")["status"], "pass")
        self.assertEqual(gate_by_id(report, "visual.flicker.C")["status"], "pass")
        self.assertEqual(gate_by_id(report, "timing.candidate_C_gain")["status"], "pass")
        self.assertEqual(gate_by_id(report, "geometry.match")["status"], "pass")
        self.assertEqual(gate_by_id(report, "training.C")["status"], "pass")
        self.assertEqual(report["gates"][0]["id"], "comparability.arms")
        # reportDropped (timing-ring rollover) is deliberately informational, not a gate failure.
        self.assertEqual(gate_by_id(report, "timing.A.evidence")["evidence"]["gpuTiming"]["reportDropped"], 42)

    def test_valid_with_optional_d_and_require_d(self) -> None:
        manifest = build_fixture(self.tmp, arms=("A", "B", "C", "D"))
        report = analyze(manifest, require_d=True)
        self.assertEqual(report["verdict"], "pass", report["summary"])
        self.assertEqual(gate_by_id(report, "mechanism.D")["status"], "pass")
        self.assertEqual(gate_by_id(report, "mechanism.D")["evidence"]["beforeAfter"]["openLines"], 0)
        self.assertEqual(gate_by_id(report, "timing.arm_D_diagnostic")["status"], "pass")
        self.assertEqual(gate_by_id(report, "training.D")["status"], "pass")

    def test_startup_frame_lines_are_not_mechanism_evidence(self) -> None:
        # Real Rust logs also use `frame N:` for promotion notices and the initial
        # pre-resize 1715x964 frames. Those must not trip the full-grid/guide checks or
        # be treated as conflicting evidence lines at the same frame number.
        manifest = build_fixture(self.tmp)
        startup = (
            "[t=9682.2ms] [dx12-nrc-gi] frame 1: promoted the five provider buffers COMMON -> UNORDERED_ACCESS\n"
            "[t=9687.6ms] [dx12-nrc-gi] frame 1: 1715x964 grid=858x482 (413556) "
            "inference~413556 train=2048 reset=1 lr=0.002000 provider='0.9.0' frames=1\n"
        )
        for arm in ("A", "B", "C"):
            for log in manifest["arms"][arm].get("logs", []):
                path = Path(log)
                if path.name.endswith("dll-diag.log"):
                    path.write_text(startup + path.read_text(encoding="utf-8"), encoding="utf-8")
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "pass", report["summary"] + "\n" + "\n".join(
            f"{g['id']}={g['status']}: {g['detail']}" for g in report["gates"] if g["status"] != "pass"))
        for arm in ("A", "B", "C"):
            mech = gate_by_id(report, f"mechanism.{arm}")
            self.assertEqual(mech["status"], "pass")
            self.assertEqual(mech["evidence"]["ignoredNonEvidenceFrameLines"], 2)
            self.assertEqual(mech["evidence"]["renderSize"], [(2560, 1440)])

    def test_geometry_mismatch_fails(self) -> None:
        def mutate_c(row: dict) -> None:
            row["scene"]["atCapture"]["sections"] = 424
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "geometry.match")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("geometry mismatch", gate["detail"])

    def test_nonzero_capture_delta_fails(self) -> None:
        def mutate_b(row: dict) -> None:
            row["scene"]["captureDelta"]["tris"] = 6
            row["scene"]["captureDelta"]["tlasChanged"] = True
        report = analyze(build_fixture(self.tmp, row_mutators={"B": mutate_b}))
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "geometry.match")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("captureDelta", gate["detail"])

    def test_build_or_pose_mismatch_fails(self) -> None:
        def mutate_b(row: dict) -> None:
            row["build"]["dllSha256"] = "c" * 64
            row["yaw"] = -103.0
        report = analyze(build_fixture(self.tmp, row_mutators={"B": mutate_b}))
        self.assertEqual(report["verdict"], "fail")
        self.assertEqual(gate_by_id(report, "comparability.build")["status"], "fail")
        self.assertEqual(gate_by_id(report, "comparability.pose_profile")["status"], "fail")

    def test_missing_counters_is_inconclusive(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"provider_counters": False}})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("counter fields missing", gate["detail"])

    def test_missing_logs_and_captures_are_inconclusive(self) -> None:
        manifest = build_fixture(self.tmp)
        del manifest["arms"]["B"]["logs"]
        del manifest["captures"]["C"]
        manifest["flicker"] = []
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertEqual(gate_by_id(report, "evidence.logs.B")["status"], "inconclusive")
        self.assertEqual(gate_by_id(report, "visual.A_C_deadband")["status"], "inconclusive")
        self.assertEqual(gate_by_id(report, "visual.flicker")["status"], "inconclusive")

    def test_no_single_capture_without_flicker_still_inconclusive(self) -> None:
        manifest = build_fixture(self.tmp, flicker=False)
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertEqual(gate_by_id(report, "visual.A_B_identity")["status"], "pass")
        self.assertEqual(gate_by_id(report, "visual.A_C_deadband")["status"], "pass")
        self.assertEqual(gate_by_id(report, "visual.flicker")["status"], "inconclusive")

    def test_stale_metric_readback_fails(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"stale": True}})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("identical metric values", gate["detail"])

    def test_native_duplicate_metric_frames_fail_as_stale(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"include_java": False}})
        # Rewrite C's native metrics so every line claims the same frame number.
        diag = Path(manifest["arms"]["C"]["logs"][0])
        import re
        text = diag.read_text(encoding="utf-8")
        text = re.sub(r"metric f=frame=\d+", "metric f=frame=20", text)
        diag.write_text(text, encoding="utf-8")
        report = analyze(manifest)
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("duplicated", gate["detail"])

    def test_non_convergence_fails(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"metric_mode": "flat"}})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("non-convergence", gate["detail"])

    def test_diverging_training_fails(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"metric_mode": "rise"}})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("did not decline", gate["detail"])

    def test_missing_drift_evidence_is_inconclusive_not_pass(self) -> None:
        manifest = build_fixture(self.tmp, log_modes={"C": {"include_java": False}})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("n_drift", gate["detail"])

    def test_zero_training_counts_are_inconclusive(self) -> None:
        manifest = build_fixture(self.tmp)
        latest = Path(manifest["arms"]["C"]["logs"][1])
        latest.write_text(latest.read_text(encoding="utf-8").replace("n=30", "n=0"), encoding="utf-8")
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        gate = gate_by_id(report, "training.C")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("n_drift", gate["detail"])

    def test_short_warmup_is_inconclusive(self) -> None:
        def mutate_all(row: dict) -> None:
            row["warmupFrames"] = 1800
        manifest = build_fixture(self.tmp, row_mutators={a: mutate_all for a in ("A", "B", "C")})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        gate = gate_by_id(report, "comparability.pose_profile")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("warmupFrames=1800", gate["detail"])

    def test_built_count_settle_is_inconclusive(self) -> None:
        def mutate_all(row: dict) -> None:
            row["settle"]["mode"] = "built"
        manifest = build_fixture(self.tmp, row_mutators={a: mutate_all for a in ("A", "B", "C")})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "inconclusive")
        gate = gate_by_id(report, "protocol.settle")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("not 'stable'", gate["detail"])

    def test_gpu_drop_or_anomaly_counter_fails(self) -> None:
        def mutate_c(row: dict) -> None:
            row["gpuTiming"]["anomalies"] = 1
            row["gpuTiming"]["droppedOverflow"] = 2
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "timing.C.evidence")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("anomalies=1", gate["detail"])

    def test_swapped_gpu_timing_is_inconclusive_as_stale_label(self) -> None:
        def mutate_c(row: dict) -> None:
            row["gpuPassMs"]["nrc_update"]["mean"] = 20.0  # larger than gpuFrame mean
            row["gpuPassMs"]["nrc_update"]["p50"] = 19.0
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertEqual(gate_by_id(report, "timing.C.evidence")["status"], "inconclusive")
        self.assertIn("label mismatch or stale timing", gate_by_id(report, "timing.C.evidence")["detail"])

    def test_low_timing_sample_count_is_inconclusive(self) -> None:
        def mutate_c(row: dict) -> None:
            row["gpuPassMs"]["nrc_update"]["count"] = 5
            row["gpuFrameMs"]["count"] = 5
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertNotEqual(report["verdict"], "pass")
        self.assertEqual(gate_by_id(report, "timing.C.evidence")["status"], "inconclusive")

    def test_no_timing_win_fails(self) -> None:
        def mutate_c(row: dict) -> None:
            # C is within noise of A: no real measured win.
            row["gpuPassMs"]["nrc_update"].update({"mean": 8.3, "p50": 7.8})
            row["gpuFrameMs"].update({"mean": 17.8, "p50": 16.8})
            row["fpsRendered"] = 45.5
            row["fps"] = 45.5
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "timing.candidate_C_gain")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("does not show the required measured timing win", gate["detail"])

    def test_candidate_regression_fails_no_regression_gate(self) -> None:
        def mutate_c(row: dict) -> None:
            row["gpuFrameMs"]["mean"] = 20.0
            row["gpuFrameMs"]["p50"] = 19.0
            row["fpsRendered"] = 40.0
            row["fps"] = 40.0
        report = analyze(build_fixture(self.tmp, row_mutators={"C": mutate_c}))
        self.assertEqual(report["verdict"], "fail")
        self.assertEqual(gate_by_id(report, "timing.no_regression")["status"], "fail")

    def test_visual_identity_over_bound_fails(self) -> None:
        # A vs B (exact-zero expectation) differs by 3/255 everywhere: over the tiny identity bound.
        manifest = build_fixture(self.tmp, png_overrides={"B": shifted(BASE_RGB, 3, len(BASE_RGB))})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "visual.A_B_identity")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("over bound", gate["detail"])
        self.assertEqual(gate_by_id(report, "visual.A_C_deadband")["status"], "pass")

    def test_visual_deadband_over_bound_fails(self) -> None:
        manifest = build_fixture(self.tmp, png_overrides={"C": shifted(BASE_RGB, 3, len(BASE_RGB))})
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "visual.A_C_deadband")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("over bound", gate["detail"])
        self.assertEqual(gate_by_id(report, "visual.A_B_identity")["status"], "pass")

    def test_flicker_over_bound_fails(self) -> None:
        alt1 = BASE_RGB
        alt2 = shifted(BASE_RGB, 4, len(BASE_RGB))
        manifest = build_fixture(self.tmp, flicker_override=[alt1, alt2, alt1, alt2, alt1])
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "visual.flicker.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("adjacent frames", gate["detail"])

    def test_one_frame_pop_fails_even_within_mean_bound(self) -> None:
        # Thin bright rows: each step is ~0.8/255 mean (<= 1.0 limit) but a one-frame outlier falls
        # back to the first frame (classic one-frame pop, not gradual flicker).
        frames = [BASE_RGB, shifted(BASE_RGB, 2, 300), BASE_RGB, BASE_RGB, BASE_RGB]
        manifest = build_fixture(self.tmp, flicker_override=frames)
        report = analyze(manifest)
        gate = gate_by_id(report, "visual.flicker.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("pop", gate["detail"])

    def test_mechanism_detects_skip_after_crossing_failure(self) -> None:
        manifest = build_fixture(self.tmp)
        diag = Path(manifest["arms"]["C"]["logs"][0])
        lines = diag.read_text(encoding="utf-8").splitlines()
        changed = 0
        for i, line in enumerate(lines):
            if "[dx12-nrc-gi] frame 2100:" in line:
                # After the C crossing, lie: provider train-only with an unadvanced inferPass.
                lines[i] = line.replace("provider=infer+train", "provider=train-only")
                changed += 1
        self.assertEqual(changed, 1)
        diag.write_text("\n".join(lines) + "\n", encoding="utf-8")
        report = analyze(manifest)
        self.assertEqual(report["verdict"], "fail")
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("open gate provider=train-only", gate["detail"])

    def test_mechanism_detects_bad_effective_gate_in_deadband(self) -> None:
        manifest = build_fixture(self.tmp)
        diag = Path(manifest["arms"]["C"]["logs"][0])
        lines = diag.read_text(encoding="utf-8").splitlines()
        for i, line in enumerate(lines):
            if "[dx12-nrc-gi] frame 600:" in line:
                lines[i] = line.replace("bridgeGate=0.0000", "bridgeGate=0.0064", 1)
                break
        diag.write_text("\n".join(lines) + "\n", encoding="utf-8")
        report = analyze(manifest)
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("inside deadband", gate["detail"])

    def test_mechanism_detects_inference_before_threshold_not_cadence(self) -> None:
        manifest = build_fixture(self.tmp)
        diag = Path(manifest["arms"]["C"]["logs"][0])
        lines = diag.read_text(encoding="utf-8").splitlines()
        # frame 600 is a closed non-cadence checkpoint; claim extra inference and skip reduction.
        for i, line in enumerate(lines):
            if "[dx12-nrc-gi] frame 600:" in line:
                # Force the provider token: a closed non-cadence line reporting infer+train
                # without reset=1 is enough evidence of a mechanism violation.
                lines[i] = line.replace("provider=train-only", "provider=infer+train")
                break
        diag.write_text("\n".join(lines) + "\n", encoding="utf-8")
        report = analyze(manifest)
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "fail")
        self.assertIn("closed non-cadence line ran infer+train", gate["detail"])

    def test_mechanism_b_exact_zero_before_positive_gate(self) -> None:
        report = analyze(build_fixture(self.tmp))
        gate = gate_by_id(report, "mechanism.B")
        self.assertEqual(gate["status"], "pass")
        evidence = gate["evidence"]
        self.assertGreater(evidence["beforeAfter"]["closedLines"], 10)
        self.assertGreater(evidence["beforeAfter"]["openLines"], 10)
        self.assertEqual(evidence["beforeAfter"]["crossingFrame"], 1800)
        # Before frame 1800: only cadence inference, skippedInfer grows and trainPass=frames.
        intervals = report["arms"]["B"]["mechanism"]["intervals"]
        before = [i for i in intervals if i["to"] <= 1740]
        self.assertTrue(before)
        self.assertTrue(all(i["closed"] for i in before))
        self.assertTrue(all(i["dInfer"] == i["expectedCadenceInferences"] for i in before))
        self.assertTrue(all(i["dTrain"] == i["dFrames"] for i in before))
        after = [i for i in intervals if i["from"] >= 1800]
        self.assertTrue(after)
        self.assertTrue(all(not i["closed"] for i in after))
        self.assertTrue(all(i["dInfer"] == i["dFrames"] and i["dSkip"] == 0 for i in after))

    def test_mechanism_c_after_crossing_runs_inference_every_frame(self) -> None:
        report = analyze(build_fixture(self.tmp))
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "pass")
        intervals = report["arms"]["C"]["mechanism"]["intervals"]
        after = [i for i in intervals if i["from"] >= 1980]
        self.assertTrue(after)
        self.assertTrue(all(not i["closed"] for i in after))
        self.assertTrue(all(i["dInfer"] == i["dFrames"] and i["dSkip"] == 0 for i in after))
        transition = [i for i in intervals if i.get("transition")]
        self.assertEqual(len(transition), 1)
        self.assertEqual((transition[0]["from"], transition[0]["to"]), (1920, 1980))

    def test_mechanism_inconclusive_without_gate_crossing(self) -> None:
        # A flat tiny-gate timeline never crosses 0.02; C cannot claim the restore path was verified.
        manifest = build_fixture(self.tmp, log_modes={"C": {"gate_override": lambda frame: 0.0064}})
        report = analyze(manifest)
        gate = gate_by_id(report, "mechanism.C")
        self.assertEqual(gate["status"], "inconclusive")
        self.assertIn("no gate crossing observed", gate["detail"])
        self.assertEqual(report["verdict"], "inconclusive")

    def test_abi_a_vs_b_identity_tolerance_boundary(self) -> None:
        # One channel differing by 1 is inside the identity tolerance; A/B pass.
        manifest = build_fixture(self.tmp, png_overrides={"B": shifted(BASE_RGB, 1, 1)})
        report = analyze(manifest)
        gate = gate_by_id(report, "visual.A_B_identity")
        self.assertEqual(gate["status"], "pass")
        self.assertAlmostEqual(gate["evidence"]["mean_abs_8bit"], 1.0 / (WIDTH * HEIGHT * 3), places=9)

    def test_analyze_cli_exit_codes(self) -> None:
        manifest = build_fixture(self.tmp)
        mpath = self.tmp / "manifest.json"
        mpath.write_text(json.dumps(manifest), encoding="utf-8")
        ok = subprocess.run([sys.executable, str(EVAL_DIR / "nrc_deadband.py"), "analyze", str(mpath), "--json"],
                            cwd=str(ROOT), capture_output=True, text=True)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertEqual(json.loads(ok.stdout)["verdict"], "pass")

        broken = copy.deepcopy(manifest)
        broken["arms"]["C"]["logs"] = []
        mpath2 = self.tmp / "manifest-missing.json"
        mpath2.write_text(json.dumps(broken), encoding="utf-8")
        inc = subprocess.run([sys.executable, str(EVAL_DIR / "nrc_deadband.py"), "analyze", str(mpath2), "--json"],
                             cwd=str(ROOT), capture_output=True, text=True)
        self.assertEqual(inc.returncode, 2, inc.stderr)
        self.assertEqual(json.loads(inc.stdout)["verdict"], "inconclusive")

        def mutate_c(row: dict) -> None:
            row["scene"]["atCapture"]["tris"] = 1
        fail_dir = self.tmp / "fail"
        fail_dir.mkdir()
        fail_manifest = build_fixture(fail_dir, row_mutators={"C": mutate_c})
        mpath3 = self.tmp / "manifest-fail.json"
        mpath3.write_text(json.dumps(fail_manifest), encoding="utf-8")
        bad = subprocess.run([sys.executable, str(EVAL_DIR / "nrc_deadband.py"), "analyze", str(mpath3), "--json"],
                             cwd=str(ROOT), capture_output=True, text=True)
        self.assertEqual(bad.returncode, 1, bad.stderr)
        self.assertEqual(json.loads(bad.stdout)["verdict"], "fail")

    def test_paths_only_cli_builds_manifest_in_memory(self) -> None:
        manifest = build_fixture(self.tmp)
        args = [sys.executable, str(EVAL_DIR / "nrc_deadband.py"), "analyze", "--json"]
        for arm in ("A", "B", "C"):
            args += ["--bench", f"{arm}={manifest['arms'][arm]['bench']}"]
            for log in manifest["arms"][arm]["logs"]:
                args += ["--log", f"{arm}={log}"]
            args += ["--capture", f"{arm}={manifest['captures'][arm]}"]
        for frame in manifest["flicker"][0]["frames"]:
            args += ["--frames", f"C={frame}"]
        proc = subprocess.run(args, cwd=str(ROOT), capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout[-2000:])
        report = json.loads(proc.stdout)
        self.assertEqual(report["verdict"], "pass")
        # Without frameIndices the cadence-boundary ratio is not evaluated, but absolute flicker still is.
        gate = gate_by_id(report, "visual.flicker.C")
        self.assertEqual(gate["status"], "pass")
        self.assertFalse(gate["evidence"]["boundaryEvaluated"])


if __name__ == "__main__":
    unittest.main()
