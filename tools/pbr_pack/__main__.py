"""Module entry point for ``python -m tools.pbr_pack``."""

from __future__ import annotations

from .pack import main

if __name__ == "__main__":
    raise SystemExit(main())
