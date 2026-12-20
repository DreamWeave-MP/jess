---
title: 'Applications'
description: 'Application targets: managed modules loaded into one ScriptDomain, host callbacks, named events, domain-local interfaces that later packages override on purpose, and windows.'
weight: 50
extra:
  kind: guide
---

A command target is a script with a package around it: it runs, it returns, it's done. An **application target** keeps running. jess builds it a host of its own, loads the managed modules of every package in its graph into one [ScriptDomain](@/docs/contributing/script-domains.md), and drives frames until the application says it's finished.

A game, an editor, and a launcher are all "some packages, some callbacks, some frames"; what the callbacks mean is the packages' business.

## The manifest

Two tables, both already in the manifest format you know:

```toml
[managed.inventory]
module = "src/inventory.jsl"
interface = "game.inventory"

[targets.game]
kind = "application"
entry = "src/main.jsl"
```

`[managed.<id>]` can sit in any package, not only the one with the target. Every package the target's graph selects gets its managed modules loaded. `module` is a private file: it doesn't need to be in `[modules]`, and other packages can't `require` it. Its own package's files can, relatively, and they get the instance the loader ran: a managed module loads once per domain, like any package module. `interface` is optional. Leave it out and the module is handler-only.

`[targets.<id>]` with `kind = "application"` names the entry and declares capabilities, exactly like a command target.

## A managed module

A managed module returns a table. That table is the whole contract: no globals, no registration calls.

```luau
--!strict
local journal = require('@example/journal')

local inventory = {
  getArmorType = function(item: string): string return 'light' end,
  getWeight = function(item: string): number return 30 end,
}

return {
  on = {
    host = {
      startup = function() journal.write('inventory startup') end,
      update = function(deltaSeconds: number) end,
    },

    event = {
      playerDied = function(payload: { player: string })
        journal.write(`inventory drops {payload.player}'s loot`)
      end,
    },
  },

  interface = inventory,
}
```

`on.host` holds the callbacks the host calls. These names, and no others:

| Callback | Called | With |
| --- | --- | --- |
| `load` | once, after the application's entry has run | nothing |
| `startup` | once, when the application starts | nothing |
| `fixedUpdate` | zero or more times a frame, one fixed step each (see [frames and steps](#frames-and-steps)) | the step in seconds |
| `update`, `lateUpdate` | once a frame | the frame's seconds |
| `input`, `renderPrepare`, `onDemand` | when the host asks | whatever the host passes |
| `shutdown` | once, when the application stops or restarts | nothing |
| `interfaceOverride` | once, by the loader, if this module's interface replaces another | the table it replaces |
| `reloadRequested`, `saveState`, `loadState`, `reloadFailed` | around a [reload](#reloading) | see there |

`on.event` holds handlers for **named events**, keyed by event name. Names are case-sensitive strings of up to 256 bytes; dots and anything else go in quoted keys, `['game.playerDied'] = function(payload) ... end`.

`interface` is a plain table, and it is required exactly when the manifest declares an `interface`.

Everything is checked when the module returns, before anything is bound, and a mistake stops the launch naming the package, the managed id, the file, and the key:

```text
error: org.example.app target app failed to load:
error in org.example.app:app during load: managed 'main' of org.example.app (org.example.app@1.0.0/src/main.jsl): on.host.updat is not a host callback; expected load, startup, fixedUpdate, update, lateUpdate, input, renderPrepare, onDemand, shutdown, interfaceOverride, reloadRequested, saveState, loadState, reloadFailed
```

There is no "unknown key, probably fine". `on.host.event` is refused, because raw events are [`@jess/context`](@/docs/api/context.md)'s and named ones go in `on.event`. `timer` is refused because a timer is scheduled, not declared: [`@jess/timer`](@/docs/api/timer.md) runs it in the context that scheduled it. `message` is refused because nothing in the kernel dispatches that phase yet, and a handler that never runs is worse than an error. A handler that isn't a function, an `on.event` keyed by a number, an interface the manifest doesn't declare, a declared interface the module didn't return, and an `interfaceOverride` with no interface to override all fail the same way.

Each managed module gets a context of its own, named `<package>/<managed id>`, scheduling exactly the phases it declared, plus the event phase when it has named events and the timer phase its timers run in. Two modules that both declare `update` are two contexts with one handler each; nobody's handler replaces anybody's.

## How an application starts

`jess package run`, `jess workspace run`, and `jess::lua::package::launch` all do this, in this order:

1. **Check the grant.** A capability the target declares and you didn't grant stops it here, before anything is built.
2. **Build the host.** One `Host`, one domain, holding exactly the target's capabilities.
3. **Resolve, admit, mount, activate.** Inside the domain's load, the target's package resolves with its dependencies (lock pins and package paths as for any target), every layer it declares is planned, and every entrypoint's capabilities are checked against what the target declares; only then is the plan mounted in the domain's one primary runtime. Up to here no package code has run. Then the layers' entrypoints run, as for any activation.
4. **Load the managed modules.** Packages in dependency order (a package after everything it depends on; among packages free to go next, the smallest id first), each package's modules by managed id. Each module runs, its return value is checked, its context is declared, and its handlers are bound.
5. **Compose the interfaces**, in that same order (below), and publish them all at once.
6. **Run the entry**, the target's private `entry`, with the target's arguments as `...` and `arg`. It runs inside the domain, after the interfaces exist, so it can look them up. What it returns is ignored: an application's status comes from `application.exit`.
7. **`load` handlers**, then **`startup` handlers**, then frames.

The order is the plan's, never the order you listed packages in or the filesystem listed them. A failure in steps 3 to 7 stops the launch, listing every failure the load reported, each by the module's context (or the application's, for a module that wouldn't load) and where its handler was defined; a failure in a `startup`, `update`, or event handler is reported and the application runs on, as any domain does.

## Interfaces

An interface is a plain Luau table, published under an id, for the code in one domain:

```luau
--!strict
local interfaces = require('@jess/interfaces')

