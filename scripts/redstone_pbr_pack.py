#!/usr/bin/env python3
"""Command-line entry point for the deterministic Redstone PBR pack pipeline.

This wrapper only adjusts ``sys.path`` and imports the standard-library-only
CLI module, so ``--help`` works even when Pillow/NumPy are not installed.
See ``python scripts/redstone_pbr_pack.py --help`` for build/inspect/verify.
"""

from __future__ import annotations

import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.pbr_pack.__main__ import main  # noqa: E402  (sys.path set above)

if __name__ == "__main__":
    raise SystemExit(main())
