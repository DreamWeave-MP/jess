---
title: 'jess run'
description: 'Run a Luau script with the jess API, optionally with packages activated.'
weight: 40
extra:
  kind: reference
---

{{ api_signature(value="jess run [--package PACKAGE]... [--package-path FOLDER]... [--layer ID]... [--capability NAME]... | --trusted] [--profile | --emit-asm FILE | --disassemble FILE] [--max-heap SIZE] <SCRIPT> [ARGS]...") }}

{{ api_signature(value="jess <SCRIPT>.jsl [ARGS]...") }}

Runs a Luau script with the whole jess API loaded. The second form, a `.jsl` path where a command would go, runs the script as a program: trusted, with every capability, which is what a shebang line hands jess ([below](#running-a-script-as-a-program)).

| Argument / option | Does |
| --- | --- |
| `<SCRIPT>` | The script to run, by its path, a `.jsl` file. A missing one is `error: 'nope.jsl' isn't a file`; any other extension is `error: 'script.lua' isn't a .jsl file: jess runs .jsl sources, and nothing else`. |
| `[ARGS]...` | Everything after the script, passed to it as strings. Flags here belong to the script, not to jess: `jess run fix.jsl --verbose` hands `--verbose` to `fix.jsl`. |
| `--package PACKAGE` | Activate a [package](@/docs/scripting/packages.md), a Package Source folder or a `.jpk`, before the script runs (repeatable). Its exports are then `require`-able by the script, and the activated layers' entrypoints have run. |
| `--package-path FOLDER` | A folder of packages to find layers and dependencies in (repeatable): each Package Source folder and `.jpk` directly inside it, opened only when one is needed. A package named with `--package` is chosen over one found here; two found for one need are an error. |
| `--layer ID` | Activate only this layer of the packages, and the layers it requires (repeatable). Without any, every layer the packages named with `--package` declare. A package path chooses nothing by itself: with only `--package-path`, name a layer, or the error lists what the path holds, `error: a package path offers packages without choosing any: name one with --package, or a layer with --layer; found packages/greeter.jpk (layers: example.greeter)`. |
| `--capability NAME` | Grant the script a capability it doesn't hold by default (repeatable): `filesystem.read`, `network.transport`, and the rest of the [list](@/docs/reference/capabilities.md). A name no part of jess declares is an error, not a grant of nothing. |
| `--trusted` | Grant the script every capability, the same as running it as a program with `jess script.jsl`. Can't be combined with `--capability`: it is all of them. |
| `--profile` | After the script, print its call, sampling, and native-block statistics. |
| `--emit-asm FILE` | Write the native assembly generated for the script to `FILE`, without running it. |
| `--disassemble FILE` | Write the script's Luau bytecode, as text, to `FILE`, without running it. |
| `--max-heap SIZE` | Cap the script's Luau heap at `SIZE`: bytes, or a whole number with `K`, `M`, `G`, or `T` (`512M`, `2G`; each 1024 of the one before, and `MiB` or `MB` read the same). See [a heap ceiling](#a-heap-ceiling). |

Plus the [global options](@/docs/cli/global-options.md).

## Running one script

```sh
jess run args.jsl dave --loud
```

The script's arguments arrive two ways:

- as `...`, the script's varargs: `local name, flag = ...`
- in the global `arg` table: `arg[1]`, `arg[2]`, ..., with the script's own path in `arg[0]`

Each run has its own `arg` table. Loose files loaded by relative `require` share that table and are cached for that run, even when a callback loads them later. Package exports stay shared across the VM. Pass arguments to an export explicitly when they vary between runs.

```luau
--!strict
-- args.jsl
local name, flag = ...

print('greeting', name, 'with', #arg, 'args; I am', arg[0], flag)
```

```text
greeting	dave	with	2	args; I am	args.jsl	--loud
```

The globals are Luau's libraries, `jess`, `arg`, `print`, and `require`. Under `jess run`, `require` finds files relative to the script (`require('./lib/util')`, trying `util.jsl` then `util/init.jsl`), jess's own modules (`@jess/log`), L3i's (`@dream/fs`), and the exports of `--package` packages. Nothing else: there is no search path, and a name nothing provides is `module not found`. [Your First Script](@/docs/scripting/intro.md) starts from here.

## Running with packages

`--package` resolves the packages' layers into a plan and activates it before the first line of the script runs: their exports resolve through `require`, and the activated layers' entrypoints run, in order:

```luau
--!strict
-- hello.jsl
local greeter = require '@greeter'

print(greeter.greet 'world')
```

```text
$ jess run --package greeter.jpk hello.jsl
Hello, world.
```

A plan that doesn't resolve stops the run before anything has started. An entrypoint is admitted against what the script holds (below): one that requires more stops the run before anything is activated, naming the entrypoint, its layer, and its package. `jess package graph` shows what each requires without running anything, and `--layer` picks the layers you want when a package declares more than you need:

```sh
jess run --package greeter --layer example.greetings hello.jsl
```

## The folder's packages

A folder of scripts that all run with the same packages says so once, in a [workspace file](@/docs/cli/workspace.md#the-workspace-file) at its root:

```toml
# jess-workspace.toml
manifest_version = 1

[workspace]
members = []

[scripts]
packages = ["greeter.jpk"]
```

```text
$ jess run hello.jsl
Hello, world.
```

With no `--package`, `--package-path`, or `--layer` on the command line, `jess run` reads the `[scripts]` table of the nearest `jess-workspace.toml` in the script's folder or above it and runs with what it names: `packages`, `package_path`, and `layers`, each as the flag of that name takes it, as paths below the workspace file. Name anything on the command line and the table is not read. No workspace file, or one without the table, and the script runs with no packages, as it always has. [`jess test`](@/docs/cli/test.md) and [`jess check`](@/docs/cli/check.md) read the same table.

The table belongs to `jess run`. A script [run as a program](#running-a-script-as-a-program) holds everything and reads no table, and on Unix a workspace file that isn't yours alone to write is passed over; [the workspace file](@/docs/cli/workspace.md#the-workspace-file) has both rules.

## Running a script as a program

A `.jsl` file can be an executable. Put a shebang line at the top, make it executable, and run it like any other program:

```luau
#!/usr/bin/env jess
--!strict
local process = require '@dream/process'

print(`Hello, {process.env 'USER' or 'stranger'}.`)
```

```text
$ chmod +x greet.jsl
$ ./greet.jsl
Hello, dave.
```

The kernel handles the shebang: Luau has no notion of one, so jess blanks that first line before compiling, newline kept, and line numbers in errors and tracebacks still match the file. `jess check`, `jess test`, `@jess/style`, and a module another file requires take the line the same way.

What the shebang hands jess is `jess ./greet.jsl`, and a `.jsl` path where a command would go runs the script **as a program: trusted, with every capability.** No `--capability process.environment` was needed above. The reasoning is the shell's: you made the file executable and ran it, the same decision you make for any program, and a loose script has no manifest in which to declare what it needs. `jess run script.jsl` grants only the default terminal and device capabilities listed below; `jess run --trusted script.jsl` grants all of them. A shebang can name either: `#!/usr/bin/env -S jess run --capability filesystem.read` adds a filesystem grant to the defaults, on systems whose `env` takes `-S`.

The program form takes no other flags: everything after the script is the script's. A package is a different thing, with a manifest that declares what each command needs; see [`jess package run`](@/docs/cli/package.md#jess-package-run).

{% usage_note(title="Trusted means trusted") %}
The program form, and `--trusted`, give a script every capability in the [table](@/docs/reference/capabilities.md): it reads and writes your files, your environment, and the network as you. Use it for scripts you wrote or chose to install. `jess run` grants the default terminal and device capabilities and names a missing capability when code reaches for one; `jess check` reads it without running anything. On Windows, dropping a `.jsl` onto `jess.exe` is the program form too.
{% end %}

## Reading standard input

A script that holds `process.stdio`, as any you run does, reads stdin through `@dream/process`. This one reads a pipeline to its end, or a person until they send end of input:

```luau
--!strict
local process = require '@dream/process'

local input = assert(process.openStdin())

while true do
  local line, message, kind = input:readLine()

  if kind == 'wouldBlock' then
    input:wait(1000)
  elseif message then
    error(message)
  elseif line == nil then
    break
  else
    print(`read {line}`)
  end
end

input:close()
```

`readLine` never blocks; `wait` is where a script chooses to, for at most a minute at a time. To ask a question, `process.write('stdout', 'Name: ')` first, then read the same way.

A line is bytes without its LF and any CR before it, and an invalid UTF-8 byte stays what it is, since nothing here assumes the input is text. `''` is an empty line and `nil` alone is end of input, so the two never get confused, and a final line with no newline still arrives. Lines are bounded, at 64 KiB unless you ask for up to 1 MiB: past the bound, `readLine` returns `nil, message, 'invalidInput'` and the next call carries on with what is left of the line, so call until a line comes back to skip it. For bytes rather than lines, `input:read(maxBytes)` returns them unchanged, and short reads are normal.

Timers need frames, so a script has none: [`@jess/timer`](@/docs/api/timer.md) raises here and says so. To wait for time, `process.sleep(seconds)` blocks the script (fractions allowed, never past its time limit; no capability needed), and `os.clock()` measures deadlines and backoff against it, which is what a retry after `429 Too Many Requests` needs. Luau's `os.clock()` is a monotonic wall clock, not the CPU time conventional Lua's is, so the time a script spends asleep counts. For time and sockets together, use [`net.run` and `net.sleep`](@/docs/api/net.md). An [application](@/docs/scripting/applications.md#standard-input) reads stdin without ever blocking its frames.

## Capabilities

A script you run is yours, so it holds what you already have: its terminal (`process.stdio`, for `@dream/process`'s `write` and `openStdin`), the input devices in front of you (`input.actions`, `input.observe`, `input.configure`), the GPU (`gpu.device`), the screen (`gpu.window`), and the speakers (`audio.output`). Everything else is a flag away and denied without one, with the function and the capability named:

```text
$ jess run read.jsl
error: dream.fs.readFileString: needs the 'filesystem.read' capability, which this runtime does not grant
$ jess run --capability filesystem.read read.jsl
```

A script can ask instead of trying: [`jess.granted`](@/docs/api/jess.md#jess-granted) says whether it holds a capability, so a tool can explain which flag it wants rather than fail halfway. [Capabilities](@/docs/reference/capabilities.md) lists every name, what asks for it, and what grants it.

There's no script domain under `jess run`, so `jess.worker.spawn` and `jess.context.bind` refuse: `worker.spawn: needs a ScriptDomain, and none owns this runtime; jess run, jess test, and command targets run scripts outside one. An application target runs its code in one: jess init --application writes one, and jess package run runs it`. Those belong to [applications](@/docs/scripting/applications.md) and embedding hosts.

## Looking at the code

Three flags for finding out what Luau is doing, none of which needs another tool:

- `--profile` runs the script and then prints how it spent its time: calls, samples, and which native blocks ran. It is the first thing to reach for before writing `--!native` on anything; [Performance](@/docs/scripting/performance.md) says how to read it.
- `--emit-asm FILE` writes the native code the script would compile to, and doesn't run it.
- `--disassemble FILE` writes the bytecode as text, and doesn't run it.

## A heap ceiling

A script that holds more than you meant it to normally finds out from the operating system, which ends it however it ends things. `--max-heap SIZE` finds out first: the VM's allocator refuses any growth past `SIZE`, and the allocation that asked fails with Luau's own `not enough memory`. It is an error like any other, so `pcall` catches it, and the script carries on with what it had:

```luau
--!strict
-- hoard.jsl
local held: { buffer } = {}

-- buffer.create throws once the heap is at its ceiling; what was held before stays held.
local ok, problem = pcall(function()
  for index = 1, 256 do
    held[index] = buffer.create(1024 * 1024)
  end
end)

print(ok, problem, `{#held} MiB held`)
```

```text
$ jess run hoard.jsl
true	nil	256 MiB held
$ jess run --max-heap 64M hoard.jsl
false	not enough memory	62 MiB held
```

Uncaught, it stops the run like any error, and jess says which limit it was, `error: Lua memory limit exceeded`, exiting `1`. The script can't raise its own ceiling: catching the error frees nothing it still holds, and the next allocation past the line fails the same way.

The ceiling counts everything in the Luau heap, the 700 KiB or so jess's own setup of the VM takes included, so a ceiling below that fails before the script's first line. It doesn't count what native services hold outside the heap: [shared buffers](@/docs/contributing/script-domains.md#workers-cheap-parallel-luau) have budgets of their own. Each runtime also has a separate 64 MiB budget for native `@dream/compute` tensors. Luau buffers passed to a program still count toward the heap. Without the flag there is no Luau heap ceiling. [`jess test`](@/docs/cli/test.md), [`jess package run` and `jess package test`](@/docs/cli/package.md), and [`jess workspace run` and `jess workspace test`](@/docs/cli/workspace.md) take the same flag, and under an application every VM, each worker's included, has a ceiling of its own the same size.

## Output

`jess run` doesn't print a structured document. What you see is whatever the script `print`s, as it prints it, and what [`@jess/log`](@/docs/api/log.md) writes to stderr as JSON lines. A script's first returned number, an integer from 0 to 255, is the exit status; other return values are ignored.

## Errors

A script that raises an error stops the run, prints the error on stderr, and exits `1`:

```text
error: err.jsl:1: boom
```

Anything the script already wrote stays written.

A script isn't sandboxed beyond its capabilities: grant it `filesystem.write` and it can write any file you can, which is the point. Read a script before you grant it anything.

## Related

- [`jess test`](@/docs/cli/test.md) runs modules that return a test suite, with the same capability rules.
- [`jess package run`](@/docs/cli/package.md#jess-package-run) runs a package's command target: the same thing as `jess run` with the package's layers activated, except that the target's manifest, not the command line, says what it needs.