local inventory = interfaces.get('game.inventory')
print(inventory.getArmorType('cuirass'))
```

`interfaces.get` raises for an id nobody provides, naming what the domain does have and where you asked; `interfaces.tryGet` returns `nil` for an interface that is genuinely optional. Both work once composition is done: in the entry, in any handler. Asking while modules are still loading is an error that says so, because a half-built registry is a lie.

Interfaces are **domain-wide on purpose**. Any code in the domain can look up any interface; that's what they're for. It isn't a hole in [`require`'s rules](@/docs/scripting/packages.md#modules-and-require): those still decide which modules a package can load, and an interface only exposes the table its provider chose to return. They are also **domain-local, full stop**. They are tables in one Luau VM. A worker has none, another domain has its own, and nothing is proxied, copied, or serialized. Domains talk in events.

### Overrides

When several managed modules provide the same id, the later one in load order wins. Load order is dependency order, so the package that depends on another is the one that overrides it, which is almost always what you meant. Two providers that don't depend on each other are ordered by package id; if that isn't what you want, make one depend on the other and say so in the manifest.

Notice what that means: position in the load order is the whole of the authority to override. Any package in the graph that declares the same id and loads later replaces the earlier provider, with no say from it and no `interfaceOverride` needed. The graph is yours, and so is reading what it claims: `jess package inspect` lists every `[managed]` interface a package provides.

Winning replaces the whole table. jess merges nothing. A provider that wants to keep some of what it replaces says which parts, in `interfaceOverride`:

```luau
--!strict
type Inventory = {
  getArmorType: (item: string) -> string,
  getWeight: (item: string) -> number,
}

local armor: { getArmorType: (item: string) -> string, getWeight: ((item: string) -> number)? } = {
  getArmorType = function(item: string): string return 'heavy' end,
}

return {
  on = {
    host = {
      interfaceOverride = function(previous: Inventory)
        armor.getWeight = previous.getWeight
      end,
    },
  },

  interface = armor,
}
```

The rules:

- `interfaceOverride` runs once per replacing provider, immediately before its table is published, with the **effective** previous table: if three packages chain, the third sees what the second kept.
- The first provider of an id has nothing to replace, and its `interfaceOverride` is never called.
- Without `interfaceOverride`, the previous table is simply gone. Copy, wrap, or drop members as you like; it's your table.
- An `interfaceOverride` that raises stops the launch, naming the provider and the id. Nothing is published, so nothing can see a half-overridden interface.
- Once a provider's turn is done, its table is frozen, like a package export. A consumer can't monkeypatch an interface for the whole domain, and neither can the next provider: it gets `previous` to read, not to edit.

Overrides happen once, at load. Swapping an interface while the application runs is not a thing yet.

## Named events

```luau
--!strict
local events = require('@jess/events')

