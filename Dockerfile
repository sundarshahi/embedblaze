# syntax=docker/dockerfile:1
#
# embedblaze, for linux/amd64 and linux/arm64.
#   docker build -t embedblaze .
#   docker buildx build --platform linux/arm64 -t embedblaze .
#   docker build --target models --output type=local,dest=models .     # the three model files (tests, local runs)
#   docker build --target ort --output type=local,dest=ort .            # the image's libonnxruntime (CI tests)
#
# Stages (models, libs and build run on the BUILD machine's own arch: nothing compiles under emulation):
#   models   downloads intfloat/multilingual-e5-small's fp32 ONNX export and tokenizer at a pinned revision, checks
#            their SHA-256 (ADD --checksum), runs build/prepare_model.py (int8 body + int8 word table) with
#            hash-pinned tools, and checks every output against the SHA-256 the server also pins (src/lib.rs).
#   libs     ONNX Runtime 1.31.1 for the TARGET arch, out of the official PyPI wheel, fetched by ADD --checksum.
#   build    the server, cross-compiled; crates pinned by Cargo.lock (--locked).
#   runtime  distroless: glibc and libstdc++, no shell, no package manager. Non-root, nothing to write, no network
#            needed: the model is in the image and checked again at every start. Licences and notices in
#            /opt/embedblaze/licenses.
#
# Base images are pinned by exact version and by the digest of their multi-arch index (in the FROM lines, where
# Dependabot finds them).

FROM --platform=$BUILDPLATFORM python:3.12.16-slim-trixie@sha256:8523d6abeb48ceae0b7240d30c5808fc26cb79c1a635bacdf19cf3baecfbec07 AS prepare
ENV PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1 PYTHONDONTWRITEBYTECODE=1
COPY build/requirements-prepare.txt build/prepare_model.py /build/
RUN pip install --require-hashes --no-deps --only-binary=:all: -r /build/requirements-prepare.txt
ARG HF=https://huggingface.co/intfloat/multilingual-e5-small/resolve/614241f622f53c4eeff9890bdc4f31cfecc418b3/onnx
ADD --checksum=sha256:ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665 ${HF}/model.onnx /src/model.onnx
ADD --checksum=sha256:0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39 ${HF}/tokenizer.json /models/tokenizer.json
RUN --network=none set -eu; python -I /build/prepare_model.py /src/model.onnx /models; rm /src/model.onnx; \
    cd /models; printf '%s\n' \
      '03e0c802214a8b11a74df2fdc689db4ad3ff489d7ddec2fb2e63d6fd3484f423  body.onnx' \
      'fa4fa71dd8bbbdb1767eff1f6e50b0deb5b013f9d812332a3eadd2cabd259a0e  embeddings.bin' \
      '0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39  tokenizer.json' | sha256sum -c -

FROM scratch AS models
COPY --from=prepare /models/ /

# ONNX Runtime as PyPI serves it, by SHA-256; the target arch's wheel is picked below.
FROM --platform=$BUILDPLATFORM busybox:1.37.0-musl@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478 AS wheels-arm64
ADD --checksum=sha256:0b9a492176886992e0e875f06bc0367e333f5fff11711a2d642e18b02f3009cc \
    https://files.pythonhosted.org/packages/ba/e4/1ed1a7a5f4702d899091fa2b976d377995250c307326ec8dc9ae6378aa13/onnxruntime-1.31.1-cp312-cp312-manylinux_2_28_aarch64.whl /whl/ort.whl

FROM --platform=$BUILDPLATFORM busybox:1.37.0-musl@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478 AS wheels-amd64
ADD --checksum=sha256:1f3dea47f2f0e5117c2404cea7d21fd253ae7836a3bf167a501cdfbb2600d536 \
    https://files.pythonhosted.org/packages/eb/27/c6a823bac55b2977bea2027c3ec9393a2c1002cb9a09eb40354563e02730/onnxruntime-1.31.1-cp312-cp312-manylinux_2_28_x86_64.whl /whl/ort.whl

FROM wheels-${TARGETARCH} AS libs
WORKDIR /x
RUN --network=none set -eu; mkdir -p /libs /licenses; \
    unzip -q /whl/ort.whl onnxruntime/capi/libonnxruntime.so.1.31.1 onnxruntime/LICENSE onnxruntime/ThirdPartyNotices.txt; \
    mv onnxruntime/capi/libonnxruntime.so.1.31.1 /libs/; \
    mv onnxruntime/LICENSE /licenses/onnxruntime-LICENSE; mv onnxruntime/ThirdPartyNotices.txt /licenses/onnxruntime-ThirdPartyNotices.txt

FROM scratch AS ort
COPY --from=libs /libs/ /

FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
ARG TARGETARCH
# The target's linker. Unpinned Debian packages, build-time only.
RUN set -eu; case "$TARGETARCH" in \
      arm64) t=aarch64-unknown-linux-gnu; cc=gcc-aarch64-linux-gnu ;; \
      amd64) t=x86_64-unknown-linux-gnu; cc=gcc-x86-64-linux-gnu ;; \
      *) echo "unsupported arch $TARGETARCH"; exit 1 ;; esac; \
    if [ "$(uname -m)" != "${t%%-*}" ]; then \
      apt-get update && apt-get install -y --no-install-recommends "$cc" "libc6-dev-$TARGETARCH-cross" \
      && rm -rf /var/lib/apt/lists/* && rustup target add "$t"; \
    fi; echo "$t" > /target
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src src
RUN cargo build --release --locked --no-default-features --features load-dynamic --bin embedblaze \
      --target "$(cat /target)" && cp "target/$(cat /target)/release/embedblaze" /embedblaze
# The licence texts of every crate the build used (they are compiled into the binary).
RUN set -eu; for d in "$CARGO_HOME"/registry/src/*/*/; do \
      for f in "$d"LICENSE* "$d"LICENCE* "$d"COPYING* "$d"NOTICE*; do \
        [ -f "$f" ] && printf '\n==== %s %s ====\n\n' "$(basename "$d")" "$(basename "$f")" && cat "$f"; \
      done; \
    done > /third-party-crates.txt; grep -c '^==== ' /third-party-crates.txt

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2 AS runtime
# glibc malloc: two arenas, blocks of 1 MB or more mapped on their own (back to the kernel when freed), the heap
# trimmed above 16 MB.
ENV ORT_DYLIB_PATH=/opt/embedblaze/lib/libonnxruntime.so.1.31.1 ORT_DISABLE_TELEMETRY=1 \
    MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=1048576 MALLOC_TRIM_THRESHOLD_=16777216 \
    EMBEDBLAZE_BIND=0.0.0.0:8869 EMBEDBLAZE_MODEL_DIR=/opt/embedblaze/models EMBEDBLAZE_THREADS=1
COPY --from=prepare --chmod=0555 /models/ /opt/embedblaze/models/
COPY --from=libs --chmod=0555 /libs/ /opt/embedblaze/lib/
COPY --from=build --chmod=0555 /embedblaze /opt/embedblaze/embedblaze
COPY --from=libs --chmod=0555 /licenses/ /opt/embedblaze/licenses/
COPY --from=build --chmod=0444 /third-party-crates.txt /opt/embedblaze/licenses/
COPY --chmod=0444 LICENSE NOTICE /opt/embedblaze/licenses/
USER 10001:10001
WORKDIR /opt/embedblaze
EXPOSE 8869
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 CMD ["/opt/embedblaze/embedblaze", "--health"]
CMD ["/opt/embedblaze/embedblaze"]
