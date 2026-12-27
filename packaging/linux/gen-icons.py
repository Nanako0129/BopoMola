#!/usr/bin/env python3
"""Generator and checker of the Linux app icon (docs/spec/linux.md §9): packaging/linux/icons/hicolor/<n>x<n>/apps/bopomola.png.

The Linux source tarball leaves site/ out, so the packages cannot read the official icon PNGs (site/assets/shanjie-icon-{64,128,256}.png)
and the hicolor sizes are committed files made from them:
  - 64, 128, 256: byte copies of the official PNGs.
  - 16, 22, 24, 32, 48: scaled with the Lanczos-3 code of scripts/windows/gen-icon.py, from the same source per size as shanjie.ico.

  gen-icons.py            write the files
  gen-icons.py --check    exit 1 unless the folder holds exactly these files and each one has the generated pixels

--check compares decoded pixels, not bytes, for the scaled sizes: zlib builds compress the same pixels to different bytes.
Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import importlib.util
import struct
import sys
import zlib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
NAME = "bopomola.png"
COPIED = (64, 128, 256)
# size -> source size, as build_ico in gen-icon.py picks them; 22 (the usual panel size of KDE and GTK trays) takes the source of 24.
SCALED = {16: 64, 22: 128, 24: 128, 32: 64, 48: 128}


def load_gen_icon():
    spec = importlib.util.spec_from_file_location("gen_icon", REPO / "scripts" / "windows" / "gen-icon.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def encode_rgba_png(size: int, rows: list[bytearray]) -> bytes:
    def chunk(ctype: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + ctype + body + struct.pack(">I", zlib.crc32(ctype + body))

    raw = b"".join(b"\x00" + bytes(r) for r in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def rel(size: int) -> str:
    return f"{size}x{size}/apps/{NAME}"


def check(gi, out: Path, copies: dict[int, bytes], scaled: dict[int, list[bytearray]]) -> list[str]:
    errors = []
    want = {rel(s) for s in (*copies, *scaled)}
    have = {p.relative_to(out).as_posix() for p in out.rglob("*") if not p.is_dir()}
    errors += [f"missing: {p}" for p in sorted(want - have)] + [f"not generated: {p}" for p in sorted(have - want)]
    for size, data in copies.items():
        if rel(size) in have and (out / rel(size)).read_bytes() != data:
            errors.append(f"{rel(size)}: not a copy of the official PNG")
    for size, rows in scaled.items():
        if rel(size) in have:
            try:
                w, h, got = gi.decode_rgba_png(out / rel(size))
            except (ValueError, struct.error, zlib.error) as e:
                errors.append(f"{rel(size)}: {e}")
                continue
            if (w, h) != (size, size) or got != rows:
                errors.append(f"{rel(size)}: pixels differ from the generated icon")
    return errors


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--assets", type=Path, default=REPO / "site" / "assets")
    ap.add_argument("--out", type=Path, default=REPO / "packaging" / "linux" / "icons" / "hicolor")
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()

    gi = load_gen_icon()
    copies, decoded = {}, {}
    for size in COPIED:
        src = args.assets / f"shanjie-icon-{size}.png"
        decoded[size] = gi.decode_rgba_png(src)
        if decoded[size][:2] != (size, size):
            raise ValueError(f"{src} is {decoded[size][0]}x{decoded[size][1]}")
        copies[size] = src.read_bytes()
    scaled = {size: gi.downsample_rgba(*decoded[src], size) for size, src in SCALED.items()}

    if args.check:
        errors = check(gi, args.out, copies, scaled)
        for e in errors:
            print(f"FAIL: {e}", file=sys.stderr)
        if not errors:
            print(f"OK: {args.out}: {sorted((*copies, *scaled))}")
        return 1 if errors else 0

    for size, data in (*copies.items(), *((s, encode_rgba_png(s, r)) for s, r in scaled.items())):
        path = args.out / rel(size)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    print(f"Wrote {args.out}: {sorted((*copies, *scaled))}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
