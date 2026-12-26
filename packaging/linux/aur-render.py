#!/usr/bin/env python3
"""Strict, zero-secret PKGBUILD renderer & two-stage Arch container verifier for
the official AUR 4-split package `pkgbase=bopomola-bin` (ARCH-PKG-1; F-AUR-01, F-AUR-02, F-AUR-04).

Subcommands:
  render  Pure offline PKGBUILD rendering with strict regex validation (zero 'SKIP', hard-pinned validpgpkeys).
  verify  Renders PKGBUILD, runs two-stage zero-secret Arch container (Phase 1 networked deps + builder ->
          docker commit bopomola-aur-verify:local; Phase 2 --network=none makepkg --printsrcinfo +
          makepkg --nodeps + real pacman -U without --nodeps + whitelist + official vs -bin conflict/replace
          + tamper negatives), and emits canonical aur-sums.sha256 covering PKGBUILD and .SRCINFO.
"""

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile


EXPECTED_PROD_PGP_FPR = "4B8BB98026FF13EF7843713890B6CBC9051F9E24"
PROD_VERSION_RE = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
TEST_VERSION_RE = re.compile(
    r"^(?:(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
    r"|0~git[0-9]{8}\.[0-9a-f]{7,}"
    r"|[0-9][0-9.]*~git[0-9]{8}\.[0-9a-f]{7,})$"
)
DATA_VERSION_RE = re.compile(r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$")
DATA_ABI_RE = re.compile(r"^[1-9][0-9]*$")
DATA_FLOOR_RE = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
FPR40_RE = re.compile(r"^[0-9A-F]{40}$")
ARCH_IMAGE_PIN_RE = re.compile(r"^archlinux:base@sha256:[0-9a-f]{64}$")
SUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  (.+)$")


class AurRenderError(ValueError):
    pass


def fail(msg: str) -> None:
    sys.stderr.write(f"error: {msg}\n")
    sys.exit(1)


def sha256_file(path: pathlib.Path) -> str:
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise AurRenderError(f"expected regular non-symlink file: {path}")
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def read_repo_data_version(here: pathlib.Path) -> str:
    for line in (here / "data-version").read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s and not s.startswith("#"):
            v = s.split()[0]
            if not DATA_VERSION_RE.fullmatch(v):
                raise AurRenderError(f"packaging/linux/data-version is invalid: {v!r}")
            return v
    raise AurRenderError("packaging/linux/data-version is empty")


def read_repo_data_abi(here: pathlib.Path) -> tuple[str, str]:
    for line in (here / "data-abi").read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s and not s.startswith("#"):
            parts = s.split()
            abi = parts[0]
            if not DATA_ABI_RE.fullmatch(abi):
                raise AurRenderError(f"packaging/linux/data-abi ABI invalid: {abi!r}")
            floor = parts[1] if len(parts) >= 2 else ""
            if int(abi) >= 2:
                if not re.fullmatch(r"^[0-9][0-9.]*~$", floor):
                    raise AurRenderError(f"packaging/linux/data-abi floor invalid: {floor!r}")
            return abi, floor
    raise AurRenderError("packaging/linux/data-abi is empty")


def resolve_data_floor(version: str, abi: str, abi_floor: str) -> str:
    if int(abi) < 2:
        return ""
    raw = "0.0.0~" if version == "0.0.0" else abi_floor
    stripped = raw[:-1] if raw.endswith("~") else raw
    if not DATA_FLOOR_RE.fullmatch(stripped):
        raise AurRenderError(f"invalid stripped data floor {stripped!r} from {raw!r}")
    return stripped


def validate_inputs(
    *,
    version: str,
    data_version: str,
    data_abi: str,
    data_floor: str,
    validpgpkeys: str,
    sums_sha256: str,
    sums_asc_sha256: str,
    data_pkg_sha256: str,
    x86_64_tar_sha256: str,
    aarch64_tar_sha256: str,
    test_keyring: bool,
) -> None:
    ver_re = TEST_VERSION_RE if test_keyring else PROD_VERSION_RE
    if not ver_re.fullmatch(version):
        raise AurRenderError(f"invalid version {version!r} for test_keyring={test_keyring}")
    if not DATA_VERSION_RE.fullmatch(data_version):
        raise AurRenderError(f"invalid data_version {data_version!r}")
    if not DATA_ABI_RE.fullmatch(data_abi):
        raise AurRenderError(f"invalid data_abi {data_abi!r}")
    if int(data_abi) >= 2:
        if not DATA_FLOOR_RE.fullmatch(data_floor):
            raise AurRenderError(f"invalid data_floor {data_floor!r} (must be stripped M.m.p without '~')")
    elif data_floor != "":
        raise AurRenderError(f"unexpected data_floor {data_floor!r} for data_abi={data_abi}")

    if not FPR40_RE.fullmatch(validpgpkeys):
        raise AurRenderError(f"invalid validpgpkeys fingerprint {validpgpkeys!r}")
    if not test_keyring and validpgpkeys != EXPECTED_PROD_PGP_FPR:
        raise AurRenderError(
            f"production validpgpkeys must be pinned to {EXPECTED_PROD_PGP_FPR}, got {validpgpkeys!r}"
        )

    for label, digest in (
        ("sums_sha256", sums_sha256),
        ("sums_asc_sha256", sums_asc_sha256),
        ("data_pkg_sha256", data_pkg_sha256),
        ("x86_64_tar_sha256", x86_64_tar_sha256),
        ("aarch64_tar_sha256", aarch64_tar_sha256),
    ):
        if not HEX64_RE.fullmatch(digest):
            raise AurRenderError(f"{label} must be 64 lowercase hex digits (zero 'SKIP'), got {digest!r}")


def render_pkgbuild(
    *,
    version: str,
    data_version: str,
    data_abi: str,
    data_floor: str,
    validpgpkeys: str,
    sums_sha256: str,
    sums_asc_sha256: str,
    data_pkg_sha256: str,
    x86_64_tar_sha256: str,
    aarch64_tar_sha256: str,
    test_keyring: bool = False,
) -> str:
    validate_inputs(
        version=version,
        data_version=data_version,
        data_abi=data_abi,
        data_floor=data_floor,
        validpgpkeys=validpgpkeys,
        sums_sha256=sums_sha256,
        sums_asc_sha256=sums_asc_sha256,
        data_pkg_sha256=data_pkg_sha256,
        x86_64_tar_sha256=x86_64_tar_sha256,
        aarch64_tar_sha256=aarch64_tar_sha256,
        test_keyring=test_keyring,
    )

    if int(data_abi) >= 2:
        floor_decl = f"_data_floor={data_floor}\n"
        data_conflicts = "  conflicts=('bopomola-data' \"bopomola-engine<${_data_floor}\")"
    else:
        floor_decl = ""
        data_conflicts = "  conflicts=('bopomola-data')"

    pkgbuild = f"""# Maintainer: BopoMola maintainers <noreply@bopomola.dev>
pkgbase=bopomola-bin
pkgname=('bopomola-engine-bin' 'bopomola-settings-bin' 'bopomola-fcitx5-bin' 'bopomola-data-bin')
pkgver={version}
pkgrel=1
_dataver={data_version}
_data_abi={data_abi}
{floor_decl}arch=('x86_64' 'aarch64')
url='https://bopomola.dev'
options=(!strip !debug !lto)
validpgpkeys=('{validpgpkeys}')
source=(
  "https://github.com/Nanako0129/BopoMola/releases/download/v${{pkgver}}/bopomola-linux-${{pkgver}}-SHA256SUMS"
  "https://github.com/Nanako0129/BopoMola/releases/download/v${{pkgver}}/bopomola-linux-${{pkgver}}-SHA256SUMS.asc"
  "https://github.com/Nanako0129/BopoMola/releases/download/v${{pkgver}}/bopomola-data-${{_dataver}}-1-any.pkg.tar.zst"
)
source_x86_64=(
  "https://github.com/Nanako0129/BopoMola/releases/download/v${{pkgver}}/bopomola-${{pkgver}}-linux-archlinux-x86_64.tar.gz"
)
source_aarch64=(
  "https://github.com/Nanako0129/BopoMola/releases/download/v${{pkgver}}/bopomola-${{pkgver}}-linux-archlinux-aarch64.tar.gz"
)
noextract=(
  "bopomola-data-${{_dataver}}-1-any.pkg.tar.zst"
  "bopomola-${{pkgver}}-linux-archlinux-x86_64.tar.gz"
  "bopomola-${{pkgver}}-linux-archlinux-aarch64.tar.gz"
)
sha256sums=(
  '{sums_sha256}'
  '{sums_asc_sha256}'
  '{data_pkg_sha256}'
)
sha256sums_x86_64=(
  '{x86_64_tar_sha256}'
)
sha256sums_aarch64=(
  '{aarch64_tar_sha256}'
)

prepare() {{
  cd "$srcdir"
  local _tarball="bopomola-${{pkgver}}-linux-archlinux-${{CARCH}}.tar.gz"
  local _data_pkg="bopomola-data-${{_dataver}}-1-any.pkg.tar.zst"
  local _outer_sums="bopomola-linux-${{pkgver}}-SHA256SUMS"
  local _filtered="$srcdir/.bopomola-outer.sha256"

  awk -v t="$_tarball" -v d="$_data_pkg" '
    $0 ~ /^[0-9a-f]{{64}}  / {{
      f = substr($0, 67)
      if (f == t || f == d) print $0
    }}
  ' "$_outer_sums" > "$_filtered"

  if [ "$(wc -l < "$_filtered")" -ne 2 ]; then
    echo "error: expected exactly 2 matching entries in $_outer_sums for $_tarball and $_data_pkg" >&2
    return 1
  fi
  sha256sum -c --strict "$_filtered"

  rm -rf "$srcdir/bundle"
  mkdir -p "$srcdir/bundle"
  bsdtar -xf "$_tarball" -C "$srcdir/bundle"

  local _inner="$srcdir/bundle/bopomola-${{pkgver}}-linux-archlinux-${{CARCH}}"
  local _inner_want
  _inner_want="$(printf '%s\\n' \\
    "bopomola-engine-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst" \\
    "bopomola-fcitx5-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst" \\
    "bopomola-settings-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst")"
  local _inner_got
  _inner_got="$(awk '$0 ~ /^[0-9a-f]{{64}}  / {{ print substr($0, 67) }}' "$_inner/SHA256SUMS" | LC_ALL=C sort)"
  if [ "$_inner_got" != "$_inner_want" ]; then
    echo "error: inner SHA256SUMS package list mismatch in $_tarball" >&2
    return 1
  fi
  (cd "$_inner" && sha256sum -c --strict SHA256SUMS)
}}

_extract_pkg() {{
  local _pkg="$1"
  if bsdtar -tf "$_pkg" | grep -Eq '^(\\./)?\\.INSTALL$'; then
    echo "error: unexpected .INSTALL scriptlet in $_pkg" >&2
    return 1
  fi
  bsdtar -xpf "$_pkg" -C "$pkgdir" \\
    --exclude='.PKGINFO' --exclude='./.PKGINFO' \\
    --exclude='.MTREE' --exclude='./.MTREE' \\
    --exclude='.BUILDINFO' --exclude='./.BUILDINFO' \\
    --exclude='.INSTALL' --exclude='./.INSTALL'
  if [ -e "$pkgdir/.PKGINFO" ] || [ -e "$pkgdir/.MTREE" ] || [ -e "$pkgdir/.BUILDINFO" ] || [ -e "$pkgdir/.INSTALL" ]; then
    echo "error: package metadata dotfile leaked into $pkgdir" >&2
    return 1
  fi
}}

package_bopomola-engine-bin() {{
  pkgdesc='BopoMola Zhuyin input method engine for IBus (prebuilt binary)'
  license=('Apache-2.0 AND MIT AND Unicode-3.0')
  depends=("bopomola-data-abi-${{_data_abi}}" 'glibc' 'gcc-libs' 'hicolor-icon-theme')
  optdepends=(
    'ibus: IBus input method integration'
    'bopomola-settings: graphical settings application'
  )
  provides=("bopomola-engine=${{pkgver}}-${{pkgrel}}")
  conflicts=('bopomola-engine')
  _extract_pkg "$srcdir/bundle/bopomola-${{pkgver}}-linux-archlinux-${{CARCH}}/bopomola-engine-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst"
}}

package_bopomola-settings-bin() {{
  pkgdesc='Settings application for the BopoMola Zhuyin input method (prebuilt binary)'
  license=('Apache-2.0 AND MIT AND Unicode-3.0')
  depends=("bopomola-engine=${{pkgver}}-${{pkgrel}}" 'glibc' 'gcc-libs' 'glib2' 'gtk4' 'libadwaita')
  provides=("bopomola-settings=${{pkgver}}-${{pkgrel}}")
  conflicts=('bopomola-settings')
  _extract_pkg "$srcdir/bundle/bopomola-${{pkgver}}-linux-archlinux-${{CARCH}}/bopomola-settings-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst"
}}

package_bopomola-fcitx5-bin() {{
  pkgdesc='Fcitx5 addon for the BopoMola Zhuyin input method (prebuilt binary)'
  license=('Apache-2.0 AND (MIT OR Apache-2.0)')
  depends=("bopomola-engine=${{pkgver}}-${{pkgrel}}" 'fcitx5' 'glibc' 'gcc-libs')
  provides=("bopomola-fcitx5=${{pkgver}}-${{pkgrel}}")
  conflicts=('bopomola-fcitx5')
  _extract_pkg "$srcdir/bundle/bopomola-${{pkgver}}-linux-archlinux-${{CARCH}}/bopomola-fcitx5-${{pkgver}}-1-${{CARCH}}.pkg.tar.zst"
}}

package_bopomola-data-bin() {{
  pkgdesc='BopoMola Zhuyin input method data (language models and lexicon, prebuilt)'
  arch=('any')
  license=('CC-BY-SA-4.0 AND MIT AND BSD-3-Clause AND CC0-1.0 AND CC-BY-3.0 AND CC-BY-4.0 AND CC-BY-ND-3.0 AND Apache-2.0')
  depends=()
  provides=("bopomola-data=${{_dataver}}-${{pkgrel}}" "bopomola-data-abi-${{_data_abi}}")
{data_conflicts}
  _extract_pkg "$srcdir/bopomola-data-${{_dataver}}-1-any.pkg.tar.zst"
}}
"""
    if "'SKIP'" in pkgbuild or '"SKIP"' in pkgbuild or "\r" in pkgbuild or "\x00" in pkgbuild:
        raise AurRenderError("rendered PKGBUILD failed hygiene check (SKIP/CR/NUL forbidden)")
    return pkgbuild


def check_pkgbuild_bash_syntax(pkgbuild_text: str) -> None:
    proc = subprocess.run(["bash", "-n"], input=pkgbuild_text, text=True, capture_output=True, check=False)
    if proc.returncode != 0:
        raise AurRenderError(f"rendered PKGBUILD failed bash -n: {proc.stderr.strip()}")


def read_release_dir_digests(
    release_dir: pathlib.Path, version: str, data_version: str
) -> dict[str, str]:
    sums_name = f"bopomola-linux-{version}-SHA256SUMS"
    asc_name = f"{sums_name}.asc"
    data_name = f"bopomola-data-{data_version}-1-any.pkg.tar.zst"
    x64_name = f"bopomola-{version}-linux-archlinux-x86_64.tar.gz"
    arm_name = f"bopomola-{version}-linux-archlinux-aarch64.tar.gz"

    digests = {
        "sums_sha256": sha256_file(release_dir / sums_name),
        "sums_asc_sha256": sha256_file(release_dir / asc_name),
        "data_pkg_sha256": sha256_file(release_dir / data_name),
        "x86_64_tar_sha256": sha256_file(release_dir / x64_name),
        "aarch64_tar_sha256": sha256_file(release_dir / arm_name),
    }

    # Cross-check disk digests against bopomola-linux-<version>-SHA256SUMS.
    outer_map: dict[str, str] = {}
    for line in (release_dir / sums_name).read_text(encoding="ascii").splitlines():
        m = SUM_LINE_RE.fullmatch(line)
        if not m:
            raise AurRenderError(f"malformed line in {sums_name}: {line!r}")
        outer_map[m.group(2)] = m.group(1)

    for key, fname in (
        ("data_pkg_sha256", data_name),
        ("x86_64_tar_sha256", x64_name),
        ("aarch64_tar_sha256", arm_name),
    ):
        if outer_map.get(fname) != digests[key]:
            raise AurRenderError(
                f"{sums_name} hash mismatch for {fname}: listed={outer_map.get(fname)!r} != disk={digests[key]!r}"
            )
    return digests


def load_arch_base_image(here: pathlib.Path) -> str:
    distros = json.loads((here / "distros.json").read_text(encoding="utf-8"))
    matches = [c for c in distros if c.get("distro") == "archlinux" and c.get("fmt") == "pkg"]
    if len(matches) != 1:
        raise AurRenderError(f"expected 1 archlinux pkg entry in distros.json, found {len(matches)}")
    img = str(matches[0].get("image_x86_64", ""))
    if not ARCH_IMAGE_PIN_RE.fullmatch(img):
        raise AurRenderError(f"archlinux image_x86_64 is not a pinned archlinux:base@sha256:<digest>: {img!r}")
    return img


def validate_srcinfo(srcinfo_text: str, version: str, validpgpkeys: str) -> None:
    if "\r" in srcinfo_text or "\x00" in srcinfo_text:
        raise AurRenderError(".SRCINFO must be LF-only without CR or NUL")
    if not srcinfo_text.endswith("\n"):
        raise AurRenderError(".SRCINFO must end with LF")
    if "SKIP" in srcinfo_text:
        raise AurRenderError(".SRCINFO must not contain SKIP")

    lines = [l.strip() for l in srcinfo_text.splitlines() if l.strip()]
    for required in (
        "pkgbase = bopomola-bin",
        f"pkgver = {version}",
        "pkgrel = 1",
        f"validpgpkeys = {validpgpkeys}",
        "pkgname = bopomola-engine-bin",
        "pkgname = bopomola-settings-bin",
        "pkgname = bopomola-fcitx5-bin",
        "pkgname = bopomola-data-bin",
    ):
        if required not in lines:
            raise AurRenderError(f".SRCINFO missing required line: {required!r}")

    # Verify bopomola-data-bin specifically overrides arch = any
    data_idx = lines.index("pkgname = bopomola-data-bin")
    data_section = lines[data_idx + 1 :]
    next_pkg = next((i for i, l in enumerate(data_section) if l.startswith("pkgname = ")), len(data_section))
    if "arch = any" not in data_section[:next_pkg]:
        raise AurRenderError(".SRCINFO bopomola-data-bin section missing 'arch = any'")


def cmd_render(here: pathlib.Path, args: argparse.Namespace) -> None:
    repo_dv = read_repo_data_version(here)
    if args.data_version != repo_dv:
        raise AurRenderError(f"data-version {args.data_version!r} != packaging/linux/data-version ({repo_dv!r})")
    repo_abi, repo_abi_floor = read_repo_data_abi(here)
    if args.data_abi and args.data_abi != repo_abi:
        raise AurRenderError(f"data-abi {args.data_abi!r} != packaging/linux/data-abi ({repo_abi!r})")
    data_abi = args.data_abi or repo_abi
    data_floor = args.data_floor if args.data_floor is not None else resolve_data_floor(args.version, data_abi, repo_abi_floor)
    validpgpkeys = args.validpgpkeys or EXPECTED_PROD_PGP_FPR

    if args.release_dir:
        digests = read_release_dir_digests(pathlib.Path(args.release_dir), args.version, args.data_version)
    else:
        digests = {
            "sums_sha256": args.sums_sha256 or "",
            "sums_asc_sha256": args.sums_asc_sha256 or "",
            "data_pkg_sha256": args.data_pkg_sha256 or "",
            "x86_64_tar_sha256": args.x86_64_tar_sha256 or "",
            "aarch64_tar_sha256": args.aarch64_tar_sha256 or "",
        }

    text = render_pkgbuild(
        version=args.version,
        data_version=args.data_version,
        data_abi=data_abi,
        data_floor=data_floor,
        validpgpkeys=validpgpkeys,
        test_keyring=args.test_keyring,
        **digests,
    )
    check_pkgbuild_bash_syntax(text)

    if args.out:
        out_p = pathlib.Path(args.out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(text, encoding="utf-8", newline="\n")
        os.chmod(out_p, 0o644)
    else:
        sys.stdout.write(text)


def cmd_verify(here: pathlib.Path, args: argparse.Namespace) -> None:
    repo_dv = read_repo_data_version(here)
    if args.data_version != repo_dv:
        raise AurRenderError(f"data-version {args.data_version!r} != packaging/linux/data-version ({repo_dv!r})")
    data_abi, abi_floor = read_repo_data_abi(here)
    data_floor = resolve_data_floor(args.version, data_abi, abi_floor)
    validpgpkeys = args.validpgpkeys or EXPECTED_PROD_PGP_FPR
    arch_image = load_arch_base_image(here)

    release_dir = pathlib.Path(args.release_dir).resolve()
    repo_dir = pathlib.Path(args.repo_dir).resolve()
    keyring_asc = pathlib.Path(args.expected_keyring).resolve()
    out_dir = pathlib.Path(args.out_dir).resolve()

    if not keyring_asc.is_file() or keyring_asc.is_symlink():
        raise AurRenderError(f"expected keyring missing or not regular: {keyring_asc}")
    if not (repo_dir / "arch" / "x86_64").is_dir():
        raise AurRenderError(f"missing Arch x86_64 repo directory in {repo_dir}")

    digests = read_release_dir_digests(release_dir, args.version, args.data_version)
    pkgbuild_text = render_pkgbuild(
        version=args.version,
        data_version=args.data_version,
        data_abi=data_abi,
        data_floor=data_floor,
        validpgpkeys=validpgpkeys,
        test_keyring=args.test_keyring,
        **digests,
    )
    check_pkgbuild_bash_syntax(pkgbuild_text)

    docker_bin = shutil.which("docker")
    if not docker_bin:
        raise AurRenderError("docker is required for two-stage AUR verification")
    clean_env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("LINUX_GPG_", "R2_", "AUR_", "HOMEBREW_", "SPARKLE_", "WIN_SIGN_"))
    }

    local_img = "bopomola-aur-verify:local"
    p1_name = f"bopomola-aur-p1-{os.getpid()}"

    with tempfile.TemporaryDirectory(prefix="aur-verify-") as tmp:
        tp = pathlib.Path(tmp)
        os.chmod(tp, 0o755)
        work_out = tp / "out"
        exp_dir = tp / "expected"
        work_out.mkdir(mode=0o777)
        os.chmod(work_out, 0o777)
        exp_dir.mkdir(mode=0o755)

        (tp / "PKGBUILD").write_text(pkgbuild_text, encoding="utf-8", newline="\n")
        os.chmod(tp / "PKGBUILD", 0o644)
        shutil.copyfile(keyring_asc, tp / "expected-keyring.asc")
        os.chmod(tp / "expected-keyring.asc", 0o644)

        for pkg_name in ("bopomola-engine", "bopomola-settings", "bopomola-fcitx5", "bopomola-data"):
            exp_proc = subprocess.run(
                ["bash", str(here / "build.sh"), "expected", "pkg", pkg_name],
                env=clean_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if exp_proc.returncode != 0:
                raise AurRenderError(f"build.sh expected pkg {pkg_name} failed: {exp_proc.stderr.strip()}")
            (exp_dir / f"{pkg_name}.txt").write_text(exp_proc.stdout, encoding="utf-8", newline="\n")
            os.chmod(exp_dir / f"{pkg_name}.txt", 0o644)

        phase1_script = """
set -euo pipefail
. /etc/os-release
[ "${ID:-}" = "arch" ] || { echo "error: expected Arch x86_64 container, got ID=${ID:-}" >&2; exit 1; }
cat > /etc/pacman.d/mirrorlist <<'EOF'
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch
Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch
EOF
pacman-key --init
pacman-key --populate archlinux
if awk '!/^[[:space:]]*#/ && /(^|[^A-Za-z0-9_])(Never|TrustAll)([^A-Za-z0-9_]|$)/' /etc/pacman.conf | grep -q .; then
  echo "error: /etc/pacman.conf contains Never or TrustAll" >&2; exit 1
fi
sig_out="$(pacman-conf SigLevel)"
if grep -Eq 'Never|TrustAll' <<< "$sig_out" || ! grep -qxF 'PackageRequired' <<< "$sig_out" || ! grep -qxF 'PackageTrustedOnly' <<< "$sig_out"; then
  echo "error: global pacman-conf SigLevel failed check: $sig_out" >&2; exit 1
fi
pacman -Syu --noconfirm --needed fakeroot binutils gtk4 libadwaita fcitx5 zstd gnupg gawk diffutils findutils
id builder >/dev/null 2>&1 || useradd -m -s /bin/bash builder
rm -f /etc/sudoers.d/builder /etc/sudoers.d/99-builder
if [ -f /etc/sudoers ] && grep -Eq '^[[:space:]]*builder[[:space:]]' /etc/sudoers; then
  echo "error: builder must not have sudoers privileges" >&2; exit 1
fi
if [ -d /etc/sudoers.d ] && grep -rqE '^[[:space:]]*builder[[:space:]]' /etc/sudoers.d 2>/dev/null; then
  echo "error: builder must not appear in /etc/sudoers.d" >&2; exit 1
fi
echo "AUR Phase 1 container ready"
"""

        phase2_script = f"""
set -euo pipefail
export LC_ALL=C.UTF-8
export TZ=UTC

# Prove Phase 2 has zero network access.
if err="$(timeout 5 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' 2>&1)"; then
  echo "error: Phase 2 container unexpectedly reached network" >&2; exit 1
fi
case "$err" in
  *"Network is unreachable"* | *"Connection refused"*) ;;
  *) echo "error: unexpected offline probe output: $err" >&2; exit 1 ;;
esac

cat /etc/makepkg.conf > /tmp/makepkg.conf
cat >> /tmp/makepkg.conf <<'EOF'
PACKAGER="BopoMola CI <noreply@bopomola.dev>"
PKGEXT='.pkg.tar.zst'
OPTIONS=(!strip !docs !libtool !staticlibs emptydirs !zipman purge !debug !lto)
BUILDENV=(!distcc !color !ccache !check !sign)
COMPRESSZST=(zstd -c -T1 -)
EOF
chmod 0644 /tmp/makepkg.conf

# Also trust the expected public key in pacman's keyring so pacman -U verifies official .pkg.tar.zst.sig during F-AUR-04 replacement tests.
pacman-key --add /work/expected-keyring.asc
pacman-key --lsign-key "{validpgpkeys}"

# Import expected public keyring for builder's makepkg validpgpkeys check.
# Copy release inputs out of the read-only /release bind mount into a builder-writable SRCDEST
# because makepkg checks SRCDEST writability before reusing pre-staged files.
mkdir -p /home/builder/.gnupg /home/builder/aur-src /home/builder/aur-build /home/builder/aur-pkgdest
chmod 0700 /home/builder/.gnupg
cp /release/* /home/builder/aur-src/
cp /work/PKGBUILD /home/builder/aur-build/PKGBUILD
chown -R builder:builder /home/builder/.gnupg /home/builder/aur-src /home/builder/aur-build /home/builder/aur-pkgdest

runuser -u builder -- env -i HOME=/home/builder USER=builder LOGNAME=builder \
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 TZ=UTC \
  gpg --batch --no-tty --import /work/expected-keyring.asc

# Generate real .SRCINFO via makepkg --printsrcinfo and build all 4 split packages offline.
runuser -u builder -- env -i HOME=/home/builder USER=builder LOGNAME=builder \
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 TZ=UTC \
  SRCDEST=/home/builder/aur-src PKGDEST=/home/builder/aur-pkgdest \
  bash -c 'set -euo pipefail; cd /home/builder/aur-build; makepkg --config /tmp/makepkg.conf --printsrcinfo > /work/out/.SRCINFO; makepkg --config /tmp/makepkg.conf --nodeps'
chmod 0644 /work/out/.SRCINFO

# Verify exact 4 built -bin packages and zero .INSTALL / leaked metadata dotfiles.
want_built="$(printf '%s\\n' \
  "bopomola-data-bin-{args.version}-1-any.pkg.tar.zst" \
  "bopomola-engine-bin-{args.version}-1-x86_64.pkg.tar.zst" \
  "bopomola-fcitx5-bin-{args.version}-1-x86_64.pkg.tar.zst" \
  "bopomola-settings-bin-{args.version}-1-x86_64.pkg.tar.zst")"
got_built="$(cd /home/builder/aur-pkgdest && ls -1 *.pkg.tar.zst | LC_ALL=C sort)"
[ "$got_built" = "$want_built" ] || {{ echo "error: built AUR packages mismatch:\\n$got_built" >&2; exit 1; }}

for pf in /home/builder/aur-pkgdest/*.pkg.tar.zst; do
  meta="$(bsdtar -tf "$pf" | grep '^\\.' | LC_ALL=C sort)"
  want_meta="$(printf '%s\\n' .BUILDINFO .MTREE .PKGINFO)"
  [ "$meta" = "$want_meta" ] || {{ echo "error: unexpected dotfiles in $pf:\\n$meta" >&2; exit 1; }}
done

# Real pacman -U WITHOUT --nodeps to prove runtime dependencies & provides parity (F-AUR-04).
pacman -U --noconfirm /home/builder/aur-pkgdest/*.pkg.tar.zst

# Verify file whitelist for all 4 -bin packages matches official expected/pkg/*.txt with zero dotfile residue.
for part in bopomola-engine bopomola-settings bopomola-fcitx5 bopomola-data; do
  pacman -Ql "${{part}}-bin" | awk '{{print $2}}' | LC_ALL=C sort > "/tmp/inst-${{part}}"
  sed -E 's/ elf(-so)?$//' "/work/expected/${{part}}.txt" | LC_ALL=C sort > "/tmp/exp-${{part}}"
  diff -u "/tmp/exp-${{part}}" "/tmp/inst-${{part}}"
done
for dot in /.PKGINFO /.MTREE /.BUILDINFO /.INSTALL; do
  [ ! -e "$dot" ] || {{ echo "error: root dotfile residue $dot" >&2; exit 1; }}
done

GOT_ENG="$(/usr/lib/bopomola/bopomola-engine --version)"
[ "$GOT_ENG" = "{args.version}" ] || {{ echo "error: AUR engine version '$GOT_ENG' != '{args.version}'" >&2; exit 1; }}
GOT_SET="$(runuser -u builder -- /usr/lib/bopomola/bopomola-settings --version)"
[ "$GOT_SET" = "{args.version}" ] || {{ echo "error: AUR settings version '$GOT_SET' != '{args.version}'" >&2; exit 1; }}
echo "PASS AUR -bin install & whitelist parity ({args.version})"

# F-AUR-04: official bopomola-* vs AUR bopomola-*-bin conflict & replacement tests.
if pacman -U --noconfirm /repo/arch/x86_64/bopomola-engine-*.pkg.tar.zst >/dev/null 2>&1; then
  echo "error: official bopomola-engine unexpectedly installed alongside bopomola-engine-bin without conflict" >&2
  exit 1
fi
pacman -U --noconfirm --ask=4 /repo/arch/x86_64/*.pkg.tar.zst
for p in bopomola-data bopomola-engine bopomola-settings bopomola-fcitx5; do
  pacman -Q "$p" >/dev/null
  ! pacman -Q "${{p}}-bin" >/dev/null 2>&1
done
pacman -U --noconfirm --ask=4 /home/builder/aur-pkgdest/*.pkg.tar.zst
for p in bopomola-data bopomola-engine bopomola-settings bopomola-fcitx5; do
  pacman -Q "${{p}}-bin" >/dev/null
  ! pacman -Q "$p" >/dev/null 2>&1
done
# Mixed parity: official bopomola-engine replaces bopomola-engine-bin while settings-bin & fcitx5-bin stay satisfied.
pacman -U --noconfirm --ask=4 /repo/arch/x86_64/bopomola-engine-*.pkg.tar.zst
pacman -Q bopomola-engine bopomola-settings-bin bopomola-fcitx5-bin bopomola-data-bin >/dev/null
echo "PASS AUR F-AUR-04 official vs -bin conflict, replacement, and mixed parity"

# Negative tamper #1: mutated byte in x86_64 tarball -> makepkg MUST reject.
mkdir -p /home/builder/tamper1-src /home/builder/tamper1-build
cp /release/* /home/builder/tamper1-src/
cp /work/PKGBUILD /home/builder/tamper1-build/PKGBUILD
printf 'X' >> "/home/builder/tamper1-src/bopomola-{args.version}-linux-archlinux-x86_64.tar.gz"
chown -R builder:builder /home/builder/tamper1-src /home/builder/tamper1-build
if runuser -u builder -- env -i HOME=/home/builder USER=builder LOGNAME=builder \
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 TZ=UTC \
  SRCDEST=/home/builder/tamper1-src PKGDEST=/home/builder/tamper1-build \
  bash -c 'cd /home/builder/tamper1-build && makepkg --config /tmp/makepkg.conf --nodeps' >/tmp/t1.log 2>&1; then
  echo "error: tampered tarball was not rejected by makepkg" >&2; exit 1
fi
echo "PASS AUR negative #1: tampered tarball rejected"

# Negative tamper #2: tampered outer SHA256SUMS (with updated sha256sums[0]) -> makepkg MUST fail PGP check.
mkdir -p /home/builder/tamper2-src /home/builder/tamper2-build
cp /release/* /home/builder/tamper2-src/
cp /work/PKGBUILD /home/builder/tamper2-build/PKGBUILD
T2_SUMS="/home/builder/tamper2-src/bopomola-linux-{args.version}-SHA256SUMS"
OLD_H="$(sha256sum "$T2_SUMS" | awk '{{print $1}}')"
printf '\\n' >> "$T2_SUMS"
NEW_H="$(sha256sum "$T2_SUMS" | awk '{{print $1}}')"
sed -i "s|$OLD_H|$NEW_H|" /home/builder/tamper2-build/PKGBUILD
chown -R builder:builder /home/builder/tamper2-src /home/builder/tamper2-build
if runuser -u builder -- env -i HOME=/home/builder USER=builder LOGNAME=builder \
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 TZ=UTC \
  SRCDEST=/home/builder/tamper2-src PKGDEST=/home/builder/tamper2-build \
  bash -c 'cd /home/builder/tamper2-build && makepkg --config /tmp/makepkg.conf --nodeps' >/tmp/t2.log 2>&1; then
  echo "error: tampered SHA256SUMS with valid sha256sums[0] bypassed makepkg PGP check" >&2; exit 1
fi
echo "PASS AUR negative #2: tampered SHA256SUMS rejected by validpgpkeys PGP check"

# Negative tamper #3: malicious .INSTALL injected into binary .pkg.tar.zst -> _extract_pkg MUST fail closed.
mkdir -p /home/builder/tamper3-src /home/builder/tamper3-build /home/builder/tamper3-work
cp /release/* /home/builder/tamper3-src/
cp /work/PKGBUILD /home/builder/tamper3-build/PKGBUILD
tar -xzf "/home/builder/tamper3-src/bopomola-{args.version}-linux-archlinux-x86_64.tar.gz" -C /home/builder/tamper3-work
BUNDLE="/home/builder/tamper3-work/bopomola-{args.version}-linux-archlinux-x86_64"
ENG_PKG="$BUNDLE/bopomola-engine-{args.version}-1-x86_64.pkg.tar.zst"
mkdir -p /home/builder/tamper3-work/unpacked
bsdtar -xpf "$ENG_PKG" -C /home/builder/tamper3-work/unpacked
printf 'post_install() {{ :; }}\\n' > /home/builder/tamper3-work/unpacked/.INSTALL
(cd /home/builder/tamper3-work/unpacked && bsdtar --zstd -cf "$ENG_PKG" .PKGINFO .MTREE .BUILDINFO .INSTALL usr)
(cd "$BUNDLE" && sha256sum bopomola-engine-*.pkg.tar.zst bopomola-fcitx5-*.pkg.tar.zst bopomola-settings-*.pkg.tar.zst > SHA256SUMS)
NEW_TAR="/home/builder/tamper3-src/bopomola-{args.version}-linux-archlinux-x86_64.tar.gz"
T3_SUMS="/home/builder/tamper3-src/bopomola-linux-{args.version}-SHA256SUMS"
OLD_TAR_H="$(awk -v f="bopomola-{args.version}-linux-archlinux-x86_64.tar.gz" '$2==f {{print $1}}' "$T3_SUMS")"
OLD_SUMS_H="$(sha256sum "$T3_SUMS" | awk '{{print $1}}')"
tar -C /home/builder/tamper3-work -czf "$NEW_TAR" "bopomola-{args.version}-linux-archlinux-x86_64"
NEW_TAR_H="$(sha256sum "$NEW_TAR" | awk '{{print $1}}')"
sed -i "s|^$OLD_TAR_H  bopomola-{args.version}-linux-archlinux-x86_64\\.tar\\.gz\\$|$NEW_TAR_H  bopomola-{args.version}-linux-archlinux-x86_64.tar.gz|" "$T3_SUMS"
NEW_SUMS_H="$(sha256sum "$T3_SUMS" | awk '{{print $1}}')"
sed -i -e "s|$OLD_SUMS_H|$NEW_SUMS_H|" -e "s|$OLD_TAR_H|$NEW_TAR_H|" /home/builder/tamper3-build/PKGBUILD
chown -R builder:builder /home/builder/tamper3-src /home/builder/tamper3-build
rc=0
t3_out="$(runuser -u builder -- env -i HOME=/home/builder USER=builder LOGNAME=builder \
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 TZ=UTC \
  SRCDEST=/home/builder/tamper3-src PKGDEST=/home/builder/tamper3-build \
  bash -c 'cd /home/builder/tamper3-build && makepkg --config /tmp/makepkg.conf --nodeps --skippgpcheck' 2>&1)" || rc=$?
if [ "$rc" -eq 0 ] || ! grep -qF 'unexpected .INSTALL scriptlet' <<< "$t3_out"; then
  printf '%s\\n' "$t3_out" >&2
  echo "error: malicious .INSTALL scriptlet was not rejected fail-closed (rc=$rc)" >&2
  exit 1
fi
echo "PASS AUR negative #3: malicious .INSTALL rejected fail-closed"
"""

        try:
            subprocess.run([docker_bin, "rm", "-f", p1_name], env=clean_env, capture_output=True, check=False)
            p1 = subprocess.run(
                [docker_bin, "run", "--name", p1_name, arch_image, "bash", "-c", phase1_script],
                env=clean_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if p1.returncode != 0:
                raise AurRenderError(f"AUR Phase 1 container failed:\nSTDOUT:\n{p1.stdout}\nSTDERR:\n{p1.stderr}")
            print(p1.stdout.strip().splitlines()[-1])

            cm = subprocess.run(
                [docker_bin, "commit", p1_name, local_img],
                env=clean_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if cm.returncode != 0:
                raise AurRenderError(f"docker commit {local_img} failed: {cm.stderr.strip()}")
            subprocess.run([docker_bin, "rm", "-f", p1_name], env=clean_env, capture_output=True, check=False)

            p2 = subprocess.run(
                [
                    docker_bin,
                    "run",
                    "--rm",
                    "--network=none",
                    "-v",
                    f"{tp.resolve()}:/work",
                    "-v",
                    f"{release_dir}:/release:ro",
                    "-v",
                    f"{repo_dir}:/repo:ro",
                    local_img,
                    "bash",
                    "-c",
                    phase2_script,
                ],
                env=clean_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if p2.returncode != 0:
                raise AurRenderError(f"AUR Phase 2 (--network=none) verification failed:\nSTDOUT:\n{p2.stdout}\nSTDERR:\n{p2.stderr}")
            print(p2.stdout.strip())

            srcinfo_path = work_out / ".SRCINFO"
            if not srcinfo_path.is_file() or srcinfo_path.is_symlink():
                raise AurRenderError("Phase 2 did not produce regular .SRCINFO")
            srcinfo_text = srcinfo_path.read_text(encoding="utf-8")
            validate_srcinfo(srcinfo_text, args.version, validpgpkeys)
        finally:
            subprocess.run([docker_bin, "rm", "-f", p1_name], env=clean_env, capture_output=True, check=False)
            subprocess.run([docker_bin, "rmi", "-f", local_img], env=clean_env, capture_output=True, check=False)

    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, mode=0o755)
    (out_dir / "PKGBUILD").write_text(pkgbuild_text, encoding="utf-8", newline="\n")
    os.chmod(out_dir / "PKGBUILD", 0o644)
    (out_dir / ".SRCINFO").write_text(srcinfo_text, encoding="utf-8", newline="\n")
    os.chmod(out_dir / ".SRCINFO", 0o644)

    sums_lines = [
        f"{sha256_file(out_dir / '.SRCINFO')}  .SRCINFO\n",
        f"{sha256_file(out_dir / 'PKGBUILD')}  PKGBUILD\n",
    ]
    sums_bytes = "".join(sums_lines).encode("ascii")
    (out_dir / "aur-sums.sha256").write_bytes(sums_bytes)
    os.chmod(out_dir / "aur-sums.sha256", 0o644)
    aur_sums_sha = hashlib.sha256(sums_bytes).hexdigest()

    print(f"aur-sums-sha256={aur_sums_sha}")
    if args.github_output:
        with open(args.github_output, "a", encoding="ascii") as fh:
            fh.write(f"aur-sums-sha256={aur_sums_sha}\n")
    print(f"AUR VERIFY PASSED (version={args.version}, test_keyring={args.test_keyring})")


def main() -> None:
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    here = pathlib.Path(__file__).resolve().parent

    raw_argv = sys.argv[1:]
    test_keyring = False
    filtered: list[str] = []
    for tok in raw_argv:
        if tok == "--test-keyring":
            test_keyring = True
        else:
            filtered.append(tok)

    parser = argparse.ArgumentParser(prog="aur-render.py")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_ren = sub.add_parser("render")
    p_ren.add_argument("--version", required=True)
    p_ren.add_argument("--data-version", required=True)
    p_ren.add_argument("--data-abi", default="")
    p_ren.add_argument("--data-floor", default=None)
    p_ren.add_argument("--validpgpkeys", default="")
    p_ren.add_argument("--release-dir", default="")
    p_ren.add_argument("--sums-sha256", default="")
    p_ren.add_argument("--sums-asc-sha256", default="")
    p_ren.add_argument("--data-pkg-sha256", default="")
    p_ren.add_argument("--x86-64-tar-sha256", default="")
    p_ren.add_argument("--aarch64-tar-sha256", default="")
    p_ren.add_argument("--out", default="")

    p_ver = sub.add_parser("verify")
    p_ver.add_argument("--version", required=True)
    p_ver.add_argument("--data-version", required=True)
    p_ver.add_argument("--release-dir", required=True)
    p_ver.add_argument("--repo-dir", required=True)
    p_ver.add_argument("--expected-keyring", required=True)
    p_ver.add_argument("--validpgpkeys", default="")
    p_ver.add_argument("--out-dir", required=True)
    p_ver.add_argument("--github-output", default="")

    args = parser.parse_args(filtered)
    args.test_keyring = test_keyring

    try:
        if args.cmd == "render":
            cmd_render(here, args)
        elif args.cmd == "verify":
            cmd_verify(here, args)
        else:
            raise AurRenderError(f"unknown subcommand {args.cmd!r}")
    except AurRenderError as exc:
        fail(str(exc))


if __name__ == "__main__":
    main()
