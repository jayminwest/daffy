# The Linux of CI for `cargo xtask check-all --linux` (xtask/src/linux.rs).
# check:ci-parity holds this FROM to `runs-on` in .github/workflows/ci*.yml
# (xtask/src/pins.rs RUNNER). xtask passes every other pin as a build arg:
# RUST and COMPONENTS from rust-toolchain.toml, TOOLS and NIX from pins.rs.
FROM ubuntu:24.04@sha256:24737cef17f4e22b1977df7d9a05e77c4e28b7da5b8911f8d8ccda136bf3573c

ARG RUST
ARG COMPONENTS
ARG TOOLS
ARG NIX

RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl git pkg-config tzdata xz-utils \
 && rm -rf /var/lib/apt/lists/*

# CI runs the gates as the non-root user `runner` (uid 1001), and root
# passes permission checks that tests rely on. The cache volumes take the
# ownership of these directories when docker first creates them.
RUN useradd --create-home --uid 1001 runner \
 && mkdir -p /work/target /home/runner/.cargo/registry /home/runner/.cargo/git \
      /home/runner/.cache/nix /nix /etc/nix \
 && chown -R runner:runner /work /home/runner/.cargo /home/runner/.cache /nix \
 && printf '%s\n' 'experimental-features = nix-command flakes' \
      'sandbox = false' 'filter-syscalls = false' > /etc/nix/nix.conf
USER runner
ENV PATH=/home/runner/.cargo/bin:/home/runner/.nix-profile/bin:$PATH

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --no-modify-path --profile minimal \
        --default-toolchain "$RUST" --component "$COMPONENTS"
RUN cargo install --locked $TOOLS \
 && rm -rf /home/runner/.cargo/registry/* /home/runner/.cargo/git/*

# check:vm-script. Single-user Nix, as `runner`; no sandbox in a container.
# /nix is a docker volume per image (linux.rs), seeded from this layer.
RUN curl --proto '=https' --tlsv1.2 -sSfL "https://releases.nixos.org/nix/nix-$NIX/install" \
    | sh -s -- --no-daemon --no-channel-add --no-modify-profile

WORKDIR /work
