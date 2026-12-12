# Dense layers and recurrent units of @jess/tensor, in passes of their own and fused

Verified Jess 0.4.1 release of `602408a`, Linux, Intel Core i7-10870H. Adapter: NVIDIA GeForce RTX 2070 Super, driver 620.73.04, Vulkan. One process measured both, one after the other, twice: each figure is the mean of the two medians. The fused side was a prototype of `kernels.multiply`'s `finish`, which the code committed in `ba21bdf` was then checked against: in a verified release of it every `gpu` figure below was within 0.01 ms of the fused one.

`tools/bench/tensor-layers.jsl` measures what is there now, the same way. `gpu` is the median of 41 runs of `GpuPlan:timings`, summed over the passes; `run` is that of 201 runs from `Model:run` to a read of one number per row, in a graph that isn't timed. Milliseconds. The weights are `f32`, and there are biases.

| Layer | Passes | gpu | fused | run | fused |
| --- | --- | ---: | ---: | ---: | ---: |
| dense relu, 1×64 to 64 | 2 → 1 | 0.0078 | 0.0044 | 0.0624 | 0.0590 |
| dense gelu, 1×64 to 64 | 2 → 1 | 0.0086 | 0.0046 | 0.0629 | 0.0592 |
| dense relu, 1024×64 to 64 | 2 → 1 | 0.0330 | 0.0288 | 0.1032 | 0.0977 |
| dense relu, 16384×32 to 64 | 2 → 1 | 0.1166 | 0.0935 | 0.2340 | 0.2113 |
| dense gelu, 16384×32 to 64 | 2 → 1 | 0.1184 | 0.0939 | 0.2385 | 0.2124 |
| dense gelu, 64×1024 to 1024 | 2 → 1 | 0.2357 | 0.2337 | 0.3120 | 0.3080 |
| gru, 1×64 | 11 → 7 | 0.0293 | 0.0200 | 0.1003 | 0.0887 |
| gru, 64×64 | 11 → 7 | 0.0824 | 0.0781 | 0.1691 | 0.1631 |
| gru, 1024×64 | 11 → 7 | 0.1279 | 0.1186 | 0.2347 | 0.2290 |
| gru, 1024×256 | 11 → 7 | 1.1395 | 1.1301 | 1.3790 | 1.3738 |

A gru's figures hold one more pass, which makes its state. The GPU raised its clock during 1024×256 dense layers, so those are left out: the two rounds differ by more than the layers do.

A fused dense layer takes what its `matmul` alone does, within a few microseconds, which is the least a layer can take. What is saved is the pass, so it is most of a small layer and little of one whose product is large.

A dense layer also no longer holds its product: 4 bytes a number, 4 MiB for 16384 rows of 64. The gru at 1024×64 holds 1,844,624 bytes of buffers rather than 2,107,024.

Fused and not, the numbers came out the same, bit for bit, for relu, gelu and sigmoid layers and a gru, for runs of 1 and 64 rows, on this adapter and on lavapipe (Mesa, LLVM 23.1.5).

A gru in one pass would bind six matrices, four biases, two inputs and an output: 13 storage buffers, where WebGPU promises 8. Where the device's own matrices do the multiplying, the passes stay apart.
