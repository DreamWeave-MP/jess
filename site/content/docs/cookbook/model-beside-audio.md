---
title: 'Run a Model Beside Audio'
description: 'Run a tensor graph in an application that plays sound, without the sound ever waiting for it.'
weight: 112
extra:
  kind: guide
---

The audio engine mixes on a thread of its own and never runs Luau, so a model can't stall it directly. What it can stall is the script that tells the engine what to do next: a script waiting on the GPU sends its commands late. This application plays a tone on a loop while a graph listens to the same samples, one slice a frame, and turns what it hears into pan ramps stamped ahead on the sample clock. It needs a GPU adapter; the output plays to the `null` device, so it needs no speakers.

Create `listen/jess.toml`:

```toml
manifest_version = 1

[package]
id = "com.example.listen"
version = "0.1.0"
jess_api = "1"
include = ["src"]
default_target = "listen"

[managed.listen]
module = "src/listen.jsl"

[targets.listen]
kind = "application"
entry = "src/main.jsl"
capabilities = ["audio.output", "gpu.device"]
```

`listen/src/main.jsl` is the target entry:

```luau
--!strict
print 'listening'
```

`listen/src/listen.jsl` is the rest:

```luau
--!strict
local application = require '@jess/application'
local audio = require '@jess/audio'
local tensor = require '@jess/tensor'

local Rate, Size, Slices, Every, Loops = 48000, 256, 4, 8, 3
local Frames = Rate * 2
local Rows = Frames // Size

-- Two seconds of a tone that climbs and falls, played on a loop.
local samples, phase = buffer.create(Frames * 4), 0
for frame = 0, Frames - 1 do
  phase += 2 * math.pi * (220 + 660 * math.sin(math.pi * frame / Frames)) / Rate
  buffer.writef32(samples, frame * 4, 0.2 * math.sin(phase))
end

-- The model hears the same samples: a row of `Size` of them at a time, a centroid a row.
local engine = tensor.engine(jess.gpu.device())
local graph = engine:graph { name = 'ears', batch = Rows, slices = Slices }
local spectrum = graph:spectrum('spectrum', graph:input('samples', Size))
graph:keep(graph:centroid('centroid', spectrum, Rate))
local model = graph:compile()
model:write('samples', samples)

-- Compiling takes a while on some adapters, so the tone starts once the model is ready.
local context = audio.output { device = 'null', rate = Rate }
local voice = context:play(audio.pcm(samples, { format = 'f32', channels = 1, rate = Rate }), { loop = true })
local started = context:now()

local partway = false
local scheduled = 0
local centroids: buffer?
local reading: GpuRead?

-- Pans the next loop after `now` from left to right as the tone's centroid rises, each command
-- stamped ahead of the frame it lands on, so nothing waits on this script.
local function schedule(found: buffer)
  local loop = math.floor((context:now() - started) / Frames) + 1
  if loop <= scheduled or loop > Loops then
    return
  end

  local first = started + loop * Frames
  context:group(function()
    for row = 0, Rows - 1, Every do
      local pan = math.clamp((buffer.readf32(found, row * 4) - 600) / 300, -1, 1)
      voice:ramp('pan', pan, Every * Size, first + row * Size)
    end
  end)

  scheduled = loop
  print(`loop {loop}: {math.ceil(Rows / Every)} pans, from frame {first}`)
end

-- One slice a frame, or one look at whether the answer is here: never a wait.
local function update()
  if context:now() - started >= (Loops + 1) * Frames then
    application.exit(0)
    return
  end

  if centroids then
    schedule(centroids)
    return
  end

  local pending = reading
  if pending then
    centroids = pending:poll()
    return
  end

  partway = not (if partway then model:step() else model:start(Rows))
  if not partway then
    reading = model:readLater 'centroid'
  end
end

return { on = { host = { update = update } } }
```

From the folder containing `listen`, run:

```sh
jess package run listen
```

```text
listening
loop 1: 47 pans, from frame 97440
loop 2: 47 pans, from frame 193440
loop 3: 47 pans, from frame 289440
```

The frames differ with the device's latency. Without `device = 'null'` it plays through your speakers, and the tone wanders from left to right as it climbs.

- **Never wait on the GPU in a frame.** `model:read` and `GpuRead:wait` block the script until the GPU is done; `readLater` and `poll` don't. The audio keeps playing either way, but nothing new reaches it while the script waits.
- **Stamp commands ahead.** A command with an `at` lands on that frame exactly, however late in the frame the script sent it. Schedule what a result means for audio far enough ahead (here, the next pass of the loop) that a slow frame never matters, and send each batch in one `group`.
- **Size slices to the frame.** One slice is submitted a frame, and a frame that draws waits for it. Make the graph `timed` while choosing `slices`, and read `model.plans[i]:timings()` on the adapters you care about; [Generate and keep drawing](@/docs/cookbook/generate-text.md) does the same with a window.

The fixture is `tests/fixtures/docs/model-beside-audio`. The [tensor reference](@/docs/api/tensor.md) describes graphs and their slices, and [@jess/audio](@/docs/api/audio.md) the sample clock.
