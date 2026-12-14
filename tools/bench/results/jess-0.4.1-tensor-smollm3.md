# A 3B model on @jess/tensor

Verified Jess 0.4.1 release at `f6a48f7`, built with two cargo jobs. Linux, Intel Core i7-10870H. Model: SmolLM3 3B, `SmolLM3-Q4_K_M.gguf`, 1,915,305,312 bytes.

Adapters: NVIDIA GeForce RTX 2070 Super, driver 620.73.04, and Intel UHD Graphics (CML GT2), Mesa 26.3.1. Vulkan on both. The display is 120 Hz.

Scripts named below are in the model package's `bench` folder. `MODEL` is the file above. `VK_DRIVER_FILES` chooses the adapter.

## Correctness

The reference is plain double arithmetic on exactly dequantized weights. It shares only the file reader with the GPU code, and takes about 15 minutes a text:

    jess run --capability filesystem.read --capability filesystem.write bench/reference.jsl MODEL OUT IDS...
    jess run --capability filesystem.read bench/correctness.jsl MODEL OUT PROMPT IDS...

Three texts: an English sentence, a line of Python, a line of German. Each was read one id at a time, and again in runs of up to 32.

| Adapter | Results compared | Farthest logit off | New ids the same |
| --- | --- | --- | --- |
| RTX 2070 Super | 91 | 0.000246 | 72 of 72 |
| Intel UHD | 91 | 0.000261 | 72 of 72 |

The allowance is 0.020 to 0.118 a position. It comes from rounding bounds: the reference runs again with every result moved by a random share of what rounding may move it, and the farthest logit is multiplied by 4. It was not tuned to these results. It is about 80 times looser than what was seen, so a small mistake could pass it. It is also one random draw, not a proof.

The ids were chosen by the GPU. The check is that each one is the reference's largest logit.

## Speed

Jess: `jess run --capability filesystem.read bench/speed.jsl MODEL POSITIONS`.
llama.cpp `ee4671584cbb7da8a281e7ee846c61083fb63f58`, Vulkan: `llama-bench -m MODEL -ngl 99 -p 512 -n 128 -r 5`.
Both on the RTX 2070 Super. Jess numbers are medians.

| | Jess | llama.cpp |
| --- | --- | --- |
| Reading a 512-id prompt | 52.0 ids/s (32 a run), 50.0 (128 a run) | 3786 |
| Decoding | 13.7 ids/s | 107.4 |
| The same, matrix hardware off | — | 1479 and 111.1 |
| First id after one id | 67.6 ms | not measured |

"Matrix hardware off" is `GGML_VK_DISABLE_COOPMAT=1 GGML_VK_DISABLE_COOPMAT2=1`, 3 repeats. Flash attention (`-fa 1`) gave 3722 and 95.1. Jess decodes one id a run.

Same text as llama.cpp: 24 new ids printed by `llama-simple` for each of the three texts look the same, and 64 for the first. That was read as text, not compared id by id. No tolerance was set for llama.cpp's logits.

Why no tolerance: llama.cpp does not compute exact arithmetic. Its CPU path turns the inputs of a Q4_K product to 8 bits (`vec_dot_type` is `GGML_TYPE_Q8_K` in `ggml-cpu.c`). Its Vulkan path has shaders for both. `mul_mat_vec_q4_k_f32_f32` uses floats, and `mul_mat_vec_q4_k_q8_1_f32` uses 8-bit inputs where the device multiplies integers. Which one this device ran was not recorded.

## Faster prompts

Two later changes, measured with the same script on the same machine. The build is a verified release of the code in `1a65ad8`, made before its last edits to lints, comments and tests.

- **Shared rows**: a row of weights is unpacked once for 4 to 16 positions. Always on.
- **Matrix hardware**: `jess.gpu.device { power = 'high', matrices = true }`, for runs of 64 positions or more. Off unless asked for. `bench/speed.jsl` was copied and that option added.

| | Prompt, ids/s | Decoding, ids/s |
| --- | --- | --- |
| RTX, before | 52.0 (32 a run), 50.0 (128 a run) | 13.7 |
| RTX, shared rows | 120.4 (64 a run), 127.2 (128 a run) | 13.6, 13.9 |
| RTX, matrix hardware | 213.8 (64 a run), 250.7 (128 a run) | 13.9, 13.8 |
| Intel, before | 4.6 (32 a run) | 3.2 |
| Intel, shared rows | 8.7 (32 a run) | 3.1 |

In other sessions the RTX decoded 14.1 to 14.4 ids/s before and 13.4 to 13.7 after, so decoding may be a few percent slower. The Intel chip has no matrix hardware. With matrix hardware the buffers at 1024 positions are 2,094,109,712 bytes at 128 a run, 3,342,336 more than without.

