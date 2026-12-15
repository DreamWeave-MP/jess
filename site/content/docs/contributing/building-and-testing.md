---
title: 'Building and Testing'
description: 'The toolchain, the development build, the gates CI runs, and how the test suite is laid out.'
weight: 10
extra:
  kind: guide
---

jess is one Cargo crate: current stable Rust, no system libraries to hunt down. Luau compiles itself from source, and jess's one build script compiles the vendored miniaudio under the audio device. The one thing you need besides Rust is clang and lld on the same LLVM major as your `rustc` (`rustc -vV` and `clang --version` tell you), because the repo's `.cargo/config.toml` compiles Luau and miniaudio with clang and links everything with lld under cross-language thin LTO. That's the toolchain [l3i](https://github.com/DreamWeave-MP/l3i) is measured on, and its build script refuses anything else rather than hand you a slower binary quietly. When stable Rust moves to a new LLVM, you move clang with it; CI does the same on every platform it builds on.

```sh
sudo dnf install clang lld        # Fedora; Debian and Ubuntu want clang-N lld-N for rustc's LLVM N

git clone https://github.com/DreamWeave-MP/jess
cd jess
cargo build --all-features
cargo run -- --help
```

## Building Without LTO

The verified toolchain LTOs everything, test binaries included: rustc writes LLVM bitcode, and lld generates the machine code at every link, on every core, whatever `CARGO_BUILD_JOBS` says. That's right for what ships and wrong for an edit-and-test loop, where it is most of the wall time and nearly all of the CPU. For development, turn it off:

```sh
. tools/dev/no-lto.sh
CARGO_BUILD_JOBS=8 cargo test --test integration lua::package::
```

It sets `RUSTFLAGS` to plain clang and lld, which replaces the config's flags (`--config` and `CARGO_TARGET_<triple>_RUSTFLAGS` would only add to them), sets `L3I_UNVERIFIED_TOOLCHAIN=1` so l3i's build script warns instead of refusing, and builds into `target/fast`, so the verified build in `target/` survives switching back. Source it in the shell you build jess from, not in your profile: it would reach every other cargo project too, l3i's own benchmarks included.

The verified build wants two jobs at most: more parallel LTO links than that take a machine down. Without LTO, eight is comfortable.

The development script uses ccache when installed. On Linux, to try a different linker for
development, set `JESS_DEV_LINKER` to its absolute path before sourcing the script. For
example, with Wild installed as `wild`, run `export JESS_DEV_LINKER="$(command -v wild)"`.
Changing the linker changes Cargo's build flags, so expect to rebuild dependencies once.
Leave the variable unset for lld. Verified builds always use the repository's linker.

**A no-LTO build is never measured.** Luau runs without cross-language inlining in it, so it is slower than what ships, by an amount that varies with the workload. `jess --version` says `unverified toolchain, no cross-language LTO: not for measuring`, `jess.bench.verified` is `false`, and the [bench harness](@/docs/contributing/benchmarks.md) refuses to run. A measurement comes from a release build with the verified toolchain: a shell without `tools/dev/no-lto.sh`, and `cargo build --release`.

On a development build the next process reads built-in scripts from the checkout that built
the binary. Edit a file under `jpk/builtin` or `src/lua/stdlib` and run the binary again.
The process caches the first read of each file. A missing source falls back to the embedded
copy. Release builds always use the embedded copy.

## Run the gates locally

From the checkout root on Linux, with Jess on your path, a systemd user session, cgroup v2
and `flock`, run either command in a fresh shell.

```sh
jess run --trusted tools/dev/gate.jsl
jess run --trusted tools/dev/gate.jsl --verified
```

