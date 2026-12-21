"""Safe scripted demo: short simulated jobs through the real runner (no GPU).

Used by ``POST /api/demo`` and ``python eval/evalctl.py demo``. Every line the
commands print is labelled as simulated; none of them launches a client, a
benchmark or touches the GPU.
"""
from __future__ import annotations

import json
import sys
import uuid
from typing import Any

from . import suites
from .runner import Runner

DEMO_SCENARIOS = ("nightly", "quick")


def _demo_script(title: str, steps: list[tuple[str, float]]) -> str:
    lines = [
        "import json, sys, time",
        "title = " + json.dumps(title),
        "steps = json.loads(" + json.dumps(json.dumps(steps)) + ")",
        "print('[demo] SIMULATED - no GPU, no Minecraft client, no benchmark is running', flush=True)",
        "print('[demo] ' + title, flush=True)",
        "for index, (name, delay) in enumerate(steps, 1):",
        "    time.sleep(delay)",
        "    print(f'[demo] step {index}/{len(steps)}: {name} - simulated ({delay:.1f}s)', flush=True)",
        "print('[demo] finished: simulated job complete', flush=True)",
    ]
    return "\n".join(lines)


def _command_job(job_id: str, title: str, kind: str, steps: list[tuple[str, float]]) -> dict[str, Any]:
    raw = {
        "id": job_id,
        "title": title,
        "kind": kind,
        "type": "command",
        "tags": ["demo", "simulated"],
        "argv": [sys.executable or "python", "-u", "-c", _demo_script(title, steps)],
    }
    return suites.validate_job_spec(raw, where=f"demo job {job_id}", default_tags=["demo", "simulated"])


def demo_specs(scenario: str | None = None) -> list[dict[str, Any]]:
    """Return normalized job specs for a short, safe, clearly-simulated demo run."""
    name = (scenario or "nightly").strip().lower() if isinstance(scenario, str) else "nightly"
    scale = 0.35 if name == "quick" else 1.0
    nonce = uuid.uuid4().hex[:6]

    def scaled(steps: list[tuple[str, float]]) -> list[tuple[str, float]]:
        return [(text, max(0.05, round(delay * scale, 2))) for text, delay in steps]

    perf_steps = scaled(
        [
            ("waiting for the performance lane lock", 0.6),
            ("launch would go through scripts/bench.ps1 -NoBuild (simulated)", 0.7),
            ("warm-up frames 0/300", 0.8),
            ("warm-up frames 150/300", 0.8),
            ("warm-up frames 300/300, fps window open", 0.8),
            ("sampling steady state", 0.7),
            ("releasing the performance lane lock", 0.4),
        ]
    )
    quality_a_steps = scaled(
        [
            ("queued in the quality lane (slot 1/2)", 0.4),
            ("capturing quality pose A", 0.8),
            ("comparing mask coverage", 0.8),
            ("reporting quality delta", 0.6),
        ]
    )
    quality_b_steps = scaled(
        [
            ("queued in the quality lane (slot 2/2)", 0.4),
            ("capturing quality pose B", 0.8),
            ("comparing mask coverage", 0.8),
            ("reporting quality delta", 0.6),
        ]
    )
    parity_steps = scaled(
        [
            ("queued in the quality/parity lane", 0.4),
            ("comparing two parity captures", 0.7),
            ("recording parity verdict", 0.5),
        ]
    )
    correctness_steps = scaled(
        [
            ("queued in the correctness lane", 0.3),
            ("running an offline check", 0.6),
            ("recording correctness verdict", 0.4),
        ]
    )

    specs = [
        _command_job(f"demo-perf-{nonce}", "Demo performance lane (simulated)", "performance", perf_steps),
        _command_job(f"demo-quality-a-{nonce}", "Demo quality A/B - capture A (simulated)", "quality", quality_a_steps),
        _command_job(f"demo-quality-b-{nonce}", "Demo quality A/B - capture B (simulated)", "quality", quality_b_steps),
        _command_job(f"demo-parity-{nonce}", "Demo parity check (simulated)", "parity", parity_steps),
        _command_job(f"demo-correctness-{nonce}", "Demo correctness check (simulated)", "correctness", correctness_steps),
    ]
    return specs


def start_demo(runner: Runner, scenario: str | None = None) -> list[dict[str, Any]]:
    """Queue the demo jobs on ``runner`` and return their records (queued/running)."""
    specs = demo_specs(scenario)
    runner.events.append("info", "runner", f"demo scenario {scenario or 'nightly'} queued ({len(specs)} simulated jobs)")
    return [runner.submit(spec) for spec in specs]
