Name:           krust
Version:        0.1.0
Release:        1%{?dist}
Summary:        Fast, single-binary web terminal emulator built in Rust using Axum and Canvas 2D / WASM

License:        MIT
URL:            https://github.com/bit-shift-io/krust
# GitHub release archive for the tagged release
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  gcc
# server/build.rs compiles the client for the browser and embeds it.
BuildRequires:  rust-std-static-wasm32-unknown-unknown
BuildRequires:  lld

# The release binary carries no debug symbols to split out.
%global debug_package %{nil}

%description
A fast, single-binary web terminal emulator built in Rust. Uses Axum WebSocket server with portable-pty for system shell access, and a Rust/WASM WebGL2/Canvas 2D client for terminal rendering with VT100 ANSI parsing and truecolor support.

%prep
%autosetup -p1

# Crates are downloaded as Cargo.lock pins them, so the build needs network
# access (mock: --enable-network).
%build
cargo build --release --locked

%install
install -Dpm0755 target/release/%{name} %{buildroot}%{_bindir}/%{name}

%files
%{_bindir}/%{name}
%license LICENSE
%doc README.md

%changelog
* Thu Aug 20 2026 Bronson Mathews <bronson@localhost> - 0.1.0-1
- Initial RPM package build for krust

---