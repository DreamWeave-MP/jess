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

## Beside a window, from a worker

The same scene, with PLACE added to the arguments: the main script decodes (`main`), a worker on the window's device does (`shared`, `shareServices = true`), or a worker on a device it opens itself (`own`). A worker waits for each slice, and for the answer, instead of coming back a frame later. Verified release of `602408a`, at 120 Hz, with nothing else building. NVIDIA: 128 ids, 3 rounds. Intel: 24 ids, 2 rounds. Each figure is the mean of the rounds, and the longest frame is the longest of them all.

| Adapter | Slices | | Pictures a second | Ids a second | Longest frame, ms |
| --- | ---: | --- | ---: | ---: | ---: |
| RTX 2070 Super | 1 | main | 108.2 | 64.8 | 16.8 |
| | | shared | 96.3 | 85.0 | 302.2 |
| | | own | 119.9 | 82.4 | 10.5 |
| | 2 | main | 107.1 | 52.8 | 16.8 |
| | | shared | 99.2 | 86.4 | 222.3 |
| | | own | 120.0 | 81.7 | 9.1 |
| | 8 | main | 116.6 | 14.6 | 16.7 |
| | | shared | 105.3 | 81.2 | 71.4 |
| | | own | 119.9 | 79.6 | 9.3 |
| Intel UHD | 1 | main | 11.1 | 3.7 | 17.9 |
| | | shared | 9.0 | 3.6 | 944.0 |
| | | own | 120.1 | 3.5 | 10.4 |
| | 8 | main | 28.2 | 3.7 | 17.0 |
| | | shared | 62.4 | 3.8 | 142.5 |
| | | own | 119.9 | 3.7 | 16.8 |
| | 32 | main | 105.0 | 3.6 | 16.9 |
| | | shared | 110.6 | 3.7 | 38.5 |
| | | own | 120.0 | 3.4 | 12.1 |

One `shared` round at 2 slices on the NVIDIA card showed no pictures at all, probably because its window was hidden. It is left out. Runs of 4 slices on that card fell between those of 2 and 8.

A worker on its own device kept the window at its display's rate on both adapters, whatever the slices: 2 frames in 18 rounds took more than half again a frame alone. The main script can only start a slice a frame, so more slices cost it ids.

On the window's device, a worker's wait can hold up the window: wgpu 30 keeps one of the device's locks for as long as a wait lasts, and that is the likely cause of the frames of 71 to 944 ms.

What a device of its own costs: 2211 MiB of the card's memory at its most, against 2013 MiB from the main script and 2015 MiB shared. Memory of the process differed by at most 23 MB between the three. The scene is one triangle, so this doesn't say what a scene that fills the GPU would do.

### After reads stopped waiting inside wgpu

A read now asks wgpu what is finished and rests between, and never has it wait. Verified releases of `b6404d3`, before, and `5a3928f`, after, with `shared` as above: 3 rounds on NVIDIA, 2 on Intel, the two builds taking turns.

| Adapter | Slices | | Pictures a second | Ids a second | Longest frame, ms |
| --- | ---: | --- | ---: | ---: | ---: |
| RTX 2070 Super | 1 | before | 99.9 | 86.2 | 269.7 |
| | | after | 109.4 | 84.2 | 17.0 |
| | 2 | before | 100.1 | 79.0 | 201.7 |
| | | after | 110.1 | 83.1 | 16.8 |
| | 8 | before | 109.1 | 80.3 | 54.2 |
| | | after | 113.9 | 79.1 | 17.0 |
| Intel UHD | 1 | before | 11.0 | 3.7 | 918.0 |
| | | after | 67.5 | 3.8 | 16.9 |
| | 8 | before | 61.8 | 3.6 | 128.3 |
| | | after | 108.8 | 3.8 | 16.9 |
| | 32 | before | 109.9 | 3.6 | 33.7 |
| | | after | 118.0 | 3.7 | 16.8 |

No frame is longer than two of the display's, plus a fraction of a millisecond. A device of its own still keeps more of the pictures.

The rest costs the model nothing that shows. `bench/speed.jsl MODEL 512 matrices` on NVIDIA, 8 runs each, taking turns on a warm card: 2520 prompt ids a second before and 2514 after, 108.9 decoded before and 110.0 after. An earlier rest of a sixteenth of the time waited, up to half a millisecond, made decoding 2% slower, and is a hundred and twenty-eighth now.

Since then a read looks again at once for its first 0.1 ms, and sleeps between looks after that. Verified releases of `5a3928f`, before, and `bf2c669`, after, taking turns, on Linux; on Windows with a real GPU neither has been measured (#107).

| | before | after |
| --- | ---: | ---: |
| 64 bytes written and read, RTX 2070 Super, ms | 0.127 | 0.037 |
| the same, Intel UHD, ms | 0.264 | 0.252 |
| the same, lavapipe, ms | 0.138 | 0.041 |
| prompt ids a second, RTX 2070 Super | 2527 | 2527 |
| decoded ids a second, RTX 2070 Super | 111.9 | 111.5 |
| longest frame beside a worker's 1 slice, RTX 2070 Super, ms | 17.0 | 16.9 |
| the same of 8 slices, ms | 17.0 | 17.0 |
| the same of 1 slice, Intel UHD, ms | 66.2 | 17.0 |

Reads are the median of 3 runs of 200, ids the mean of 8 runs, and frames the longest of 2 runs on NVIDIA and 1 on Intel. Intel's 66.2 ms is one frame of the one run before; the 2 runs above, of the same build, had none past 16.9 ms.

With a worker compiling 120 new pipelines on the window's device instead (`compiling`, the drivers' caches off, 3 rounds), and the window asking for its own pipeline every frame, the script's part of a frame was 1.9 to 2.1 ms on NVIDIA where one lock covered every compile, and 0.12 to 0.13 ms now.

## What this can't see

Time before a pass starts, how hot the GPU is, and who else is using it. The desktop draws on the Intel chip, and the NVIDIA one was otherwise idle. A CPU-heavy job ran beside some of the frame and compile runs.
