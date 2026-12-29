#!/bin/sh
# build.sh -- build fbshell for ARMv5 Linux (armel, e.g. the Sony Ericsson P1i) in Docker.
#
#   ./build.sh                 target/armv5te-unknown-linux-gnueabi/release/fbshell and the
#                              apps (fbshell-flashlight, -radio, -music, -tracker, -settings, ...)
#   ./build.sh cargo ARGS...   any cargo command in the build environment
#   ./build.sh shell           a shell in the build environment
#
# Only Docker is needed on the PC. Runs as the calling user; crates are cached in
# .cargo-home/.
set -e

cd "$(dirname "$0")"
IMAGE=fbshell-build
TARGET=armv5te-unknown-linux-gnueabi

docker build -q -t $IMAGE docker >/dev/null
run() {
	docker run --rm -i $([ -t 0 ] && echo -t) -u "$(id -u):$(id -g)" \
		-e HOME=/tmp -e CARGO_HOME=/src/.cargo-home -v "$PWD:/src" $IMAGE "$@"
}

case "$1" in
cargo)	shift; run cargo "$@" ;;
shell)	run bash ;;
"")	run cargo build --release --workspace --target $TARGET
	ls -l target/$TARGET/release/fbshell target/$TARGET/release/fbshell-*[!d] ;;
*)	sed -n '2,9p' "$0"; exit 1 ;;
esac
