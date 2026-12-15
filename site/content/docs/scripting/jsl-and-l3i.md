---
title: 'JSL, Luau, and L3i'
description: 'Which language and libraries a Jess script receives, and where the dialect is specified.'
weight: 15
extra:
  kind: guide
---

Jess runs Luau source in `.jsl` files through L3i. The extension identifies a Jess script; it is not a different spelling for a Roblox script. A script has Luau's language and standard libraries, L3i's dialect and `@dream/*` primitives, and Jess's own runtime and package APIs. Roblox services and object APIs do not come with Jess.

## The language and the dialect

Ordinary Luau syntax works in a `.jsl` file. L3i also accepts syntax that it lowers to ordinary Luau before compilation. For example, save this as `select.jsl`:

```luau
--!strict
local Values = { 1, 2, 3, 4 }
local doubled = [for item in Values if item > 2 => item * 2]

print(table.concat(doubled, ', '))
```

`jess check select.jsl` checks it; `jess run select.jsl` prints `6, 8`. The comprehension builds a dense list from the accepted elements. It is syntax handled by L3i's frontend, not a global function named `for` or a Roblox API. The matching fixture is `tests/fixtures/docs/jsl-dialect.jsl` in the Jess repository.

The L3i dialect reference specifies [comprehensions, generators, reducers, and sinks](https://DreamWeave-MP.github.io/l3i/docs/dialect/#comprehensions), [slices](https://DreamWeave-MP.github.io/l3i/docs/dialect/#slices), and [record patterns](https://DreamWeave-MP.github.io/l3i/docs/dialect/#record-patterns), including their lowering, restrictions, and error cases. It describes L3i's published documentation; use the definitions and checks from the Jess version you actually run to verify version-specific behavior.

L3i 4.0 adds `match` with guards, safe navigation (`?.`, `?[`, `?:`), nil defaults (`??` and `??=`), `local … else … end`, the `first` and `keyed` reducers, and named buffer layouts with `layout`. A module can use `export local`, `export const` and `export function` to return a frozen table of its exports. The `@noinline` attribute keeps a function out of the inliner.

The first chunk loaded into an environment seals its globals, the Luau libraries and the string and vector metatables. Keep mutable state in locals or in a table your module owns. `setfenv` is gone. Reading the environment with `getfenv` leaves builtin fast paths enabled.

## The APIs

- Luau provides values, tables, functions, buffers, and its standard libraries. [Luau's documentation](https://luau.org) explains the language.
- [L3i's `@dream/*` modules](@/docs/api/l3i.md) provide primitives such as filesystem, bytes, networking, and process access. Jess gates operations that require authority.
- The [`jess` global](@/docs/api/jess.md), its `@jess/*` runtime modules, and the built-in package provide Jess's domains, application services, codecs, tools, and other APIs. Package exports add application-specific behavior on top.

Use [`@jess/script`](@/docs/api/script.md) to instantiate a script from a file or package. Use
`@dream/sandbox` for source strings. Grant `script.compile` to call `sandbox.compile(name, source)`.
A template runs with `sandbox.create(options):run(template, ...)`. Supply modules by value in
`options.modules` or factories in `options.factories`. Each factory receives `options.data` once
per instance. The instance can require its base libraries and supplied modules. It shares the
caller's VM and heap. Neither API makes injected code or handles safe to give to untrusted code.

Both APIs use one pool per VM with up to 512 live templates and 64 MiB of native storage for
retained source and bytecode outside the Luau heap. Each source can be up to 4 MiB.

Use `require '@dream/compute'` for CPU array math. A slot describes the shape of an input. Combine slots and constants into an expression, compile it once, then run it on different buffers or immutable tensors. Workers get their own programs and budgets. Each runtime allows 64 MiB shared by native tensors, prepared weights, temporaries and scratch space, 4,096 expression nodes and 512 programs. Each call runs on the calling thread.

Use `require '@dream/crypto'` for authenticated encryption, signatures, key agreement, HKDF and Argon2id passwords. Keys are handles. A runtime may hold 4,096 live keys. One password operation may use up to 256 MiB, or the runtime's [heap ceiling](@/docs/cli/run.md#a-heap-ceiling) if smaller.

An editor's types are generated for one installed Jess. [Editor Setup](@/docs/getting-started/editor-setup.md) explains how to generate and refresh them. The type checker and runtime are separate: check code before running it, and remember that a successful check cannot grant a capability or guarantee a file exists.