events.emit('playerDied', { player = 'Rowan' })
```

`emit` queues the event and returns. No handler runs inside `emit`, so emitting from a handler never re-enters one. The domain's next event drain, at the end of the current frame, delivers it to every handler bound to that name, in context order (load order). Events are delivered in the order they were emitted. One emitted while the queue drains waits for the next drain, which means the next frame. A handler that raises is reported, attributed to its context and event, and the next handler runs anyway. An event nobody handles is counted in the frame's report and dropped; nothing waits for a listener that will never come.

The queue is bounded: 65,536 waiting events and 64 MiB of payload, counting the storage of every value, not only strings and buffers, with at most 4,096 delivered per drain and the rest left, in order, for the next frame. An event that doesn't fit makes `emit` raise, and is reported; nothing is dropped behind your back, and a handler that answers every event with two more hits the wall in a few frames instead of taking the machine down with it.

The payload has to be **transferable**: nil, booleans, numbers, strings, vectors, buffers, and tables of those, nested at most 32 deep. No functions, no userdata, no threads. It's copied when you emit, and every handler of the event gets the same frozen table, or, when it holds a buffer, a frozen table and buffers of its own: one handler can't change what the next one reads. The same rules hold whether the event stays in the domain or crosses to another one, so an event that works locally doesn't break the day a host routes it somewhere. A payload that can't cross raises, naming the path to the problem:

```text
payload.onDeath: a function can't cross a worker or event boundary
```

A table that contains itself is refused the same way, as too deep, with a path that repeats until you notice.

Script events and host callbacks never meet. `events.emit('update')` delivers to `on.event.update` handlers if there are any, and never runs an `on.host.update`. `events.emit('interfaceOverride')` is just an event with a silly name. A script can't enter a host phase at all; the host owns the scheduler.

One named event comes from the host rather than from a script: [`jess.window`](@/docs/api/events.md#jess-window), posted when something happened to one of the application's windows. It is delivered like any other, at the frame's drain, to `on.event['jess.window']` handlers; [A window](#a-window) handles one.

### Between domains

Each domain has its own queue, and nothing is broadcast. A host that wants one domain's events in another routes them, explicitly, by name:

```rust
// Every `playerDied` the game emits is also posted to the server, as its payload.
game.domain().route("playerDied", server.domain().mailbox()?)?;
```

A native host can also post a named event into any domain from any thread with `DomainMailbox::post_named`. Either way it is stamped with the recipient's generation, so a restart drops what was queued for the old code. Interfaces never cross; only the event's payload does. A routed copy leaves when the event is emitted, not when the emitter's frame or load finishes: one emitted during a load that later fails has already been posted.

## Timers

[`@jess/timer`](@/docs/api/timer.md) runs a callback after a delay or on an interval, on the application's frames:

```luau
--!strict
local timer = require '@jess/timer'

return {
  on = {
    host = {
      startup = function()
        timer.after(250, function()
          print('a quarter of a second in')
        end)

        local saves = 0
        local autosave
        autosave = timer.every(30000, function()
          saves += 1
          print('saving')
          if saves == 3 then autosave:cancel() end
        end)
      end,
    },
  },
}
```

Due timers run after `lateUpdate` and before the event drain. A timer's time is the sum of the frames' deltas, so `--frames` and a replaying host see the same order every run. A repeating timer fires at most once a frame and skips what it missed, so a long stall produces one call rather than a burst. Everything a generation scheduled is gone when it ends: nothing fires after `shutdown`, and a restart starts a new clock from 0.

## Standard input

A frame that waits on a terminal is a frozen window. An application reads stdin by polling: `read` and `readLine` never block, and return `nil, message, 'wouldBlock'` until something has arrived. Under an application `input:wait` raises instead of blocking, and so does `process.sleep`, in its workers as well as its frames: jess has to be able to stop both. A timer is a natural place to poll from:

```luau
--!strict
local application = require '@jess/application'
local process = require '@dream/process'
local timer = require '@jess/timer'

return {
  on = {
    host = {
      startup = function()
        local input = assert(process.openStdin())

        timer.every(50, function()
          local line, message, kind = input:readLine()
          if kind == 'wouldBlock' then return end
          if message then error(message) end

          if line == nil then
            application.exit(0)
            return
          end

          print(`you said {line}`)
        end)
      end,
    },
  },
}
```

The target needs `process.stdio`. Stdin is one stream with one consumer at a time, across every domain and worker in the process, and not a broadcast: a second `openStdin` returns `nil, message, 'wouldBlock'` until the first closes or its generation or worker ends. The open is what's checked. The handle is the authority to read, so passing it to code holding less hands that code the reading. A read still in flight doesn't hold up stopping: the process's one reader thread is left in the terminal read and never calls Luau. See [`@dream/process`](@/docs/api/l3i.md) for raw reads and line bounds.

## Running and stopping

```sh
jess package run game --package-path packages                       # until it stops itself
jess package run game --package-path packages --frames 600          # or after 600 frames
jess package run game --package-path packages --pace unpaced        # as fast as frames finish
jess workspace run org.example.game:game -- some arguments
```

An application stops when:

- its code calls [`application.exit(status)`](@/docs/api/application.md): it stops after the current frame, and `status` is the process's exit status;
- `--frames` runs out: status 0;
- you press Ctrl+C: status 130. On Unix SIGTERM does the same, and a signal the process inherited as ignored (a background job's SIGINT) stays ignored; on Windows Ctrl+Break does the same. The second one ends the process immediately, for an application whose shutdown handler is the problem.

Every way out runs the `shutdown` handlers. Diagnostics go to stderr as they happen, one line each, with the context by name, the phase or event, and where the handler was defined. A handler that fails the same way every frame is one line, then `(repeated N more times)` when it stops, at exit, or once a minute while it doesn't:

```text
jess: error in org.example.app/main during update (org.example.app@1.0.0/src/main.jsl:7): org.example.app@1.0.0/src/main.jsl:9: frame two broke
```

### Reloading

An application can load its own code again while it runs, with [`debug.reloadLua()`](@/docs/api/debug.md). Bind it to a key, a menu, or a console command: edit a module, press the key, and the running application has the new code, in the same window.

```luau
--!strict
local debugging = require '@jess/debug'

