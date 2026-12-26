# PS5 payload toolchain: Rust (build-std) + ps5-payload-dev SDK (and cmake for the MaxPack engine in
# vendor/maxpack, through the SDK's prospero-cmake). Built by ps5/build.sh.
# Runs on arm64 or x86-64 hosts: everything here cross-compiles, nothing is emulated.
# ponytail: the Rust image is pinned by digest, the SDK by its git commit and LLVM's sources by SHA-256;
# Debian's clang-19 packages float within trixie (point releases only). Pin a snapshot.debian.org date if
# that ever bites.
FROM rust:1.99.0-slim-trixie@sha256:24e632c09342c20abf8312cf4f61430a911c01ed3a5e4c02b87292b1c39c5273
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates clang-19 lld-19 llvm-19 clang-18 lld-18 llvm-18 make cmake curl unzip xz-utils git python3 \
    && rm -rf /var/lib/apt/lists/*
ENV PS5_PAYLOAD_SDK=/opt/ps5-payload-sdk LLVM_CONFIG=/usr/bin/llvm-config-19
ENV PATH=/usr/lib/llvm-19/bin:$PATH
# Override the repo's rust-toolchain.toml (stable): build-std needs this toolchain's patched rust-src.
ENV RUSTUP_TOOLCHAIN=1.99.0 RUSTUP_AUTO_INSTALL=0
# The SDK from source at a pinned commit of its master (v0.50 plus the kernel offsets for 14.23, 14.40
# and 14.42; no release has them yet), built as its CI does: make install, then libcxx.sh for libc++ and
# the libunwind that ps5/linker.sh links. Built with clang-18, as the SDK's released zips are; the payload
# itself keeps clang-19 (LLVM_CONFIG above). libcxx.sh downloads LLVM's sources without a checksum, so they
# are fetched and checked here and the script is pointed at the checked copy.
ARG SDK_REPO=https://github.com/ps5-payload-dev/sdk.git
ARG SDK_COMMIT=dfcd88c5b30c6afd60a8ee771e46fef23e6a6aa0
ARG LLVM_SRC_URL=https://github.com/llvm/llvm-project/releases/download/llvmorg-18.1.8/llvm-project-18.1.8.src.tar.xz
ARG LLVM_SRC_SHA256=0b58557a6d32ceee97c8d533a59b9212d87e0fc4d2833924eb6c611247db2f2a
RUN set -eux \
    && curl -fsSL --proto =https --retry 3 "$LLVM_SRC_URL" -o /tmp/llvm.tar.xz \
    && echo "$LLVM_SRC_SHA256  /tmp/llvm.tar.xz" | sha256sum -c - \
    && git init -q /tmp/sdk && cd /tmp/sdk \
    && git fetch -q --depth 1 "$SDK_REPO" "$SDK_COMMIT" && git checkout -q FETCH_HEAD \
    && test "$(git rev-parse HEAD)" = "$SDK_COMMIT" \
    && grep -qx 'LLVM_VER="18.1.8"' libcxx.sh \
    && sed -i '/^wget -O \$TEMPDIR\/llvm\.tar\.xz \\$/{N;s#.*#cp /tmp/llvm.tar.xz "$TEMPDIR/llvm.tar.xz" || exit 1#}' libcxx.sh \
    && grep -q '^cp /tmp/llvm.tar.xz' libcxx.sh && ! grep -q wget libcxx.sh \
    && export LLVM_CONFIG=/usr/bin/llvm-config-18 PATH="/usr/lib/llvm-18/bin:$PATH" \
    && "$LLVM_CONFIG" --version | grep -q '^18\.' \
    && make DESTDIR="$PS5_PAYLOAD_SDK" install \
    && MAKEFLAGS="-j$(nproc)" ./libcxx.sh \
    && cd / && rm -rf /tmp/sdk /tmp/llvm.tar.xz \
    && test -x "$PS5_PAYLOAD_SDK/bin/prospero-clang" && test -x "$PS5_PAYLOAD_SDK/bin/prospero-cmake" \
    && for f in crt1.o libc.a libdl.a libpthread.a libunwind.a libc++.a libc++abi.a libkernel_web.so; do \
         test -f "$PS5_PAYLOAD_SDK/target/lib/$f" || exit 1; done \
    && for f in crt1.o libc.a libunwind.a; do \
         llvm-readelf -p .comment "$PS5_PAYLOAD_SDK/target/lib/$f" | grep -q 'clang version 18\.' || exit 1; \
         ! llvm-readelf -p .comment "$PS5_PAYLOAD_SDK/target/lib/$f" | grep -q 'clang version 19' || exit 1; done
# SQLite 3.46.1 for ps5/appdb.c: app.db's snd0info.
ARG SQLITE_URL=https://www.sqlite.org/2024/sqlite-amalgamation-3460100.zip
ARG SQLITE_SHA256=77823cb110929c2bcb0f5d48e4833b5c59a8a6e40cdea3936b99e199dbbe5784
RUN curl -fsSL --proto =https --retry 3 "$SQLITE_URL" -o /tmp/sqlite.zip \
    && echo "$SQLITE_SHA256  /tmp/sqlite.zip" | sha256sum -c - \
    && unzip -q /tmp/sqlite.zip -d /tmp && mv /tmp/sqlite-amalgamation-3460100 /opt/sqlite \
    && rm /tmp/sqlite.zip && test -f /opt/sqlite/sqlite3.c && test -f /opt/sqlite/sqlite3.h
RUN rustup component add rust-src
COPY prepare-rust-std.py /tmp/
RUN python3 /tmp/prepare-rust-std.py && rm /tmp/prepare-rust-std.py
WORKDIR /work
