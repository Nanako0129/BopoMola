#!/usr/bin/env python3
"""The web fonts of the homepage: subsets of Noto Serif CJK TC 2.003 and Noto Sans CJK TC 2.004 (docs/spec/release-and-ci.md §6).

    build_home_fonts.py --serif-dir DIR --sans-dir DIR   writes site/assets/fonts/shanjie-home-*.woff (offline, needs hb-subset 15.1.0)
    build_home_fonts.py --check                          the characters of the page are in the fonts (no other program needed)

tools/home-fonts.json has the characters of each face, besides printable ASCII. The two sans faces have every character of the
page: a button turns bold when it is pressed, so any label can need both. The serif faces have what the page shows in them
(headings and the words of the user-words demo in bold; the story, the introductions and the sentence of the errata chart in
regular). After changing the text of site/index.html or site/proof.js run --check, add what it prints, and new headings or
introductions to the serif faces; build again and raise ?v= in site/proof.css and site/index.html (the files are cached for a year).
"""

from __future__ import annotations

import argparse
import html
import json
import pathlib
import re
import struct
import subprocess
import sys
import tempfile
import zlib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from build_setup_font import HB_SUBSET_VERSION, build_sfnt, parse_cmap_codepoints, sha256_bytes  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent
FONTS = ROOT / "site/assets/fonts"
CHARS = pathlib.Path(__file__).with_name("home-fonts.json")
OTTO = 0x4F54544F
# face: (source file, its SHA-256, the family and style it is given here)
FACES = {
    "serif-regular": ("NotoSerifCJKtc-Regular.otf", "234301038e76e7c35c43113785024700c4e4fe7bdce1d1fbbc42fca7e6683798", "Shanjie Home Serif", "Regular"),
    "serif-bold": ("NotoSerifCJKtc-Bold.otf", "a4441a76dbf56719600c5dcbd5b5e5a068a20944cc41c959487a657133576ee6", "Shanjie Home Serif", "Bold"),
    "sans-regular": ("NotoSansCJKtc-Regular.otf", "dce08bd4fd91aa8aa76ed8fea4b694c2dfb8550f67871e326843212ddbeb88b4", "Shanjie Home Sans", "Regular"),
    "sans-bold": ("NotoSansCJKtc-Bold.otf", "3ee160e5015106e3ec1a394301df54fa9bbbf8a251519984aec5c0abc50840c0", "Shanjie Home Sans", "Bold"),
}


def tables_of(sfnt: bytes) -> dict[str, bytes]:
    version, count = struct.unpack(">IH", sfnt[:6])
    if version != OTTO:
        raise ValueError(f"not an OpenType font with CFF outlines: 0x{version:08X}")
    records = (struct.unpack(">4sIII", sfnt[12 + 16 * i : 28 + 16 * i]) for i in range(count))
    return {tag.decode("ascii"): sfnt[offset : offset + length] for tag, _, offset, length in records}


def names_of(table: bytes) -> dict[int, str]:
    """The Windows English strings of a `name` table."""
    count, start = struct.unpack(">HH", table[2:6])
    found = {}
    for i in range(count):
        platform, _, language, name, length, offset = struct.unpack(">6H", table[6 + 12 * i : 18 + 12 * i])
        if platform == 3 and language == 0x409:
            found[name] = table[start + offset : start + offset + length].decode("utf-16-be")
    return found


def name_table(upstream: dict[int, str], source: str, family: str, style: str) -> bytes:
    """The copyright, version and licence of the source under a name of our own (OFL 1.1, condition 3)."""
    texts = {
        0: upstream[0],
        1: family,
        2: style,
        3: f"{family} {style}; subset of {source.removesuffix('.otf')}",
        4: f"{family} {style}",
        5: upstream[5],
        6: f"{family.replace(' ', '')}-{style}",
        13: upstream[13],
        14: upstream[14],
    }
    records, strings = b"", b""
    for name, text in sorted(texts.items()):
        data = text.encode("utf-16-be")
        records += struct.pack(">6H", 3, 1, 0x409, name, len(data), len(strings))
        strings += data
    return struct.pack(">HHH", 0, len(texts), 6 + len(records)) + records + strings


