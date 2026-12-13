---
title: 'Generate and Keep Drawing'
description: 'Run a tensor graph a slice a frame, so a window keeps presenting while it decodes.'
weight: 110
extra:
  kind: guide
---

A GPU finishes the work it was given before it draws the next picture, however little the script waits. This application cuts a graph into four slices and submits one a frame, so a picture waits for a quarter of a run at most, and reads each answer without waiting for it. It needs a working display and a GPU adapter.

Create `generate/jess.toml`:

```toml
manifest_version = 1

[package]
id = "com.example.generate"
version = "0.1.0"
jess_api = "1"
include = ["src"]
default_target = "generate"

[managed.view]
module = "src/view.jsl"

[targets.generate]
kind = "application"
entry = "src/main.jsl"
capabilities = ["gpu.device", "gpu.window"]
```

`generate/src/main.jsl` is the target entry:

```luau
--!strict
print 'close the window to stop'
```

`generate/src/view.jsl` is the whole of the work:

```luau
--!strict
local application = require '@jess/application'
local shader = require '@jess/shader'
local tensor = require '@jess/tensor'

local Vocabulary, Width, Slices = 256, 64, 4
local device = jess.gpu.device()
local window = jess.gpu.window(device, { title = 'Generating', width = 320, height = 200 })
local format = assert(window.format)

local fill = shader.program {
  vertex = function(input)
    local index = input.builtin.vertexIndex
    local across = shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2)))
    local up = shader.float(shader.bitAnd(index, shader.uint(2)))
    return { position = shader.vec4(shader.vec2(across, up) * 2 - 1, 0, 1) }
  end,
  fragment = function() return shader.vec4(0.1, 0.2, 0.4, 1) end,
}

window:show(
  device:plan {
    viewport = { width = window.width, height = window.height },
    targets = { { name = 'screen', format = format, imported = true } },
    passes = {
      {
        name = 'fill',
        kind = 'fullscreen',
        pipeline = device:pipeline(fill, { colors = { format } }),
        colors = { 'screen' },
      },
    },
  },
  'screen'
)

-- Two matrices of random weights: the smallest thing with a next index to choose.
local engine = tensor.engine(device)
local arena = engine:arena()

local function random(rows: number, columns: number): tensor.Tensor
  local made = arena:tensor('f32', { rows, columns })
  local bytes = buffer.create(made.bytes)
  for offset = 0, made.bytes - 4, 4 do
    buffer.writef32(bytes, offset, math.random() - 0.5)
  end

  made.buffer:write(made.offset, bytes)
  return made
end

local embedding, head = random(Vocabulary, Width), random(Vocabulary, Width)
local graph = engine:graph { name = 'small', positions = 1, capacity = 64, slices = Slices }
local state = graph:lookup('embedding', embedding)
local best = graph:top('best', graph:matmul('logits', graph:last('last', state), head), 1)
graph:keep(best)
local model = graph:compile()

local index, position, partway = 1, 0, false
local reading: GpuRead?

-- One slice a frame, or one look at whether the answer is here. Neither waits for the GPU.
local function update()
  local pending = reading
  if pending then
    local bytes = pending:poll()
    if bytes then
      index, position, reading = buffer.readu32(bytes, 0), position + 1, nil
      print(`position {position}: {index}`)
    end

    return
  end

  if partway then
    partway = not model:step()
  elseif position < 64 then
    partway = not model:start({ index }, position)
  else
    return
  end

  if not partway then
    reading = model:readLater 'best'
  end
end

return {
  on = {
    host = { update = update },
    event = {
      ['jess.window'] = function()
        for _, event in window:events() do
          if event.kind == 'closed' then
            application.exit(0)
          end
        end
      end,
    },
  },
}
```

From the folder containing `generate`, run:

```sh
jess package run generate
```

It prints an index for each position, 64 in all. The weights are random, so the indices mean nothing; what matters is that the window is never held up.

- **Pick the slices by the frame.** A slice takes about a run's time divided by `slices`, and a picture waits for at most one. Make the graph `timed` while you choose, and ask `model.plans[i]:timings()` how long each takes on the adapter you care about. More slices also mean more frames for each index.
- **Read later.** `model:read` waits for the GPU and belongs in a script without frames. `readLater` is polled.
- **Give the GPU one slice at a time.** Nothing starts here until the answer before it has arrived, and only one slice is submitted a frame. Ten runs queued at once would hold every picture behind them.
- **Or give the model a device of its own.** A [worker](@/docs/cookbook/worker.md) granted `gpu.device` opens its own when it calls `jess.gpu.device`. It can wait for each answer with `model:read` and send it back as a message, and the graph needs no slices. Load the weights in the worker, since no buffer crosses between devices, and allow for the memory a second device takes. Spawned with `shareServices` it has the window's device instead, and takes no second one's memory. Its waits don't hold up the window, but pictures then wait their turn behind its slices, so some come a frame late. On OpenGL every device is the same one, so there the slices above are the way.

The fixture is `tests/fixtures/docs/generate-text`. It was run with a display. The [tensor reference](@/docs/api/tensor.md) describes graphs and their slices.