local project = { title = 'Untitled', tracks = {} :: { string } }
local recording = false

return {
  on = {
    event = {
      ['jess.window'] = function(event: { kind: string, key: string?, pressed: boolean? })
        if event.kind == 'key' and event.key == 'F5' and event.pressed then debugging.reloadLua('F5') end
      end,
    },

    host = {
      reloadRequested = function(): (boolean, string?)
        if recording then return false, 'recording' end

        return true
      end,

      saveState = function() return project end,
      loadState = function(saved: typeof(project)) project = saved end,
      reloadFailed = function(message: string) print(`still on the old code: {message}`) end,
    },
  },
}
```

A reload happens between frames and replaces everything or nothing. Each module may have a say, and none has to:

| Callback | Called | With | Returns |
| --- | --- | --- | --- |
| `reloadRequested` | first, before anything is read | the `reason` given to `reloadLua` | `false` and why, to refuse; anything else allows it |
| `saveState` | once the new code has compiled, in the old code | nothing | what the module's next self gets, or nothing |
| `loadState` | in the new code, after `load` and before `startup`, if something was saved | what `saveState` returned | nothing |
| `reloadFailed` | in the old code, when the new code isn't what runs | the error | nothing |

State is plain values, what a [worker message](@/docs/api/worker.md) can carry. A shared buffer (`@jess/sharedBuffer`) is one of them and isn't copied, so a large dataset crosses a reload for nothing. State goes by the module's managed id. The new code gets what the old code saved, whatever shape that had: a module that changes the shape reads the old one too.

What can go wrong, and what runs then:

- **A module doesn't compile, the manifest is wrong, or `saveState` raises.** The old code never stopped.
- **The new code raises as it loads, or `loadState` raises.** The old code is started again, from the copy the application keeps of what it runs, and its modules get what they saved. A module that would rather start afresh than refuse old state catches that itself.
- **A `startup` handler raises.** That is reported and the application runs on, as at its first start.
- **The old code doesn't start again either.** `jess` keeps the windows open and tries it again every second, until it starts or you press Ctrl+C. Under `--frames` the run ends with the error.

The error is on stderr each time too.

| Kept | Started again |
| --- | --- |
| Windows opened with a `key`, and the GPU device | Every module, handler, interface, and timer |
| What `saveState` returned | Input bindings, which the new code sets up |
| The arguments, the capabilities, and `--pace` | Workers, sounds, sockets, and open files |

A reload grants nothing. A manifest that asks for a capability the application wasn't started with is refused, and a new `fixed_rate`, `max_catch_up`, or `pace` waits for the next start. To reload one plugin or mod and nothing else, run it as a [script instance](@/docs/api/script.md) and make another.

### Frames and steps

Two rates decide an application's time, and different people own them.

**The fixed step is the application's.** `fixedUpdate` runs in steps of one size, whatever happens to the frames around it: physics, a replay, anything whose numbers must come out the same on every machine. The target says how many a second in its [manifest](@/docs/reference/manifest.md#targets), and how many one frame may catch up on after a stall; time past that is dropped rather than owed:

```toml
[targets.game]
kind = "application"
entry = "src/main.jsl"
fixed_rate = 30        # fixedUpdate steps a second, 1 to 1000; 60 if unsaid
max_catch_up = 4       # most steps one frame runs, 1 to 100; 5 if unsaid
```

`fixedUpdate` is handed the step in seconds, so nothing needs to hard-code it. `update` and `lateUpdate` get the real time since the last frame, however long that was.

**The pace is the application's to ask for and the run's to overrule.** How often frames run (input, `update`, the event drain, the commit a window draws) changes nothing about the fixed step. Three paces:

| Pace | Frames |
| --- | --- |
| `display` | As the pacing window's display takes them. The default for a target that declares `gpu.window`. |
| a number, 1 to 1000 | At most that many a second, on a timer. The default for one that doesn't is its `fixed_rate`, so a headless application's frames and steps line up. |
| `unpaced` | As fast as they finish. For benchmarks and tooling. |

Three parties can say which, and the last one wins:

1. The target's manifest, with `pace = "display"`, `pace = "unpaced"`, or `pace = 144`. Without it, the default above.
2. The application's code, at any time, with [`application.setPace`](@/docs/api/application.md#jess-application-setpace): a settings menu's frame limit. It takes effect at the end of the frame that asks, and a restart forgets it, even a request its old code's `shutdown` handler made: the new generation starts from the manifest's pace.
3. Whoever runs it, with `--pace` (or an embedder, through `Application::pacing`). This overrides the other two for as long as it holds; what the code asks for meanwhile is kept, and [`application.pace`](@/docs/api/application.md#jess-application-pace) reports both, so a settings menu can show the player's choice and say it's overridden.

A change of pace never loses or invents time: the next frame's deadline is counted from when the last one began, `update` still gets the real time since the last frame, and the fixed step's accumulated time carries over. Changing it in a burst of frames does nothing worse than change it once.

**Display pacing follows one window.** It is best-effort: jess has no hardware vblank to wait on, only the window's own presenting, so frames follow the display as closely as its swapchain holds them back, not to the refresh exactly. That is the pacing window: the one that asked with [`window:paces(true)`](@/docs/api/gpu.md#windows), or else the first of the application's windows to open. Which window that is is decided once the frame's work is submitted, so a frame that opens, closes, or chooses the pacing window is paced by the one it left. After a frame that gave it something to draw, the host waits for it to present that: it waits for that window to present a frame that drew the commit this frame submitted, so a present that came before the host looked counts, and one of an older commit doesn't, and a window that waits on its display (vsync, the default) can't take a new image until the display has shown one, so the display's refresh is the pace; on a 144 Hz monitor that's 144 frames a second. The wait is never shorter than half a refresh, so a driver whose presenting doesn't wait can't turn it into a spin, and never longer than two, so a minimized or covered pacing window slows the application rather than stopping it. A frame that gave the pacing window nothing to draw is followed a refresh after it began. No other window is waited on, and each window draws on a thread of its own, so a second window that can't draw, or sits on a slower display, holds nothing up.

**Vsync is each window's, and can change while it is open.** [`window:vsync(false)`](@/docs/api/gpu.md#windows) has the window present without waiting for its display, from its next image on; the surface is reconfigured in place, and the window isn't made again. It returns what it resolves to: a surface that offers only waiting (some compositors do) still waits, and says `true`. `window.vsyncState` tells the three apart: what was `requested`, what the surface's modes `resolved` that to, and what the surface is `applied` in now, which lags until the window's presenter has configured it, before its next image. Display pacing goes by the applied one. Vsync and the pace are separate settings: with the pacing window's vsync off, nothing waits on a display, and display pacing becomes a timer at the display's refresh (or the fixed step, where the window system doesn't say how fast its display is). `application.pace().effective` says which: `'display'`, or the rate the timer runs at.

**Frame statistics cost nothing to ask for.** A frame of them is a step: the command line's, or an embedder's `Application::step`, which records its own beginning, delta and work, with `waited` zero since the waiting is the embedder's. [`application.frameStats()`](@/docs/api/application.md#jess-application-framestats) reports frames begun, the last frame's delta, its work, how long the host waited before it, the measured rate, the fixed step, and `interpolation`, how far the domain's time is into the next fixed step (0 to 1), for drawing between the last two. It also says the pacing window's display's `refresh`, and `refreshConfirmed`: whether that is the display the window is on or a guess from the displays there are, as it is for a window not yet mapped. It reads what the host recorded and waits on nothing.

**The host collects garbage in the frame's spare time.** After each frame, once its changes are handed to the windows (which draw on threads of their own), the host runs Luau's incremental collector for a small budget, half a millisecond unless the code sets another with [`jess.gc.setBudget`](@/docs/api/gc.md), so the collector's work happens there rather than in whatever allocation would otherwise have triggered it. It is paced by the heap: nothing while the heap isn't growing, the budget while a cycle runs. It runs whether the frame is early or late against its pace: a frame already behind its deadline still pays the budget, because skipping it would hand the work back to the next allocation, the worst place for it, and a collector that only ran when there was time to spare could fall behind for good under load. The budget is soft (the last step finishes), and `frameStats().gc` reports each frame's collection apart from the rest of its work: the host's scheduled collection only, not Luau's own steps on allocation or the code's own `jess.gc.step`. [`jess.gc.step`](@/docs/api/gc.md#jess-gc-step) does the same for a loop of its own.

Pacing never makes a window draw. A frame that changed nothing commits nothing, and its windows present nothing new, at any pace. [Graphics settings](@/docs/cookbook/graphics-settings.md) is a whole application that changes its pace and vsync from the keyboard.

## A window

An application with a window is the same machinery and one more capability. The target declares `gpu.window` beside `gpu.device`; a managed module opens a window, gives it a [plan](@/docs/api/gpu.md#plans) to show, changes what the plan draws from its handlers, and answers the window's news from a handler of the named event [`jess.window`](@/docs/api/events.md#jess-window). The host does the rest every frame: the window system's news first, then the frame, then one [commit](@/docs/api/gpu.md#commits) of everything the frame changed about what the GPU draws, which the windows draw on a thread of their own.

```text
triangle/
  jess.toml
  src/main.jsl
  src/viewer.jsl