def woff(sfnt: bytes) -> bytes:
    """WOFF 1.0: each table compressed, in the order of the directory."""
    count = struct.unpack(">H", sfnt[4:6])[0]
    entries, body, offset = b"", b"", 44 + 20 * count
    for i in range(count):
        tag, checksum, start, length = struct.unpack(">4sIII", sfnt[12 + 16 * i : 28 + 16 * i])
        data = sfnt[start : start + length]
        data = min(zlib.compress(data, 9), data, key=len)
        entries += struct.pack(">4sIIII", tag, offset, len(data), length, checksum)
        data += bytes(-len(data) % 4)
        body, offset = body + data, offset + len(data)
    return struct.pack(">4sIIHHIHHIIIII", b"wOFF", OTTO, offset, count, 0, len(sfnt), 1, 0, 0, 0, 0, 0, 0) + entries + body


def codepoints_of(font: bytes) -> set[int]:
    count = struct.unpack(">H", font[12:14])[0]
    for i in range(count):
        tag, offset, packed, length, _ = struct.unpack(">4sIIII", font[44 + 20 * i : 64 + 20 * i])
        if tag == b"cmap":
            data = font[offset : offset + packed]
            return set(parse_cmap_codepoints(zlib.decompress(data) if packed < length else data))
    raise ValueError("no cmap")


def characters() -> dict[str, str]:
    ascii_ = "".join(map(chr, range(0x20, 0x7F)))
    return {face: "".join(sorted(set(text + ascii_))) for face, text in json.loads(CHARS.read_text(encoding="utf-8")).items()}


def build(face: str, folder: pathlib.Path, text: str) -> bytes:
    source, digest, family, style = FACES[face]
    data = (folder / source).read_bytes()
    if sha256_bytes(data) != digest:
        raise SystemExit(f"{folder / source}: not the file this was written for (SHA-256 {digest})")
    with tempfile.TemporaryDirectory() as tmp:
        out = pathlib.Path(tmp) / "subset.otf"
        codes = ",".join(f"{ord(c):X}" for c in text)
        features = "--layout-features=vert,vrt2,kern,vkrn,locl,ccmp"  # the story and the three proofs are set vertically
        subprocess.run(["hb-subset", folder / source, f"--unicodes={codes}", features, "--no-hinting", "--desubroutinize", f"--output-file={out}"], check=True)
        tables = tables_of(out.read_bytes())
    upstream = names_of(tables_of(data)["name"])
    tables["name"] = name_table(upstream, source, family, style)
    return woff(build_sfnt(OTTO, tables))


def check() -> list[str]:
    errors = []
    for face, text in characters().items():
        missing = {ord(c) for c in text} - codepoints_of((FONTS / f"shanjie-home-{face}.woff").read_bytes())
        if missing:
            errors.append(f"shanjie-home-{face}.woff does not have {''.join(map(chr, sorted(missing)))}: build it again")
    page = (ROOT / "site/index.html").read_text(encoding="utf-8").partition("<body>")[2]
    script = re.sub(r"/\*.*?\*/", "", (ROOT / "site/proof.js").read_text(encoding="utf-8"), flags=re.S)
    shown = set(html.unescape(re.sub(r"<!--.*?-->", "", page, flags=re.S)) + script)
    shown = {c for c in shown if c > "\x7e"}
    faces = characters()
    for face in ("sans-regular", "sans-bold"):
        if missing := shown - set(faces[face]):
            errors.append(f"in the page and not in {face} of {CHARS.name}: {''.join(sorted(missing))}")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--serif-dir", type=pathlib.Path)
    parser.add_argument("--sans-dir", type=pathlib.Path)
    args = parser.parse_args()
    if not args.check:
        if not (args.serif_dir and args.sans_dir):
            parser.error("--serif-dir and --sans-dir, or --check")
        version = subprocess.run(["hb-subset", "--version"], check=True, capture_output=True, text=True).stdout.splitlines()[0]
        if HB_SUBSET_VERSION not in version:
            raise SystemExit(f"hb-subset {HB_SUBSET_VERSION} is needed for the same bytes, this is {version}")
        for face, text in characters().items():
            data = build(face, args.serif_dir if face.startswith("serif") else args.sans_dir, text)
            (FONTS / f"shanjie-home-{face}.woff").write_bytes(data)
            print(f"shanjie-home-{face}.woff {len(text)} characters {len(data)} bytes {sha256_bytes(data)}")
    for error in (errors := check()):
        print(error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
