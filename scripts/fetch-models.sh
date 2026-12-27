#!/bin/bash
# Downloads the model files into data/lm and checks them against data/*.sha256: the one copy of this step for every
# ci.yml job (docs/spec/release-and-ci.md). release.yml keeps its own.
#
# The bigram model is not in git (docs/spec/models.md); it is the sj-lm-8-18m release asset (SJLM0002, embedded index — no bigram.sjli),
# its word-class table (S2k) is the sj-wc-7-512c asset and its Kneser-Ney side file (kn-core) is the sj-kn-3-650k asset.
# The small model of 語意校正 (S7c-2b) is the sj-sr-11-31m asset (會意 SJ-SR-11-31M, SJTL0007: it records sj-lm-8-18m's and sj-kn-3-650k's hashes).
# The unified trigram table for both formal and chat profiles (trigram-core) is the sj-cx-4-11m asset (SJT30002, bound to sj-lm-8-18m's hash);
# trigram-chat.sjt3 and colloquial.sjlm / colloquial-attribution.tsv are retired in v1.4.0.
# Checking them first fails a job in seconds with a clear message instead of after the build. The hash files are also
# read by build-app.sh and release.yml; cli/tests/golden.rs repeats the first two, so a model switch updates both
# (docs/spec/models.md §11).
#
# Needs gh with a token (GH_TOKEN in Actions). The repository is $GITHUB_REPOSITORY, which Actions sets.
set -euo pipefail
cd "$(dirname "$0")/.."
get() { gh release download "$1" --repo "$GITHUB_REPOSITORY" -D data/lm "${@:2}"; }
get sj-lm-8-18m -p bigram.sjlm
get sj-wc-7-512c -p classes.sjc
get sj-kn-3-650k -p kn.sjkn
get sj-sr-11-31m -p tinylm.sjtl
get sj-cx-4-11m -p trigram.sjt3
# macOS and Linux have shasum; Git Bash on the Windows runner may have only sha256sum (docs/spec/windows-tip.md §2.9). Same check file format.
if command -v shasum >/dev/null 2>&1; then check=(shasum -a 256 -c); else check=(sha256sum -c); fi
"${check[@]}" data/bigram.sjlm.sha256 data/classes.sjc.sha256 data/kn.sjkn.sha256 data/tinylm.sjtl.sha256 data/trigram.sjt3.sha256
