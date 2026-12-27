# BopoMola Linux binary packages (LINUX-C9a2; docs/spec/linux.md §9): bopomola-engine, bopomola-settings and bopomola-fcitx5.
# packaging/linux/build.sh fills @VERSION@, @DATA_ABI@ and @CHANGELOG@ and builds with `rpmbuild -bb` and no network.
# Source0 is `git archive HEAD -- . ':!eval' ':!macos' ':!site'`, Source1 the vendored crates. No step runs the repository's
# Makefile or `cargo test` (the tests run in ci.yml).

# Stripped at link time (CARGO_PROFILE_RELEASE_STRIP=symbols in %%build: brp-strip only runs `strip -g`, which leaves .symtab),
# no -debuginfo or -debugsource package (§2.2 item 9), no /usr/lib/.build-id links (§2.3 item 1).
%global debug_package %{nil}
%define _build_id_links none
# The Rust and C++ flags are this file's own (below), not Fedora's %%build_rustflags (debuginfo, package notes).
%undefine _auto_set_build_flags
%undefine _package_note_flags
# Private fcitx5 module must not pollute global Provides.
%global __provides_exclude_from ^%{_libdir}/fcitx5/.*\.so$
# Reproducible (§2.2 item 8): build time and file times from SOURCE_DATE_EPOCH, a fixed build host, single-threaded payload compression.
%global _buildhost bopomola-build
%global source_date_epoch_from_changelog 0
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global _binary_payload w3.zstdio

%global engine %{_libexecdir}/bopomola/bopomola-engine
%global settings %{_libexecdir}/bopomola/bopomola-settings

Name:           bopomola-engine
Version:        @VERSION@
Release:        1
Summary:        BopoMola Zhuyin input method engine for IBus
License:        Apache-2.0 AND MIT AND Unicode-3.0 AND (MIT OR Apache-2.0) AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT)
URL:            https://bopomola.dev
Source0:        bopomola-src.tar.gz
Source1:        vendor.tar.gz
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel
BuildRequires:  cmake
BuildRequires:  gcc-c++
BuildRequires:  fcitx5-devel
BuildRequires:  make
Requires:       bopomola-data-abi = @DATA_ABI@
# Owns the /usr/share/icons/hicolor folders and index.theme.
Requires:       hicolor-icon-theme
Recommends:     ibus
Recommends:     bopomola-settings

%description
The resident engine of the BopoMola Zhuyin (Bopomofo) input method for
Traditional Chinese, with its IBus component. The language models and the
lexicon it loads are in the bopomola-data package.

%package -n bopomola-settings
Summary:        Settings application for the BopoMola Zhuyin input method
License:        Apache-2.0 AND MIT AND Unicode-3.0 AND (MIT OR Apache-2.0) AND (Unlicense OR MIT) AND Apache-2.0 WITH LLVM-exception
Requires:       bopomola-engine = %{version}-%{release}

%description -n bopomola-settings
The GTK 4 graphical settings application for configuring the BopoMola
Zhuyin (Bopomofo) input method, including keyboard layout, punctuation,
prediction, packs, fuzzy input and learning memory management.

%package -n bopomola-fcitx5
Summary:        Fcitx5 addon for the BopoMola Zhuyin input method
License:        Apache-2.0 AND (MIT OR Apache-2.0)
Requires:       bopomola-engine = %{version}-%{release}
Recommends:     fcitx5

%description -n bopomola-fcitx5
The Fcitx5 input method addon for BopoMola Zhuyin (Bopomofo), connecting
Fcitx5 to the resident bopomola-engine process over a private user socket.

%prep
%setup -q -n bopomola -a 1

%build
export BOPOMOLA_VERSION=%{version}
# Both the IBus supervisor and the fcitx5 client execute the engine from this compile-time path.
export BOPOMOLA_ENGINE_PATH=%{engine}
export RUSTFLAGS="--remap-path-prefix=$PWD=/build"
# No symbol table in Rust binaries (§2.3 item 2): rustc strips at link time, so binaries do not depend on brp-strip.
export CARGO_PROFILE_RELEASE_STRIP=symbols
CARGO_CONFIG=(
  --config 'source.crates-io.replace-with="vendored-sources"'
  --config "source.vendored-sources.directory=\"$PWD/vendor\""
)

cargo build --release --locked --offline -p bopomola-engine "${CARGO_CONFIG[@]}"
cargo build --release --locked --offline -p bopomola-fcitx5-client "${CARGO_CONFIG[@]}"
# Stage a self-contained virtual workspace for bopomola-settings so Cargo hashes workspace-relative package IDs
# rather than absolute paths to ../settings-file and ../../core (required for path-independent reproducible builds).
rm -rf settings-ws
mkdir -p settings-ws/windows settings-ws/linux
cp -a core data settings-ws/
cp -a windows/proto settings-ws/windows/
cp -a linux/settings-file linux/settings settings-ws/linux/
cp linux/settings/Cargo.lock settings-ws/Cargo.lock
printf '[workspace]\nmembers = ["linux/settings"]\nresolver = "2"\n' > settings-ws/Cargo.toml
# Link with the toolchain's bundled rust-lld on every arch (x86_64 default in rustc) so --gc-sections runs before --as-needed
# and drops unused transitive GTK/Cairo/Pango/libm DT_NEEDED entries identically on aarch64 and x86_64.
gcc_ld="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | awk '/^host:/ {print $2}')/bin/gcc-ld"
test -x "$gcc_ld/ld.lld"
RUSTFLAGS="--remap-path-prefix=$PWD/settings-ws=/build --remap-path-prefix=$PWD=/build -C link-arg=-B$gcc_ld -C link-arg=-fuse-ld=lld" \
  cargo build --release --locked --offline --manifest-path settings-ws/Cargo.toml -p bopomola-settings "${CARGO_CONFIG[@]}"

