# Build environment for fbshell: Rust with the ARMv5 (armel) target and the GNU cross
# linker. Used by build.sh; the toolchain lives in the image, crates and build output in
# the source tree (.cargo-home/, target/).
FROM debian:trixie

RUN apt-get update && apt-get install -y --no-install-recommends \
	ca-certificates curl gcc libc6-dev gcc-arm-linux-gnueabi libc6-dev-armel-cross \
	&& rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/opt/cargo sh -s -- -y --no-modify-path \
	--profile minimal --default-toolchain stable --target armv5te-unknown-linux-gnueabi \
	&& chmod -R a+rX /opt/rustup /opt/cargo

# for the tests only: fbshell loads it at run time if it is there
RUN apt-get update && apt-get install -y --no-install-recommends libopus0 \
	&& rm -rf /var/lib/apt/lists/*

WORKDIR /src