The first uses the development toolchain. The second keeps cross-language LTO for tests,
builds in `target/verified` and gives lld a ThinLTO cache there with a 2 GiB pruning limit.
Both run formatting, both Clippy configurations, Rust 1.95, rustdoc, the workspace tests
and the built-in package tests. Each step takes the shared Cargo lock, runs with a 7 GiB
memory limit and 2 GiB of swap, and prints elapsed seconds and peak cgroup memory including
the page cache. Logs stay under `target/gate`. The first failure prints the end of its log
and stops the run.

Clippy, the minimum Rust check and rustdoc use `L3I_CHECK_ONLY=1`. This skips compiling Luau
and leaves nothing a binary can link. Both modes share `target/check-fast` for those steps
with LTO off, since Rust 1.95 uses an older LLVM. Keep that directory separate from test
builds or Cargo rebuilds L3i every time you switch.

## Features

A default build is what a release ships: everything a desktop application needs. Each piece loads its platform's API when it runs, not when it links, so the same binary starts on a machine with no GPU, no display, and no sound, and says what it can't do when a script asks for it.

| Feature | Default | What it brings |
| --- | --- | --- |
| `gpu` | yes | [`jess.gpu`](@/docs/api/gpu.md) through wgpu: Vulkan, Metal, Direct3D 12, or OpenGL, chosen at run time, or a software adapter |
| `window` | yes | Native windows through winit, each with a GPU surface and its keyboard and pointer as input. Brings `gpu` |
| `audio-device` | yes | [`jess.audio.output`](@/docs/api/audio.md): the platform's output through the vendored miniaudio, compiled by `build.rs`. Without it, offline contexts still work |
| `linux-evdev` | no | Input devices read from Linux's evdev |
| `gilrs` | no | Gamepads on macOS and Windows |

`cargo build --no-default-features` is the kernel alone, headless: no GPU, no windows, no audio device. Each function that needs a missing feature says which one it was built without.

## What CI checks

