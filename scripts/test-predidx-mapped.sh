#!/bin/sh
# docs/spec/prediction-index-binary.md §7: core/tests/engine_predict.rs, pack_layer.rs, engine_digits.rs and engine_auto_english.rs once more
# with the always-on lexicon (the digit table with it), the core part of the prediction index and the model's index mapped. The tests take their
# checkout from SHANJIE_TEST_ROOT: here a folder of links to this checkout, whose data/lexicon also holds lexicon-core.sjlx and predidx-core.sjpi
# built from it and whose data/lm also holds bigram.sjli built from bigram.sjlm (the three files never go into the checkout's data/lexicon or
# data/lm: data/lm here is a folder of links too, so the index sits beside a link to the model). Each file has a test that fails when its engines
# did not map what the file asserts (pack_layer: the lexicon, the index and the capped scores; the other three: the digit table and the model's
# index too). Then engine_share.rs and pinyin_compose.rs, whose engines have the default packs: the mirror's data/lexicon also holds
# packs-default.sjpk (docs/spec/pack-layer-binary.md) and load-derived.sjld (docs/spec/load-derived-binary.md), and each asserts that its engines read both.
#
#   scripts/test-predidx-mapped.sh [cargo test arguments after --]
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
cargo build --release --locked -p cli --bin shanjie-eval
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/data/lexicon" "$T/data/lm"
for f in "$ROOT"/*; do
    [ "$(basename "$f")" = data ] || ln -s "$f" "$T/"
done
for f in "$ROOT"/data/*; do
    case "$(basename "$f")" in lexicon | lm) ;; *) ln -s "$f" "$T/data/" ;; esac
done
for f in "$ROOT"/data/lexicon/*; do
    ln -s "$f" "$T/data/lexicon/"
done
# A .sjli in the checkout's data/lm is not this run's (none belongs there): it is left out, and the one built below sits in the mirror only.
for f in "$ROOT"/data/lm/*; do
    case "$f" in *.sjli) ;; *) ln -s "$f" "$T/data/lm/" ;; esac
done
target/release/shanjie-eval lexbin build --lexicon "$T/data/lexicon" --out "$T/data/lexicon/lexicon-core.sjlx"
target/release/shanjie-eval predidx build --lexicon "$T/data/lexicon" --lm "$T/data/lm/bigram.sjlm" --out "$T/data/lexicon/predidx-core.sjpi"
target/release/shanjie-eval packimg build --lexicon "$T/data/lexicon" --packs "$T/data/packs" --lm "$T/data/lm/bigram.sjlm" --out "$T/data/lexicon/packs-default.sjpk"
target/release/shanjie-eval loadderived build --lexicon "$T/data/lexicon" --packs "$T/data/packs" --out "$T/data/lexicon/load-derived.sjld"
SHANJIE_TEST_ROOT="$T" cargo test --release --locked -p core --test engine_predict --test pack_layer --test engine_digits --test engine_auto_english \
    --test engine_share --test pinyin_compose "$@"
