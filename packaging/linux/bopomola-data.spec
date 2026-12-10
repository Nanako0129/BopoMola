# bopomola-data (LINUX-C9a §2.2 item 6, docs/spec/linux.md §9): the data tree built once (x86_64 Debian 12), checked against
# packaging/linux/data-tree.sha256, packed by packaging/linux/build.sh as Source0 with LICENSES/. Nothing is compiled: no %%build.
# build.sh fills @VERSION@ (packaging/linux/data-version), @DATA_ABI@, @DATA_CONFLICTS@ and @CHANGELOG@; `rpmbuild -bb`, no network.

%global debug_package %{nil}
%define _build_id_links none
%global _buildhost bopomola-build
%global source_date_epoch_from_changelog 0
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global _binary_payload w3.zstdio

Name:           bopomola-data
Version:        @VERSION@
Release:        1
Summary:        BopoMola Zhuyin input method data (language models and lexicon)
License:        CC-BY-SA-4.0 AND MIT AND BSD-3-Clause AND CC0-1.0 AND CC-BY-3.0 AND CC-BY-4.0 AND CC-BY-ND-3.0
URL:            https://bopomola.dev
BuildArch:      noarch
Source0:        bopomola-data-stage.tar.gz
Provides:       bopomola-data-abi = @DATA_ABI@
@DATA_CONFLICTS@

%description
The language models, the lexicon and the optional word packs of the BopoMola
Zhuyin (Bopomofo) input method, installed in /usr/share/bopomola/data. The
engine is in the bopomola-engine package.

%prep
%setup -q -n bopomola-data

%install
mkdir -p %{buildroot}%{_datadir}/bopomola
cp -R data %{buildroot}%{_datadir}/bopomola/
find %{buildroot}%{_datadir}/bopomola -type d -exec chmod 0755 {} +
find %{buildroot}%{_datadir}/bopomola -type f -exec chmod 0644 {} +

%files
%license LICENSES/*
%{_datadir}/bopomola/

%changelog
@CHANGELOG@
