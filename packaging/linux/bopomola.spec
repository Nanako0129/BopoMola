# bopomola-engine (LINUX-C9a §2.1, docs/spec/linux.md §9). packaging/linux/build.sh fills @VERSION@, @DATA_ABI@ and @CHANGELOG@ and builds with
# `rpmbuild -bb` and no network. Source0 is `git archive HEAD -- . ':!eval' ':!macos' ':!site'`, Source1 the vendored crates. No step runs the
# repository's Makefile or `cargo test` (the tests run in ci.yml).

# Stripped at link time (CARGO_PROFILE_RELEASE_STRIP=symbols in %%build: brp-strip only runs `strip -g`, which leaves .symtab), no
# -debuginfo or -debugsource package (§2.2 item 9), no /usr/lib/.build-id links (§2.3 item 1).
%global debug_package %{nil}
%define _build_id_links none
# The Rust flags are this file's own (below), not Fedora's %%build_rustflags (debuginfo, package notes).
%undefine _auto_set_build_flags
%undefine _package_note_flags
# Reproducible (§2.2 item 8): build time and file times from SOURCE_DATE_EPOCH, a fixed build host, single-threaded payload compression.
%global _buildhost bopomola-build
%global source_date_epoch_from_changelog 0
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global _binary_payload w3.zstdio

%global engine %{_libexecdir}/bopomola/bopomola-engine
%global cargo_config --config 'source.crates-io.replace-with="vendored-sources"' --config 'source.vendored-sources.directory="vendor"'

Name:           bopomola-engine
Version:        @VERSION@
Release:        1
Summary:        BopoMola Zhuyin input method engine for IBus
License:        Apache-2.0 AND MIT AND Unicode-3.0 AND (MIT OR Apache-2.0) AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT)
URL:            https://bopomola.dev
Source0:        bopomola-src.tar.gz
Source1:        vendor.tar.gz
Requires:       bopomola-data-abi = @DATA_ABI@
Recommends:     ibus

%description
The resident engine of the BopoMola Zhuyin (Bopomofo) input method for
Traditional Chinese, with its IBus component. The language models and the
lexicon it loads are in the bopomola-data package.

%prep
%setup -q -n bopomola -a 1

%build
export BOPOMOLA_VERSION=%{version}
# The supervisor executes the worker from this compile-time path (LINUX-C2S section 2.4); it must equal the component's <exec>.
export BOPOMOLA_ENGINE_PATH=%{engine}
export RUSTFLAGS="--remap-path-prefix=$PWD=/build"
# No symbol table in the engine (§2.3 item 2): rustc strips at link time, so the binary does not depend on brp-strip.
export CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --release --locked --offline -p bopomola-engine %{cargo_config}
cargo tree --locked --offline -p bopomola-engine -e normal,build --prefix none --format '{p} {l}' %{cargo_config} \
  | sed 's/ (\*)$//' | grep -v ' (/' | LC_ALL=C sort -u > vendored-crates.txt
test -s vendored-crates.txt
sed -e 's|@ENGINE@|%{engine}|' -e 's|<version>0.0.0</version>|<version>%{version}</version>|' \
  linux/engine/data/bopomola.xml.in > bopomola.xml
grep -qF '<version>%{version}</version>' bopomola.xml
! grep -q '@[A-Za-z_]*@' bopomola.xml

%install
install -Dm0755 target/release/bopomola-engine %{buildroot}%{engine}
install -Dm0644 bopomola.xml %{buildroot}%{_datadir}/ibus/component/bopomola.xml

%files
%license LICENSE vendored-crates.txt
%dir %{_libexecdir}/bopomola
%{engine}
%{_datadir}/ibus/component/bopomola.xml

%changelog
@CHANGELOG@