```

```toml
manifest_version = 1

[package]
id = "org.example.triangle"
version = "1.0.0"
jess_api = "1"
include = ["src"]
default_target = "triangle"

[managed.viewer]
module = "src/viewer.jsl"

[targets.triangle]
kind = "application"
entry = "src/main.jsl"
capabilities = ["gpu.device", "gpu.window"]
```

The entry has nothing to do but say hello: `print('triangle: close the window to stop')`. The work is the managed module's, `src/viewer.jsl`:

```luau
--!strict
local application = require '@jess/application'
local render = require '@jess/render'
local shader = require '@jess/shader'

local program = shader.program {
  attributes = { position = shader.vec2, color = shader.vec3 },
  pass = { angle = shader.float, aspect = shader.float },
  vertex = function(input)
    local corner, turn = input.attributes.position, input.pass.angle
    local cosine, sine = shader.cos(turn), shader.sin(turn)
    local across = corner.x * cosine - corner.y * sine
    local up = corner.x * sine + corner.y * cosine

    return {
      position = shader.vec4(across / input.pass.aspect, up, 0, 1),
      color = input.attributes.color,
    }
  end,
  fragment = function(input) return shader.vec4(input.color, 1) end,
}

local device = jess.gpu.device()
local window = jess.gpu.window(device, { title = 'triangle', width = 640, height = 480 })
local format = assert(window.format)
local pipeline = device:pipeline(program, { colors = { format } })

