# Row passes of @jess/tensor, before and after the review's performance changes

Verified Jess 0.4.1 releases, built one after the other with two cargo jobs: `4a9771b`, before the changes, and `ab8cf23`, after. Linux, Intel Core i7-10870H. Adapter: NVIDIA GeForce RTX 2070 Super, driver 620.73.04, Vulkan.

    jess run --trusted tools/bench/tensor-rows.jsl

Each figure is the median of 41 runs of `GpuPlan:timings`, in milliseconds, after 5 warm-up runs. The graphs are batches of the shapes named. Before the change a softmax was two passes, a copy and the softmax, so its figure is their sum.

| Graph | Pass | Before | After |
| --- | --- | ---: | ---: |
| k-means 16384×16 to 64 | distance | 0.2503 | 0.0566 |
| | argmin | 0.1730 | 0.0772 |
| | means | 4.3032 | 0.1511 |
| | least 8 | 1.9762 | 0.5548 |
| k-means 4096×128 to 256 | distance | 3.9438 | 0.3936 |
| | argmin | 0.1821 | 0.0750 |
| | means | 1.8022 | 1.0248 |
| | least 8 | 0.5317 | 0.5144 |
| rows 16384×64 | softmax | 0.1659 | 0.0422 |
| | sum | 0.0871 | 0.0265 |
| | transpose | 0.0296 | 0.0293 |
| rows 1024×4096 | softmax | 0.2008 | 0.1463 |
| | sum | 0.0528 | 0.0530 |
| | transpose | 0.1122 | 0.1122 |
| sound 2048×1024 | spectrum | 0.3364 | 0.3365 |
| | flux | 0.0185 | 0.0185 |
| | centroid | 0.0193 | 0.0193 |

## Means and centroid, since

`means` takes a group's columns eight at a time and only the run's rows, and `centroid` looks for a row's largest number first, so that no sum overflows. Verified releases of `b6404d3`, before, and `5a3928f`, after, in the same bench, each the better of two runs.

| Graph | Pass | NVIDIA before | NVIDIA after | Intel UHD before | Intel UHD after |
| --- | --- | ---: | ---: | ---: | ---: |
| k-means 16384×16 to 64 | means | 0.1581 | 0.0284 | 2.9123 | 0.5071 |
| k-means 4096×128 to 256 | means | 1.0744 | 0.1891 | 32.9357 | 5.8698 |
| sound 2048×1024 | centroid | 0.0190 | 0.0254 | 1.1635 | 1.6813 |

The card was busy for part of two of the NVIDIA runs, which is why the better is given. The other passes agree between the builds.

## The first change

Where nothing changed (transpose, the sound passes, a sum over wide rows), the figures agree to within a few microseconds, which is how far one run is from the next. Narrow rows gain the most, since they no longer keep 256 invocations waiting on barriers. `least` still passes over its row once for each of `most`. Its wide rows didn't change, and remain the dearest pass here.
