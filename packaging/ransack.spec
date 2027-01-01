Name:           ransack
Version:        1.0.6
Release:        1%{?dist}
Summary:        Find files by name or contents

SourceLicense:  GPL-3.0-only
# Ransack's own license, then the crates built into the binary (from
# %%cargo_license_summary; update it when Cargo.lock changes).
License:        GPL-3.0-only AND (0BSD OR MIT OR Apache-2.0) AND Apache-2.0 AND Apache-2.0 AND MIT AND (Apache-2.0 OR GPL-2.0-only) AND (Apache-2.0 OR MIT) AND (Apache-2.0 OR MIT) AND BSD-3-Clause AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT) AND BSD-2-Clause AND (BSD-2-Clause OR Apache-2.0 OR MIT) AND BSD-3-Clause AND BSD-3-Clause AND BSD-2-Clause AND (BSD-3-Clause OR Apache-2.0) AND (BSD-3-Clause OR MIT OR Apache-2.0) AND BSL-1.0 AND bzip2-1.0.6 AND (CC0-1.0 OR MIT-0) AND (CC0-1.0 OR MIT-0 OR Apache-2.0) AND ISC AND MIT AND (MIT OR Apache-2.0) AND (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0 AND (MIT OR Apache-2.0) AND Unicode-3.0 AND (MIT OR Apache-2.0 OR LGPL-2.1-or-later) AND (MIT OR Apache-2.0 OR Zlib) AND (MIT OR Zlib OR Apache-2.0) AND Unicode-3.0 AND (Unlicense OR MIT) AND Zlib AND (Zlib OR Apache-2.0 OR MIT)
URL:            https://github.com/a-kurczyn/ransack
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz
# The crates from Cargo.lock: `cargo vendor --versioned-dirs vendor` in the
# source folder, then `tar -cJf %%{name}-%%{version}-vendor.tar.xz vendor`.
Source1:        %{name}-%{version}-vendor.tar.xz
Source2:        %{name}.1
Source3:        io.github.a_kurczyn.%{name}.metainfo.xml

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo-rpm-macros >= 26
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

# Loaded at run time (not linked), so rpm can't find them by itself.
%if 0%{?__isa_bits} == 64
%global soname_suffix ()(64bit)
%endif
Requires:       libX11.so.6%{?soname_suffix}
Requires:       libX11-xcb.so.1%{?soname_suffix}
Requires:       libXcursor.so.1%{?soname_suffix}
Requires:       libXi.so.6%{?soname_suffix}
Requires:       libxkbcommon.so.0%{?soname_suffix}
Requires:       libxkbcommon-x11.so.0%{?soname_suffix}
Requires:       libwayland-client.so.0%{?soname_suffix}
Requires:       libwayland-egl.so.1%{?soname_suffix}
Requires:       libEGL.so.1%{?soname_suffix}
Requires:       hicolor-icon-theme
# Opens results.
Recommends:     xdg-utils

%description
Ransack finds files by name, by contents, or both, with plain, wildcard,
boolean, regular expression and hex searches. It reads inside PDF and office
documents and, if asked, inside binaries and archives, and filters by size,
date, owner, group and permissions.

%prep
%autosetup -n %{name}-%{version} -a1
%cargo_prep -v vendor

%build
%cargo_build
%{cargo_license_summary}
%{cargo_license} > LICENSE.dependencies
%{cargo_vendor_manifest}

%install
install -Dpm 0755 target/rpm/%{name} %{buildroot}%{_bindir}/%{name}
install -Dpm 0644 packaging/%{name}.desktop %{buildroot}%{_datadir}/applications/%{name}.desktop
install -Dpm 0644 packaging/%{name}.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{name}.svg
install -Dpm 0644 %{SOURCE2} %{buildroot}%{_mandir}/man1/%{name}.1
install -Dpm 0644 %{SOURCE3} %{buildroot}%{_metainfodir}/io.github.a_kurczyn.%{name}.metainfo.xml

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{name}.desktop
appstream-util validate-relax --nonet %{buildroot}%{_metainfodir}/io.github.a_kurczyn.%{name}.metainfo.xml
%cargo_test

%files
%license LICENSE THIRD-PARTY-NOTICES.txt LICENSE.dependencies cargo-vendor.txt
%doc README.md docs
%{_bindir}/%{name}
%{_mandir}/man1/%{name}.1*
%{_datadir}/applications/%{name}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{name}.svg
%{_metainfodir}/io.github.a_kurczyn.%{name}.metainfo.xml

%changelog
* Fri Jan 01 2027 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.6-1
- Update to 1.0.6

* Sat Dec 26 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.5-1
- Update to 1.0.5

* Wed Dec 16 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.4-1
- Update to 1.0.4

* Wed Dec 16 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.3-1
- Update to 1.0.3

* Tue Dec 15 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.2-1
- Update to 1.0.2

* Tue Dec 15 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.1-1
- Update to 1.0.1

* Mon Dec 14 2026 Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com> - 1.0.0-1
- First package