local corners = render.vertices(program.layout, 3)
corners:set(1, 'position', { 0, 0.8 })
corners:set(1, 'color', { 1, 0.3, 0.1 })
corners:set(2, 'position', { -0.7, -0.5 })
corners:set(2, 'color', { 0.1, 1, 0.3 })
corners:set(3, 'position', { 0.7, -0.5 })
corners:set(3, 'color', { 0.2, 0.4, 1 })

local vertices = device:buffer(corners.stride * corners.count, 'vertex')
corners:upload(vertices)
device:drawSet { pipeline = pipeline, vertices = vertices, count = 3, tags = { 'scene' } }

local turning = render.block(program.layout, 'pass')
local turningBuffer = device:buffer(turning.size, 'uniform')
turning:set('aspect', window.width / window.height)

window:show(
  device:plan {
    viewport = { width = window.width, height = window.height },
    targets = { { name = 'screen', format = format, imported = true } },
    passes = {
      {
        name = 'scene',
        kind = 'draw',
        tags = { 'scene' },
        pass = pipeline:bind('pass', { [0] = turningBuffer }),
        colors = { { target = 'screen', clear = { 0.05, 0.05, 0.08, 1 } } },
      },
    },
  },
  'screen'
)

local angle = 0

return {
  on = {
    host = {
      update = function(deltaSeconds: number)
        angle += deltaSeconds
        turning:set('angle', angle)
        turning:upload(turningBuffer)
      end,

      shutdown = function() print(`drew {window.frames} frames`) end,
    },

    event = {
      ['jess.window'] = function()
        for _, event in window:events() do
          if event.kind == 'resized' then
            turning:set('aspect', event.width / event.height)
            print(`resized to {event.width}×{event.height}`)
          elseif event.kind == 'closed' then
            application.exit(0)
          end
        end
      end,
    },
  },
}
```

```text
$ jess package run triangle --frames 120
triangle: close the window to stop
drew 120 frames
```

Without `--frames` it turns until you close the window. The run needs no `--trusted`: `gpu.device` and `gpu.window` are what a script you run holds anyway, so running a target grants the ones it declares; it still holds nothing it didn't declare.

What each piece is doing:

- **The module body runs once, at load.** The window, the pipeline, the vertex buffer, the draw set, and the plan are made there and live as long as the module's locals do, which is as long as the application. Nothing is made per frame.
- **`update` changes one uniform block.** The write waits for the frame's commit, so the window draws a new frame every frame and never half of one. A frame that changes nothing commits nothing, and the window draws nothing new; drop the `update` and a still scene runs no Luau at all.
- **The window's news arrives as an event.** `jess.window` is posted only when something happened to a window, and the handler reads what with `window:events()`. A resize has already resized the plan by the time the handler hears of it; the handler only fixes the aspect. The person's close button closes the window (`closes` is `true` unless the window is opened with `false`), and `closed` is the application's cue to stop.
- **Its keys and pointer are input.** A target that declares `gpu.window` gets each window's keyboard and pointer as [input devices](@/docs/api/input.md#windows), so the bindings it installs see them and its `on.host.input` handlers get their actions, and the same keys are among `window:events()` for code that wants them raw.

`window.frames` counts what reached the screen. Paced by its display, as a windowed target is by default, the host waits for each frame to be drawn before the next, so 120 frames drew 120; at another `--pace` the last frame's draw can still be on its way when `shutdown` reads it, and 120 frames may draw 119.

## On the network

An application that runs for a long time needs regular frames and a way to release resources during graceful shutdown. A crash or forced termination cannot guarantee that shutdown handlers run. Avoid waiting for a slow request in `update`: while that callback waits, the application cannot advance frames or run its shutdown callback.

[`@jess/net`](@/docs/api/net.md) is how not to. A managed module keeps one loop, runs its network work as tasks on it, and steps it from `update` without waiting. Here, one task keeps a WebSocket open and reconnects with a backoff when it drops, one sends a heartbeat on it, and one makes a slow JSON POST; the heartbeat keeps its time while the POST waits:

```luau
--!strict
local application = require '@jess/application'
local http = require '@jess/http'
local net = require '@jess/net'
local websocket = require '@jess/websocket'
local config = require './config'

