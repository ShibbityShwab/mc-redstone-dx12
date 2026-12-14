#!/usr/bin/env python3
"""Classify a Redstone Render D3D12 validation sink log against a policy.

The validation sink (``DX12_DEBUG_LAYER=1``) writes one append-only
``dll-diag-validation.log`` with ``[val-session]`` / ``[val-totals]`` /
``[val]`` / ``[val-count]`` lines.  This tool turns that stream into a
deterministic verdict so the factory can gate it without a GPU run:

* every session must be complete (``[val-session] end``),
* ``corruption`` and ``error`` totals must be zero,
* warning ids must be listed in the policy's ``allowedWarnings`` (W2 debt or a documented
  third-party provider class), and an entry with ``descContains`` only covers a message whose
  description names one of those strings — that is how an AMD-DLL-internal warning stays scoped
  to the provider's own resources instead of becoming a blanket id allowance,
* ids in ``ignoreIds`` (live-object reports at process exit, id ``0``) are
  counted but not gated.

``--write-evidence`` emits the small machine-readable summary the unit-tier
``static.validation_log_policy`` factory check reads.  The raw log stays
outside git (it is a build/client artifact); the summary records its size,
sha256 and session classification.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path


SESSION_BEGIN = re.compile(r"\[val-session\] begin(?: pid=(\d+))?")
SESSION_END = re.compile(r"\[val-session\] end(?: pid=(\d+))?")
FINAL = re.compile(
    r"\[val-totals\] final total=(\d+) unique=(\d+) corruption=(\d+) "
    r"error=(\d+) warning=(\d+)"
)
ENTRY = re.compile(
    r"\[val(?:-count)?\] (?:first )?sev=(WARNING|ERROR|CORRUPTION) "
    r"id=(\d+) count=(\d+) desc=(.*)$"
)


def load_policy(path: Path) -> dict:
    data = json.loads(path.read_text(encoding="utf-8"))
    if data.get("schema") != "factory/validation-policy/1":
        raise SystemExit(f"{path}: unexpected policy schema {data.get('schema')!r}")
    allowed = data.get("allowedWarnings")
    if not isinstance(allowed, dict) or "820" not in {str(k) for k in allowed}:
        raise SystemExit(f"{path}: allowedWarnings must document id 820")
    if not data.get("failOnError", True):
        raise SystemExit(f"{path}: failOnError must be true")
    if not data.get("failOnCorruption", True):
        raise SystemExit(f"{path}: failOnCorruption must be true")
    return data


def _new_session(pid: str | None) -> dict:
    return {
        "pid": int(pid) if pid else None,
        "entries": {},
        "ignored": {},
        "totals": None,
        "complete": False,
    }


def _message_key(ident: str, description: str) -> tuple[str, str]:
    """The sink's own dedupe key: the same id can carry several distinct messages.

    The Rust sink dedupes on ``(severity, id, description)``, so id ``0`` arrives once per live
    object (each with its own address in the text) and id ``1008`` once per duplicated resource.
    Keying by the id alone made the per-session counts a max instead of a sum, which then looked
    like unclassified warnings in the ``totals.warning`` reconciliation.
    """
    return (ident, description)


def classify_text(text: str, policy: dict) -> dict:
    """Parse a validation sink log into sessions + a policy verdict."""
    allowed = {str(k): v for k, v in (policy.get("allowedWarnings") or {}).items()}
    ignored = {str(v) for v in (policy.get("ignoreIds") or [])}
    sessions: list[dict] = []
    current: dict | None = None

    for raw in text.splitlines():
        line = raw.rstrip()
        begin = SESSION_BEGIN.search(line)
        if begin:
            if current is not None and not current["complete"]:
                sessions.append(current)  # previous session never ended
            current = _new_session(begin.group(1))
            continue
        if current is None:
            continue
        end = SESSION_END.search(line)
        if end:
            current["complete"] = True
            sessions.append(current)
            current = None
            continue
        final = FINAL.search(line)
        if final:
            current["totals"] = {
                "total": int(final.group(1)),
                "unique": int(final.group(2)),
                "corruption": int(final.group(3)),
                "error": int(final.group(4)),
                "warning": int(final.group(5)),
            }
            continue
        entry = ENTRY.search(line)
        if entry:
            severity, ident, count = entry.group(1), entry.group(2), int(entry.group(3))
            description = entry.group(4).strip()
            key = _message_key(ident, description)
            if ident in ignored:
                current["ignored"][key] = max(current["ignored"].get(key, 0), count)
                continue
            old = current["entries"].get(key)
            if old is None:
                current["entries"][key] = {
                    "severity": severity,
                    "id": ident,
                    "count": count,
                    "desc": description,
                }
            else:
                old["count"] = max(old["count"], count)
    if current is not None:
        sessions.append(current)

    violations: list[str] = []
    warnings: dict[str, int] = {}
    ignored_counts: dict[str, int] = {}
    total_errors = 0
    total_corruption = 0
    rows: list[dict] = []
    for index, session in enumerate(sessions, 1):
        totals = session.get("totals") or {}
        errors = int(totals.get("error", 0))
        corruption = int(totals.get("corruption", 0))
        total_errors += errors
        total_corruption += corruption
        session_warnings: dict[str, int] = {}
        session_ignored: dict[str, int] = {}
        for entry in session["entries"].values():
            ident = entry["id"]
            if entry["severity"] == "WARNING":
                session_warnings[ident] = session_warnings.get(ident, 0) + entry["count"]
                warnings[ident] = warnings.get(ident, 0) + entry["count"]
                if ident not in allowed:
                    violations.append(f"session {index}: warning id={ident} is not documented")
                    continue
                # An allowed id can be scoped to the resource names it may appear for: a warning
                # inside AMD's signed DLL is not a licence for the same id on our resources.
                patterns = allowed[ident].get("descContains") if isinstance(
                    allowed[ident], dict) else None
                if patterns and not any(pattern in entry["desc"] for pattern in patterns):
                    violations.append(
                        f"session {index}: warning id={ident} is documented only for "
                        f"{'/'.join(patterns)}; got: {entry['desc']}"
                    )
            elif entry["severity"] == "ERROR":
                violations.append(f"session {index}: validation ERROR id={ident} present")
            elif entry["severity"] == "CORRUPTION":
                violations.append(f"session {index}: validation CORRUPTION id={ident} present")
        if policy.get("requireCompleteSessions", True) and not session["complete"]:
            violations.append(f"session {index}: incomplete (no [val-session] end)")
        if session["complete"] and session.get("totals") is None:
            violations.append(f"session {index}: no [val-totals] final line")
        if errors:
            violations.append(f"session {index}: error total={errors}")
        if corruption:
            violations.append(f"session {index}: corruption total={corruption}")
        # ``ignoreIds`` entries (id 0 live-object dumps at process exit) are
        # real warning totals but are not gated; subtract them while checking
        # that every remaining warning carried an id we could classify.
        for (ident, _description), count in session["ignored"].items():
            session_ignored[ident] = session_ignored.get(ident, 0) + count
            ignored_counts[ident] = ignored_counts.get(ident, 0) + count
        missing_ids = (int(totals.get("warning", 0)) - sum(session_warnings.values())
                       - sum(session_ignored.values()))
        if session["complete"] and missing_ids > 0:
            violations.append(
                f"session {index}: {missing_ids} warning(s) without a classifiable id"
            )
        rows.append({
            "session": index,
            "pid": session.get("pid"),
            "complete": session["complete"],
            "error": errors,
            "corruption": corruption,
            "warnings": session_warnings,
            "ignored": session_ignored,
        })

    if not sessions:
        violations.append("no [val-session] lines found")
    return {
        "sessions": rows,
        "sessionCount": len(rows),
        "errors": total_errors,
        "corruption": total_corruption,
        "warnings": dict(sorted(warnings.items())),
        "ignoredWarnings": ignored_counts,
        "violations": violations,
        "classification": "pass" if not violations else "fail",
    }


def build_evidence(log_path: Path, result: dict) -> dict:
    raw = log_path.read_bytes()
    mtime = datetime.fromtimestamp(log_path.stat().st_mtime, tz=timezone.utc)
    return {
        "schema": "factory/validation-evidence/1",
        "recordedAt": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "sourceLog": log_path.name,
        "sourceLogBytes": len(raw),
        "sourceLogSha256": hashlib.sha256(raw).hexdigest(),
        "sourceLogMtime": mtime.isoformat().replace("+00:00", "Z"),
        "sessionCount": result["sessionCount"],
        "sessions": result["sessions"],
        "errors": result["errors"],
        "corruption": result["corruption"],
        "warnings": result["warnings"],
        "classification": result["classification"],
        "violations": result["violations"],
        "policy": "renderer/tools/validation/policy.json",
        "note": (
            "Raw dll-diag-validation.log is an ignored machine artifact and is not "
            "committed; this summary preserves its hash and per-session verdict. "
            "The static factory gate re-audits the log when it is present."
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--log", type=Path, required=True, help="validation sink log")
    parser.add_argument("--policy", type=Path,
                        default=Path(__file__).resolve().parent / "policy.json")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--write-evidence", type=Path,
                        help="write the committed evidence summary to this path")
    args = parser.parse_args()

    policy = load_policy(args.policy)
    try:
        text = args.log.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        print(f"cannot read {args.log}: {exc}", file=sys.stderr)
        return 2

    result = classify_text(text, policy)
    if args.write_evidence:
        args.write_evidence.parent.mkdir(parents=True, exist_ok=True)
        args.write_evidence.write_text(
            json.dumps(build_evidence(args.log, result), indent=2) + "\n",
            encoding="utf-8",
        )
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print(f"sessions={result['sessionCount']} errors={result['errors']} "
              f"corruption={result['corruption']} warnings={result['warnings']} "
              f"verdict={result['classification']}")
        for violation in result["violations"]:
            print(f"VIOLATION {violation}")
    return 0 if result["classification"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