Matrix hardware rounds weights and inputs to 16 bits. To check it, each text was read in one run of its first 2 ids, its first 3, and so on to all of them, against the reference above:

| RTX | Results compared | Farthest logit off | Past the allowance | New ids the same |
| --- | --- | --- | --- | --- |
| Shared rows | 87 | 0.000093 | 0 | 72 of 72 |
| Matrix hardware | 87 | 0.116 | 31, by up to 2.27 times | 72 of 72 |

The allowance is for 32-bit arithmetic and was not widened. The closest two ids in these texts were 0.109 apart, so another text could pick a different id.

The matrix kernel was broken on purpose in 12 ways and its tests noticed 11. The one they missed removes a wait between threads, which only goes wrong by timing.

## One matrix multiply, by weight format

`jess run tools/bench/tensor.jsl high`, verified release at `cf89d75`. Median of 41 runs of `GpuPlan:timings`, milliseconds, RTX 2070 Super then Intel UHD (drivers above). Columns: 1 position, 32 positions. The weights are a fixed byte pattern.

| Shape | Format | RTX, 1 | RTX, 32 | Intel, 1 | Intel, 32 |
| --- | --- | --- | --- | --- | --- |
| 11008×2048 | f32 | 1.131 | 25.454 | 14.237 | 365.237 |
| | f16 | 0.399 | 16.322 | 8.736 | 156.355 |
| | q8_0 | 0.235 | 9.419 | 2.978 | 88.046 |
| | q4_0 | 0.129 | 4.309 | 1.366 | 44.704 |
| | q4_K | 0.147 | 4.699 | 1.584 | 44.039 |
| | q6_K | 0.186 | 11.180 | 2.169 | 63.449 |
| 2048×11008 | f32 | 0.956 | 34.832 | 10.895 | 391.371 |
| | f16 | 0.546 | 20.160 | 5.128 | 156.014 |
| | q8_0 | 0.247 | 7.025 | 2.744 | 90.226 |
| | q4_0 | 0.188 | 3.216 | 1.685 | 39.680 |
| | q4_K | 0.246 | 3.338 | 1.589 | 43.513 |
| | q6_K | 0.578 | 6.657 | 3.227 | 117.985 |
| 2048×2048 | f32 | 0.194 | 4.028 | 3.479 | 65.259 |
| | f16 | 0.102 | 2.188 | 3.417 | 28.155 |
| | q8_0 | 0.058 | 1.222 | 0.866 | 14.072 |
| | q4_0 | 0.034 | 0.668 | 0.699 | 6.769 |
| | q4_K | 0.048 | 0.681 | 0.344 | 7.064 |
| | q6_K | 0.055 | 0.668 | 0.462 | 10.185 |

Q4_K has a bigger header than Q4_0. On the RTX it took 14% to 41% longer at 1 position and 2% to 9% longer at 32. On the Intel chip it ran from 51% faster to 16% slower at 1 position, and from 1% faster to 10% slower at 32.

## Memory and starting

| | RTX 2070 Super | Intel UHD |
| --- | --- | --- |
| GPU buffers, 512 positions | 1991 MB | 1991 MB |
| Load the weights (file in memory) | 1.0 to 1.2 s | 1.4 to 1.8 s |
| Graph and 20 pipelines, driver cache off | 2.82 s | 2.80 s |
| The same, driver cache on (3 runs) | 0.34 to 0.36 s | 0.20 to 0.23 s |
| OpenGL, cache off and on | did not open a device | 2.21 s and 2.16 s |

At 1024 positions the buffers are 2,067,975,296 bytes.

## Beside a window

`jess package run --trusted --target frames --package . bench/frames -- MODEL TOKENS CANCEL POWER SLICES`, at 120 Hz. A window alone shows 120 pictures a second on both. Measured before the last commit, with code that differs only in type annotations.

| Adapter | Slices | Pictures a second | Ids a second |
| --- | --- | --- | --- |
| RTX 2070 Super | 1 | 34.6 | 13.9 |
| RTX 2070 Super | 4 | 83.9 | 14.1 |
| RTX 2070 Super | 8 | 113.6 | 12.6 |
| RTX 2070 Super | 16 | 116.8 | 6.9 |
| Intel UHD | 1 | 7.8 | 2.6 |
| Intel UHD | 8 | 19.2 | 2.8 |
| Intel UHD | 32 | 76.5 | 2.7 |

The longest frame was 27.4 ms (NVIDIA, one slice, an earlier run) and 78.8 ms (Intel, one slice). A cancel after 10 ids ended at 10 ids.

## What this can't see

Time before a pass starts, how hot the GPU is, and who else is using it. The desktop draws on the Intel chip, and the NVIDIA one was otherwise idle. A CPU-heavy job ran beside some of the frame and compile runs.