local loop = net.loop()
local socket: websocket.Socket?
local beats = 0

local function heartbeat(connected: websocket.Socket)
  while connected.state == 'open' do
    if not net.sleep(config.intervalMs) then return end

    beats += 1
    connected:send(`heartbeat {beats}`)
  end
end

local notifications = loop:spawn(function()
  local backoff = 1000
  while true do
    local connected, message, kind = websocket.connect(config.notifications)
    if connected then
      socket, backoff = connected, 1000
      print('connected')
      loop:spawn(function() heartbeat(connected) end, 'heartbeat')

      while connected:receive() do
      end
    elseif kind ~= 'cancelled' then
      print(`notifications: {kind}: {message}`)
    end

    if not net.sleep(backoff) then return end

    backoff = math.min(backoff * 2, 60000)
  end
end, 'notifications')

local request = loop:spawn(function()
  local response, message, kind = http.request {
    url = config.request,
    method = 'POST',
    json = { reading = 'ready' },
    headers = { Authorization = `Bearer {config.key}` },
    timeoutMs = 120000,
  }

  -- Shutdown cancels a request still in flight; that is an answer, not a failure.
  if kind == 'cancelled' then return end

  assert(response, message)
  print(`request {response.status} after {beats} heartbeats`)
  if config.exitAfterRequest then application.exit(0) end
end, 'request')

return {
  on = {
    host = {
      update = function() loop:step(0) end,
      shutdown = function()
        notifications:cancel()
        request:cancel()
        local open = socket
        if open then loop:spawn(function() open:close(1001, 'shutting down') end, 'close') end

        loop:run(3000)
        loop:close()
        print('shut down')
      end,
    },
  },
}
```

To run the module, put it in `monitor/src/monitor.jsl` and create this manifest in
`monitor/jess.toml`:

```toml
manifest_version = 1

[package]
id = "org.example.monitor"
version = "1.0.0"
jess_api = "1"
default_target = "monitor"
include = ["src"]

[managed.monitor]
module = "src/monitor.jsl"

[targets.monitor]
kind = "application"
entry = "src/entry.jsl"
capabilities = ["network.dns.resolve", "network.tcp.connect"]
```

The entry file `monitor/src/entry.jsl` contains `return nil`. Supply
`monitor/src/config.jsl` with your own reachable WebSocket and HTTP endpoints and credential:

```luau
--!strict
return {
  notifications = 'ws://127.0.0.1:8000/notifications',
  request = 'http://127.0.0.1:8000/readings',
  key = 'replace-with-a-test-credential',
  intervalMs = 1000,
  exitAfterRequest = false,
}
```

The configured service must accept WebSocket connections and a JSON POST. This example retries the
WebSocket connection and stays running after the POST; stop it with Ctrl+C. The integration test
creates local fixture services and exercises shutdown without contacting the internet. The target
declares `network.dns.resolve` and `network.tcp.connect` and runs with exactly those grants:

```sh
jess package run monitor --capability network.dns.resolve --capability network.tcp.connect
```

What makes it hold up:

- **One loop, stepped with no wait.** `loop:step(0)` runs whatever is ready and returns. A message that arrives between frames is observed on a later step. Ready tasks run in that step, so their own work can still delay the frame.
- **Every wait is a task's.** The request, the receive and the heartbeat's sleep each wait on the loop, so none holds up the others. jess's own suite runs this module against a server that won't answer the POST until heartbeats have reached the other end of the WebSocket, so a module that held up its loop on the POST would never get its answer.
- **Failures come back as values.** `connect`, `receive` and `request` return `nil`, a message and a kind, and the module decides what each means: back off and reconnect, give up, or carry on. A task that raises anyway is reported by the `step` that ran it, as a failure in `update`; the host handles that callback failure according to its lifecycle rules.
- **Shutdown is ordinary code.** Ctrl+C, SIGTERM and `application.exit` all run `shutdown`. It cancels what's in flight (the cancelled request returns `cancelled`, which the task takes as the answer it is), starts the close handshake as a task, gives the loop three seconds to finish, and closes it, which closes anything left. A `shutdown` that raised part way would leave the rest undone, which is why the request task checks for `cancelled` before it asserts.
- **Nothing piles up.** A loop watches a socket only while a task waits on it, connections count against `maxConnections` and tasks against `maxTasks`, sends wait for the socket instead of queueing, and every message is bounded both ways, by `maxMessageBytes` and `maxSendBytes`. The suite reconnects 200 times and checks that the loop holds nothing afterwards and the heap hasn't grown.

An application that calls the same services all day keeps an [`http.client`](@/docs/api/http.md#client), so its requests share connections instead of resolving, connecting and shaking hands every time; a service that sends a response in pieces is read with [`http.open`](@/docs/api/http.md#open), or with [`@jess/sse`](@/docs/api/sse.md) when it answers in Server-Sent Events, each piece handled as it arrives. One that takes webhooks or serves anything of its own runs [`http.serve`](@/docs/api/http.md#serve) on the same loop, each connection a task beside the rest. They wait the way everything above does: the suite runs a heartbeat beside an event stream and twenty pooled requests on one loop, and the stream's next event goes out only after another heartbeat.

## Authority

An application holds what its target declares and nothing more, as a command target does. Every managed module's context holds that grant; a package doesn't get a VM or a capability of its own for being in the graph. Holding `process.stdio` includes reading stdin, the same terminal it writes to. Workers a module spawns hold a subset, and have no interfaces and no event queue of their own to emit into. `require` works in managed modules exactly as in any package module: their own files, their declared dependencies' exports, never past their package's root.

## Embedding it

The command line is one driver. `jess::lua::package::launch` returns an `Application` for a host of your own:

```rust
use std::time::Duration;

