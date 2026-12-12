---
title: 'Score Rows on the GPU'
description: 'Feed a tensor graph float rows a batch at a time and read what it makes of them.'
weight: 115
extra:
  kind: guide
---

A graph doesn't have to look anything up. Give it an input of float rows and a `batch`, and it scores up to that many rows in one run, each apart from the others: a small classifier, a feature extractor, anything that turns a row into a row. It needs a GPU adapter, and nothing else. Save this as `score.jsl`:

```luau
--!strict
local tensor = require '@jess/tensor'

local Features, Hidden, Classes, Batch = 8, 32, 3, 1024
local device = jess.gpu.device()
local engine = tensor.engine(device)
local arena = engine:arena()

-- Random weights stand in for trained ones: their shapes are what matters here.
local function weights(shape: { number }): tensor.Tensor
  local made = arena:tensor('f32', shape)
  local bytes = buffer.create(made.bytes)
  for offset = 0, made.bytes - 4, 4 do
    buffer.writef32(bytes, offset, (math.random() - 0.5) / math.sqrt(shape[#shape]))
  end

  made.buffer:write(made.offset, bytes)
  return made
end

local graph = engine:graph { name = 'scorer', batch = Batch }
local rows = graph:input('rows', Features)
local hidden = graph:dense('hidden', rows, weights { Hidden, Features }, weights { Hidden }, 'relu')
local scores = graph:softmax('scores', graph:dense('logits', hidden, weights { Classes, Hidden }))
graph:keep(scores)
graph:keep(graph:maxRows('confidence', scores))
local model = graph:compile()

-- Any number of rows up to the batch, each `Features` floats.
local count = 700
local written = buffer.create(count * Features * 4)
for index = 0, count * Features - 1 do
  buffer.writef32(written, index * 4, math.random() * 2 - 1)
end

model:write('rows', written)
model:run(count)
local reading = model:readLater 'confidence'
local confidence = reading:wait()
local most = 0
for row = 0, count - 1 do
  most = math.max(most, buffer.readf32(confidence, row * 4))
end

local probabilities = model:read 'scores'
local first: { string } = {}
for class = 0, Classes - 1 do
  table.insert(first, string.format('%.3f', buffer.readf32(probabilities, class * 4)))
end

print(`scored {count} rows`)
print(`row 1: {table.concat(first, ' ')}`)
print(`the surest row gives its class {string.format('%.3f', most)}`)
```

Run it:

```sh
jess run score.jsl
```

```text
scored 700 rows
row 1: 0.327 0.352 0.321
the surest row gives its class 0.366
```

The weights are random, so every row is unsure of everything and your numbers differ; trained weights written into the same tensors give the same graph a meaning.

- **`batch` is room, not a count.** The graph is planned once for `Batch` rows, and `model:run(count)` runs the first `count` of the rows last written, which may be fewer than were written but never more, so a short last batch costs no recompile.
- **Read only the rows you ran.** `read` gives back the whole of a value's buffer, room for every row of the batch: past `count` are rows of earlier runs, or nothing. The loops above stop at `count` for that reason.
- **`dense` is `matmul`, a bias, and an activation.** How it does that is its own business, and may change. `softmax`, `maxRows`, `sumRows`, and `meanRows` work along each row.
- **Read later where there are frames.** `readLater` returns at once and `wait` or `poll` gives the bytes; `read` waits for the GPU, which is fine in a script like this one and not in an application drawing a window.

The fixture is `tests/fixtures/docs/score-rows.jsl`. The [tensor reference](@/docs/api/tensor.md) lists every node a graph has.
