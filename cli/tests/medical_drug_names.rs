//! eval/dev/medical/drug-names.txt (PACK-PROTECT §1.5): nine drug names typed often, each alone. With the shipping flags plus the medical pack
//! (its add, boost and protect tables, docs/spec/lexicon-and-packs.md §10), every row comes first in chat and in formal. Before the pack's protect
//! table and its pinned words, chat was 7/9 and formal 6/9 (益斯得 → 意思得, 迪維舒 → 迪維輸; formal also 安得卡 → 安德卡; measured on b310201f).

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn lm(f: &str) -> String {
    let p = root().join("data/lm").join(f);
    assert!(p.exists(), "data/lm/{f} is needed: see data/*.sha256 and docs/releases/README.md");
    p.to_str().unwrap().to_string()
}

/// The CLI summary line of the nine rows at the shipping settings (tools/bench.py VERSIONS2) with `medical` added to the packs.
fn summary(profile: &str) -> String {
    let rows = root().join("eval/dev/medical/drug-names.txt");
    let mut args = vec!["--lm".to_string(), lm("bigram.sjlm"), "--profile".into(), profile.into(), "--context".into(), "--packs".into(),
                        "acg,it,meme,beauty,medical".into(), "--tinylm".into(), lm("tinylm.sjtl"), "--threads".into(), "1".into(), "--rows".into(),
                        rows.to_str().unwrap().to_string()];
    if profile == "chat" {
        args.extend(["--colloquial-core".to_string(), lm("colloquial.sjlm")]);
    }
    let out = Command::new(env!("CARGO_BIN_EXE_shanjie-eval")).args(&args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().find(|l| l.starts_with("## ")).expect("a summary line").to_string()
}

#[test]
fn the_nine_drug_names_come_first_in_chat_and_formal_with_the_medical_pack() {
    let rows = std::fs::read_to_string(root().join("eval/dev/medical/drug-names.txt")).unwrap();
    assert_eq!(rows.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).count(), 9, "the set is the nine names");
    for profile in ["chat", "formal"] {
        let s = summary(profile);
        assert!(s.contains("+medical") && s.contains("'n': 9, 'top1': 9,"), "{profile}: {s}");
    }
}