use jess::lua::package::{self, Launched, TargetRequest};

let request = TargetRequest {
    package: "packages/game.jpk".to_owned(),
    paths: vec!["packages".to_owned()],
    grant: Some(Vec::new()),
    ..TargetRequest::default()
};
let Launched::Application(mut game) = package::launch(&jess::lua::Options::default(), &request)? else {
    return Err("not an application target".into());
};
game.start()?;
while game.exit_requested().is_none() {
    game.frame(Duration::from_millis(16))?;
    for line in game.diagnostics() {
        eprintln!("{line}");
    }
}
game.stop()?;
```

`package::launch_with` takes `LaunchOptions`; its `input` is the application's input source (`InputSource::Synthetic` for tests and replays, a platform backend for devices). With one, every frame polls it first and runs the `input` handlers on the action events it produced; `application.host().input()` is the service, for the host to configure.

`frame` is the domain's frame alone. `Application::step(delta, report)` is the whole of one as the command line runs it: the window system's news first (and, for each window something happened to, the named event [`jess.window`](@/docs/api/events.md#jess-window)), then the frame, then the frame's changes to what the GPU draws committed together and the windows told to draw them, with what a window or the GPU refused passed to `report`. Last, while the windows draw, it runs the frame's garbage collection, `Host::collect`, for the budget the application set; a host that calls `frame` instead calls `collect` itself, once a frame, in the time the frame would otherwise wait. A host with windows steps; one without can do either.

A host that drives its own frames paces them too. `Application::pacing()` is the application's [`Pacing`](#frames-and-steps): `set_override` is the embedder's `--pace`, authoritative and changeable at any time, `chosen` is the pace to follow, and `Application::step` records each frame for `frameStats` itself, its delta the one it is given and its `waited` nothing, so an embedder that steps gets coherent statistics without recording anything; `Application::frame`, the domain's frame alone, records none. The decision itself is `jess::host::pacing::Scheduler`, which reads no clock and never waits: given when a frame began and when its work ended, it says what to wait for (nothing, an instant, or the pacing window presenting, between two instants), so a driver that blocks, like the command line's, waits for that, and one the platform calls back once a frame (a browser's animation frame, Android's choreographer) asks the same questions and schedules its next callback instead. `jess::window::pacer()` is the pacing window, whose `frames`, `pending`, and `wait_presented` never wait on any other.

`LaunchOptions::reload` says whether the application's code may call `debug.reloadLua`; it may not unless you say so. `Application::run` does the reloading. A host that drives its own frames asks `reload_requested` between them and calls `Application::reload`, whose `ReloadError` says which code is running: the old code, untouched (`Refused`, `Rejected`) or started again (`RolledBack`), or none (`Down`), after which `Application::recover` tries the old code again. `reload` doesn't need the code to have asked.

`Application::restart` loads everything again, without those checks, in a new generation: a new runtime, new module tables, new handlers, new interfaces, and queued events for the old generation dropped. Two applications are two domains; they share nothing, not even an interface id.

## Current limits

- The command line attaches no device backend of its own. Under `jess package run` and `jess workspace run`, an application's input is the keyboard and pointer of each of its [windows](@/docs/api/gpu.md#windows), for a target that declares `gpu.window`, and nothing for one that doesn't. A gamepad, or a keyboard with no window in front of it, reaches an application only through a host that launches it with `package::launch_with` and an input source in its `LaunchOptions`, which then gets every device, every frame, before update.
- Interfaces are composed once, at load. No hot override.
- Every managed context holds the target's whole grant; per-module capability subsets need manifest syntax nobody has designed.
- Routing between domains is a host decision with a Rust API. There is no script API for it, on purpose, until there is a host that runs several application domains from one command.
- Managed contexts are labels for attribution, not walls. Code anywhere in the domain can `context.bind` another module's context by its name, `<package>/<managed>`, and replace its handlers. It gains nothing today, since every context holds the same grant; per-module grants will need context ownership checked first.