cmake -S linux/fcitx5 -B fcitx5-build \
  -DCMAKE_BUILD_TYPE=None \
  -DCMAKE_SKIP_RPATH=ON \
  -DBOPOMOLA_CLIENT_LIB="$PWD/target/release/libbopomola_fcitx5_client.a" \
  -DCMAKE_CXX_FLAGS="-O2 -DNDEBUG -fPIC -fstack-protector-strong -fstack-clash-protection -D_FORTIFY_SOURCE=2 -Wformat -Werror=format-security -ffile-prefix-map=$PWD=/build" \
  -DCMAKE_MODULE_LINKER_FLAGS="-Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack"
cmake --build fcitx5-build --parallel

bash packaging/linux/vendored-licenses.sh --package bopomola-engine licenses/engine/vendored-crates.txt
test -s licenses/engine/vendored-crates.txt && grep -q '^zbus ' licenses/engine/vendored-crates.txt
bash packaging/linux/vendored-licenses.sh --manifest-path linux/settings/Cargo.toml licenses/settings/vendored-crates.txt
test -s licenses/settings/vendored-crates.txt && grep -q '^libadwaita ' licenses/settings/vendored-crates.txt
bash packaging/linux/vendored-licenses.sh --package bopomola-fcitx5-client licenses/fcitx5/vendored-crates.txt
test -s licenses/fcitx5/vendored-crates.txt && grep -q '^libc ' licenses/fcitx5/vendored-crates.txt
! grep -q '^libadwaita ' licenses/fcitx5/vendored-crates.txt

sed -e 's|@ENGINE@|%{engine}|' -e 's|@SETTINGS@|%{settings}|' -e 's|<version>0.0.0</version>|<version>%{version}</version>|' \
  linux/engine/data/bopomola.xml.in > bopomola.xml
grep -qF '<version>%{version}</version>' bopomola.xml
! grep -q '@[A-Za-z_]*@' bopomola.xml

sed 's|^Version=0\.0\.0$|Version=%{version}|' linux/fcitx5/data/bopomola-addon.conf > bopomola-addon.conf
grep -qxF 'Version=%{version}' bopomola-addon.conf
! grep -q '@[A-Za-z_]*@' bopomola-addon.conf

%install
install -Dm0755 target/release/bopomola-engine %{buildroot}%{engine}
install -Dm0644 bopomola.xml %{buildroot}%{_datadir}/ibus/component/bopomola.xml
for n in 16 22 24 32 48 64 128 256; do
  install -Dm0644 packaging/linux/icons/hicolor/${n}x${n}/apps/bopomola.png %{buildroot}%{_datadir}/icons/hicolor/${n}x${n}/apps/bopomola.png
done

install -Dm0755 settings-ws/target/release/bopomola-settings %{buildroot}%{settings}
install -Dm0644 linux/settings/data/dev.bopomola.Settings.desktop %{buildroot}%{_datadir}/applications/dev.bopomola.Settings.desktop
install -Dm0644 linux/settings/data/ibus-setup-bopomola.desktop %{buildroot}%{_datadir}/applications/ibus-setup-bopomola.desktop

strip --strip-unneeded fcitx5-build/libbopomola.so
install -Dm0755 fcitx5-build/libbopomola.so %{buildroot}%{_libdir}/fcitx5/libbopomola.so
install -Dm0644 bopomola-addon.conf %{buildroot}%{_datadir}/fcitx5/addon/bopomola.conf
install -Dm0644 linux/fcitx5/data/bopomola-im.conf %{buildroot}%{_datadir}/fcitx5/inputmethod/bopomola.conf

%files
%license LICENSE licenses/engine/vendored-crates.txt
%dir %{_libexecdir}/bopomola
%{engine}
%{_datadir}/ibus/component/bopomola.xml
%{_datadir}/icons/hicolor/*/apps/bopomola.png

%files -n bopomola-settings
%license LICENSE licenses/settings/vendored-crates.txt
%dir %{_libexecdir}/bopomola
%{settings}
%{_datadir}/applications/dev.bopomola.Settings.desktop
%{_datadir}/applications/ibus-setup-bopomola.desktop

%files -n bopomola-fcitx5
%license LICENSE licenses/fcitx5/vendored-crates.txt
%dir %{_libdir}/fcitx5
%{_libdir}/fcitx5/libbopomola.so
%dir %{_datadir}/fcitx5
%dir %{_datadir}/fcitx5/addon
%{_datadir}/fcitx5/addon/bopomola.conf
%dir %{_datadir}/fcitx5/inputmethod
%{_datadir}/fcitx5/inputmethod/bopomola.conf

%changelog
@CHANGELOG@
