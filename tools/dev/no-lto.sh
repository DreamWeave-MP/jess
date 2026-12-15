# Development builds without cross-language LTO. Source it in the shell you build jess from:
#
#   . tools/dev/no-lto.sh
#
# The repo's .cargo/config.toml links every binary, tests included, under l3i's verified
# toolchain: rustc emits LLVM bitcode and lld generates the code at each link, on every core.
# That is what releases ship and what every performance number is measured on. For an edit and
# test loop it is most of the time and nearly all of the CPU.
#
# RUSTFLAGS replaces the config's flags (`--config` and CARGO_TARGET_<triple>_RUSTFLAGS only
# append to them), so clang still links with lld by default but nothing is LTO'd; l3i's build script then
# warns instead of refusing. Builds go to target/fast, so the verified build in target/ survives
# switching back.
#
# Luau runs slower in these builds. Never measure one: `jess --version` says "unverified
# toolchain". Don't feed numbers from that binary into tools/bench/bench.jsl, and don't
# source this from your shell profile either: it would reach every other cargo project, l3i's
# own benchmarks included.

export RUSTFLAGS='-Clinker=clang -Clink-arg=-fuse-ld=lld'
if [ -n "${JESS_DEV_LINKER:-}" ]; then
  # An absolute path keeps build scripts and dependencies in other directories on the same linker.
  export RUSTFLAGS="-Clinker=clang -Clink-arg=--ld-path=$JESS_DEV_LINKER"
fi
export L3I_UNVERIFIED_TOOLCHAIN=1
CARGO_TARGET_DIR="$(git rev-parse --show-toplevel)/target/fast"
export CARGO_TARGET_DIR

# With ccache installed, C and C++ (Luau, miniaudio) compile through it, so a new worktree or a
# fresh target directory takes what another already compiled instead of compiling all of Luau
# again. CC or CXX already set is left alone.
if command -v ccache >/dev/null 2>&1; then
  export CC="${CC:-ccache clang}" CXX="${CXX:-ccache clang++}"
  # dream-net refuses a compiler behind a wrapper.
  export DREAM_NET_NATIVE_CC="${DREAM_NET_NATIVE_CC:-clang}"
  # Paths under the checkout are hashed relative to it, so another worktree's object is a hit.
  CCACHE_BASEDIR="$(git rev-parse --show-toplevel)"
  export CCACHE_BASEDIR CCACHE_NOHASHDIR=1 CCACHE_FILECLONE=1
  # An image-based system gives every version of clang the same modification time.
  export CCACHE_COMPILERCHECK="${CCACHE_COMPILERCHECK:-content}"
fi
