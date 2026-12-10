#!/bin/bash
# Prints LICENSES/CC-BY-SA-4.0-attribution.txt, the attribution file every package carries (LINUX-C9a §2.3 item 5): the one copy of its text is
# scripts/cc-by-sa-4.0-attribution.txt.in, whose line @name-suggestion-index-BSD-3-Clause.txt@ stands for that notice, inserted whole.
# Read by scripts/build-app.sh (the macOS app) and packaging/linux (bopomola-data). scripts/windows/build-msi.ps1 reads the template itself:
# the lines before the marker, then the notice (the Windows package does not bundle the medical and law packs, whose paragraphs follow the marker).
#
#   scripts/attribution.sh > <file>
set -euo pipefail
cd "$(dirname "$0")/.."
T=scripts/cc-by-sa-4.0-attribution.txt.in
M=@name-suggestion-index-BSD-3-Clause.txt@
[ "$(grep -cxF "$M" "$T")" = 1 ] || { echo "error: $T must hold the line $M exactly once" >&2; exit 1; }
sed "/^$M\$/,\$d" "$T"
cat LICENSES/name-suggestion-index-BSD-3-Clause.txt
sed "1,/^$M\$/d" "$T"