Every push and pull request goes through [StroggForge](https://github.com/DreamWeave-MP/StroggForge)'s `rustGlobalBuild.yml`, called from `.github/workflows/release.yaml`. All of these block a release. Run them before you push and you won't meet them there:

| Gate | Command |
| --- | --- |
| Format | `cargo fmt --all --check` |
| Clippy | `cargo clippy --workspace --all-targets --all-features -- -W clippy::pedantic -D warnings` |
| Clippy with default features | `cargo clippy --workspace -- -W clippy::pedantic -D warnings` |
| Tests | `cargo test --workspace --all-features` |
| MSRV | `L3I_UNVERIFIED_TOOLCHAIN=1 cargo +1.95 check --workspace --all-features --all-targets` |
| Docs | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps` |
| The built-in package | `jess package test jpk/builtin` |

Things worth knowing about those:

- **Clippy is strict.** The lints already turn on `pedantic`, `nursery`, and `cargo` as warnings (see `[workspace.lints]` in `Cargo.toml`, with the allowed exceptions listed there), and `-D warnings` makes every one an error. If clippy has an opinion, fix it; don't `#[allow]` it without a reason in a comment. The gate is never left red, including a failure already on `main` that your change didn't cause.
- **Formatting** uses the repo's `rustfmt.toml`: `max_width = 125`, `merge_derives = false`. `cargo fmt` and move on.
- **Clippy runs on Windows and macOS too.** Code behind `cfg(windows)` or `cfg(target_os = "macos")`, and helpers whose only caller is Linux-gated, never meet a Linux clippy, and every round trip through CI costs about 25 minutes. Before you push, lint the Windows target from Linux with the stub compiler in `tools/dev/stub-clang`: clippy never links, so a script that answers cc-rs's family probe as clang, reads its `@response` files, and touches the object it was asked for is all the C++ side needs. `rustup target add x86_64-pc-windows-gnu`, then:

  ```sh
  CC_x86_64_pc_windows_gnu=$PWD/tools/dev/stub-clang CXX_x86_64_pc_windows_gnu=$PWD/tools/dev/stub-clang \
    L3I_UNVERIFIED_TOOLCHAIN=1 CARGO_TARGET_DIR=target/winclippy \
    cargo clippy --workspace --all-targets --all-features --target x86_64-pc-windows-gnu -- -W clippy::pedantic -D warnings
  ```

  macOS can't be cross-checked; read its `cfg` code by eye, remember APFS is case-insensitive and refuses non-UTF-8 file names, and gate such tests `target_os = "linux"`.
- **MSRV** is read from `rust-version` in `Cargo.toml` (`msrv: auto`). The MSRV check uses `L3I_UNVERIFIED_TOOLCHAIN=1` because the installed clang and lld may not match rustc's LLVM major; `cargo check` does not link, so cross-language LTO is not involved.
- **Tests must not depend on the platform.** No Linux path separators, no case-sensitive filesystems, no non-UTF-8 names: compare resolved paths as paths, keep case twins off disk, and gate symlink tests with `#[cfg(unix)]`.

For day-to-day work, the faster loop:

```sh
cargo check --workspace --all-features                          # what rust-analyzer sees
cargo clippy --workspace --no-deps --all-features --all-targets
cargo nextest run --workspace --all-features                    # if you have cargo-nextest
cargo hack check --feature-powerset --no-dev-deps               # if you have cargo-hack
```

The `cargo hack` run checks every feature combination. CI doesn't, so it's on you when you touch `#[cfg(feature = ...)]`.

## The test suite

Cargo links the application and one test binary, `integration`. Rustdoc runs the examples
separately, including the ones that must fail to compile. The test crate (`tests/main.rs`)
loads the library and program module trees under `unit` and `program`, so Rust discovers
private tests at their definitions. A test edit leaves the production library and executable
alone. CLI tests can still launch the executable through `CARGO_BIN_EXE_jess`.

Put tests of public behavior under `tests/<area>/` and declare each new file in that area's
`mod.rs`. Keep private tests beside the implementation. Inside the harness, `jess::` names
the same modules the private tests exercise. Use a doctest to prove what another crate can
access through the public API.

| Module | Under | Covers |
| --- | --- | --- |
| `cli` | `tests/cli/` | The `jess` binary end to end, one module per file, parsing its `--format json` output |
| `host` | `tests/host/` | The application kernel: frames, the input phase, restart |
| `runtime` | `tests/runtime/` | Script domains: lifecycle, scheduling, events, workers, services |
| `input` | `tests/input/` | The action graph and the evaluator, against a golden document |
| `render` | `tests/render/` | The render graph IR, against golden dumps |
| `shader` | `tests/shader/` | The shader IR: builder, validation, folding, and WGSL goldens, every lowered module checked by naga |
| `gpu` | `tests/gpu/` | The GPU, behind the `gpu` feature, on whatever adapter the machine has: resources read back as written, and passes drawn and read back pixel by pixel |
| `lua` | `tests/lua/` | Everything Luau sees: `audio_codecs`, `audio_device`, `audio_extension`, `contracts`, `gpu`, `kernel`, `lua_api`, `luau_style`, `network_capability`, `package` (with `application` and `workspace` under it), `script_support`, `shader`, and `stdlib` |

A filter matches anywhere in a test's path. Prefer the smallest one that proves a change, then widen:

```sh
cargo test --test integration lua::package::      # packages, resolution, targets, workspaces, applications
cargo test --test integration cli::               # the binary, end to end
cargo test --test integration lua::luau_style::   # @jess/style over every .jsl under src/ and tools/,
                                                  # the site's luau blocks, the definitions, jpk/builtin's suite
cargo test --test integration -- runtime:: host:: input::
cargo test --test integration -- render:: shader:: lua::shader::
cargo test --test integration cli::workspace::    # one file
```

Tests that would open a real window run only where `JESS_WINDOW_TESTS` is set, on a desktop; everywhere else they say they skipped. GPU tests run on whatever adapter the machine has, a software one included, which is how CI runs them on Linux.

If you add a command, test it through the binary. If you add a member to the `jess` global, `only_generic_members_are_installed` in `tests/lua/contracts.rs` is where its name is pinned, and `jess luau-types` must stub it.

## Luau types and goldens

- **Type checks** need nothing installed. The suite type-checks the built-in package, the contract fixtures, and the shader corpus against the generated definitions, through l3i's embedded Luau frontend: `jess.d.jsl` loaded as definitions, `require` resolved through the stubs as the `.jessrc` aliases resolve it, every module strict (`tests/lua/common/mod.rs`, `type_check`). Nothing type-checks `src/lua/stdlib/` or the `jess init` template; when you change one, check it with `common::type_check` in a throwaway test, and don't commit the throwaway.
- **The style gate** is `cargo test --test integration lua::luau_style::`: [`@jess/style`](@/docs/contributing/luau-style.md) over every `.jsl` under `src/`, `tools/`, and `jpk/builtin`, every ```` ```luau ```` block on this site, and the definitions `jess luau-types` writes. Any finding fails it.
- **`JESS_BLESS=1`** rewrites the goldens (`tests/input/golden`, `tests/render/golden`, `tests/shader/golden`) from the current run instead of comparing against them. Bless only when every change to the output is intended, and say why in the commit.
- **The built-in package** is embedded byte for byte: adding a file to `jpk/builtin` means adding it to `FILES` in `src/lua/builtin.rs`, or `the_embedded_built_in_package_is_its_source` fails.

## Disk space

`target/` gets big. `--all-features` builds, release builds, and `cargo doc` add up to tens of gigabytes fast. Check `du -sh target` around heavy work and `cargo clean` past roughly 12 GB unless the current work needs it. Scratch data goes under `target/` and is deleted when the task is done.

## The docs site

The docs are a Jess workload, end to end. The generator is a package built on Jess, `org.dreamweave.site`, and `tools/site` is a small package of two command targets that drive it over `site/`. Each target declares the capabilities it needs and nothing more, so `--trusted` grants exactly those.

The repository is a [workspace](@/docs/cli/workspace.md): `jess-workspace.toml` lists `jpk/builtin` and `tools/site`, and `jess.lock` pins the generator they depend on and keeps it, as a JPK, in `.jess/packages`. From the repository root (`run` and `test` work from anywhere inside it):

```sh
jess workspace sync --locked                               # restore the pinned generator from its publisher
jess workspace run --trusted jess-site-build               # production build into site/public
jess workspace run --trusted jess-site-build -- target/site # another output folder
jess workspace run --trusted jess-site-serve               # dev build, http://127.0.0.1:63333/, rebuild on edits
jess workspace run --trusted jess-site-serve -- 0.0.0.0 8080
jess workspace test org.dreamweave.jess                    # the built-in package's tests, from source and packed
```

The generator renders Markdown through its template layer, compiles Sass, copies static assets, and writes the search index and sitemap. No Zola, Node, or Python is in the path.

The `serve` target builds into `target/site-dev` with `base_url` as `/`, so CSS, scripts, search, and documentation links stay on the local server, and serves it over HTTP/1.1 from one nonblocking loop on `@dream/tcp`: GET and HEAD, a folder's `index.html`, `404.html` for what isn't there. It polls site content, templates, assets, configuration, and the API source folders about three times a second and rebuilds when a name, size, or modification time changes; a build that fails prints why and leaves the last good one served. Changes embedded in the Jess binary require rebuilding that binary and restarting the server; restart it after changing `tools/site/` as well. It is a dev server and is not meant to face the internet.

Build it for any docs or documented-behavior change. Link between pages with source paths such as `@/docs/scripting/packages.md`; the generator resolves those against the configured site URL, and passes one it can't resolve through as written, so a deleted page leaves a dead link rather than a failed build: grep for its path. Examples on the site are run against the real binary before they are written down, and every ```` ```luau ```` block passes the style gate.
