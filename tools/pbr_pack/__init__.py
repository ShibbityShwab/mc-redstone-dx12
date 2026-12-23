"""Redstone PBR resource-pack toolchain.

The package is intentionally importable without Pillow, NumPy or network access so
that the profile contract and cached AI material decisions can be inspected by
lightweight tooling and tests.
"""

__all__ = ["profiles"]
