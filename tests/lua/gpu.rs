//! `jess.gpu` from Luau: the device a script opens under `gpu.device`, what it reports, and the
//! buffers, textures, and samplers it makes.

use super::common;

/// Without `gpu.device`, asking for the device is denied, naming the function and the capability.
#[test]
fn the_device_needs_its_capability() {
    let runtime = common::runtime();
    let error = runtime.exec("jess.gpu.device()").unwrap_err().to_string();
    assert!(error.contains("jess.gpu.device") && error.contains("gpu.device"), "{error}");
}

/// A runtime holding `gpu.device`.
fn device_runtime() -> l3i::Runtime {
    jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &["gpu.device".to_owned()]).unwrap()
}

/// A jess built without the `gpu` feature has the member, and says it has no GPU.
#[cfg(not(feature = "gpu"))]
#[test]
fn a_jess_without_the_gpu_feature_has_no_device() {
    let error = device_runtime().exec("jess.gpu.device()").unwrap_err().to_string();
    assert!(error.contains("built without the gpu feature"), "{error}");
}

/// A runtime holding `gpu.device` on a machine with a GPU, or `None` after saying `test` is
/// skipped.
#[cfg(feature = "gpu")]
fn gpu_runtime(test: &str) -> Option<l3i::Runtime> {
    crate::integration::gpu::gpu(test)?;
    Some(device_runtime())
}

/// The device is the runtime's, opened once, describing its adapter.
#[cfg(feature = "gpu")]
#[test]
fn the_device_describes_its_adapter() {
    let Some(runtime) = gpu_runtime("the_device_describes_its_adapter") else {
        return;
    };
    runtime
        .exec(
            r"
            local device = jess.gpu.device()
            assert(device.name ~= '' and device.backend ~= '', tostring(device))
            assert(table.find({ 'discrete', 'integrated', 'virtual', 'cpu', 'other' }, device.kind), device.kind)
            assert(device.limits.textureSize >= 2048 and device.limits.workgroups >= 1)
            assert(string.find(tostring(device), 'GpuDevice(', 1, true) == 1)
            assert(jess.gpu.device().name == device.name)
            assert(require('@jess/gpu') == jess.gpu)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// The device opens on the low-power adapter unless asked for the high-performance one, says
/// which it was asked for, and refuses to be asked for the other once it is open.
#[cfg(feature = "gpu")]
#[test]
fn the_device_opens_on_the_adapter_asked_for() {
    let Some(low) = gpu_runtime("the_device_opens_on_the_adapter_asked_for") else {
        return;
    };
    low.exec(
        r"
        local device = jess.gpu.device()
        assert(device.power == 'low', device.power)
        assert(device.display == false, 'a runtime that may open no window asks no display')
        assert(jess.gpu.device { power = 'low' }.name == device.name)
        local ok, problem = pcall(jess.gpu.device, { power = 'high' })
        assert(not ok and string.find(problem, 'already open on the low-power adapter', 1, true), problem)
        -- asked for nothing, a later call gets the device as it is
        assert(jess.gpu.device().power == device.power)
        ",
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let high = device_runtime();
    high.exec(
        r"
        local device = jess.gpu.device { power = 'high' }
        assert(device.power == 'high', device.power)
        assert(device.display == false)
        assert(jess.gpu.device().power == device.power)
        local ok, problem = pcall(jess.gpu.device, { power = 'low' })
        assert(not ok and string.find(problem, 'already open on the high-power adapter', 1, true), problem)
        ",
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

/// A runtime holding `gpu.device` and `gpu.window`, as a script that may open windows does.
#[cfg(feature = "gpu")]
fn window_runtime() -> l3i::Runtime {
    let capabilities = ["gpu.device".to_owned(), "gpu.window".to_owned()];
    jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &capabilities).unwrap()
}

/// A device a script that may open windows opens unasked answers to exactly the power it reports,
/// wherever the display put it: asking for that power gets it, and asking for another is refused,
/// one that reports none refusing both.
#[cfg(feature = "gpu")]
#[test]
fn a_device_beside_windows_answers_to_the_power_it_reports() {
    if crate::integration::gpu::gpu("a_device_beside_windows_answers_to_the_power_it_reports").is_none() {
        return;
    }
    let runtime = window_runtime();
    runtime
        .exec("local device = jess.gpu.device()\nassert(type(device.display) == 'boolean')")
        .unwrap_or_else(|error| panic!("{error}"));
    let unmoved = runtime.exec("assert(jess.gpu.device().display == false)").is_ok();
    for power in ["low", "high"] {
        let reports = runtime.exec(&format!("assert(jess.gpu.device().power == '{power}')")).is_ok();
        let asked = runtime.exec(&format!("jess.gpu.device {{ power = '{power}' }}"));
        assert_eq!(asked.is_ok(), reports, "{power}: {asked:?}");
        if !reports && runtime.exec("assert(jess.gpu.device().power == nil)").is_ok() {
            let problem = asked.unwrap_err().to_string();
            assert!(problem.contains("the GPU the X server renders on"), "{problem}");
        }
    }
    if unmoved {
        runtime
            .exec("assert(jess.gpu.device().power == 'low', 'unmoved, it is the low-power adapter')")
            .unwrap_or_else(|error| panic!("{error}"));
    }
}

/// A script that may open windows and asks for a power gets that adapter, as one that may not does:
/// the display decides only for a device asked for none.
#[cfg(feature = "gpu")]
#[test]
fn a_device_asked_for_a_power_beside_windows_opens_on_it() {
    if crate::integration::gpu::gpu("a_device_asked_for_a_power_beside_windows_opens_on_it").is_none() {
        return;
    }
    window_runtime()
        .exec(
            r"
            local device = jess.gpu.device { power = 'low' }
            assert(device.power == 'low', device.power)
            assert(device.display == false)
            ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// `jess.gpu.device`'s options are checked before anything opens: a power it doesn't know and a
/// key it doesn't take are errors.
#[cfg(feature = "gpu")]
#[test]
fn the_device_refuses_options_it_does_not_take() {
    let runtime = device_runtime();
    for (options, expected) in [
        ("{ power = 'medium' }", "power is 'low' or 'high'"),
        ("{ power = 1 }", "power is 'low' or 'high'"),
        ("{ powr = 'high' }", "unknown jess.gpu.device option 'powr'"),
        ("'high'", "is a table"),
    ] {
        let error = runtime.exec(&format!("jess.gpu.device({options})")).unwrap_err().to_string();
        assert!(error.contains(expected), "{options}: {error}");
    }
}

/// A buffer takes bytes from a Luau `buffer` or a string, whole or a range of them, and reads back
/// what it holds, whole or a range.
#[cfg(feature = "gpu")]
#[test]
fn a_buffer_round_trips_bytes() {
    let Some(runtime) = gpu_runtime("a_buffer_round_trips_bytes") else {
        return;
    };
    runtime
        .exec(
            r"
            local device = jess.gpu.device()
            local gpuBuffer = device:buffer(16, { 'vertex', 'storage' })
            assert(gpuBuffer.size == 16)
            assert(gpuBuffer.usage[1] == 'vertex' and gpuBuffer.usage[2] == 'storage' and #gpuBuffer.usage == 2)
            assert(tostring(gpuBuffer) == 'GpuBuffer(16 bytes, vertex, storage)', tostring(gpuBuffer))

            local bytes = buffer.create(16)
            for index = 0, 15 do
                buffer.writeu8(bytes, index, index * 3)
            end
            gpuBuffer:write(0, bytes)
            assert(buffer.tostring(gpuBuffer:read()) == buffer.tostring(bytes))

            gpuBuffer:write(4, 'abcdefgh', 2, 4)
            assert(buffer.readstring(gpuBuffer:read(4, 4), 0, 4) == 'cdef')
            assert(buffer.len(gpuBuffer:read(8)) == 8)
            assert(device:buffer(4, 'uniform').usage[1] == 'uniform')

            -- A read later has what its copy saw, whatever is written after it is asked for.
            local later = gpuBuffer:readLater(4, 4)
            gpuBuffer:write(4, 'wxyz')
            local polls = 0
            local found = later:poll()
            while not found do
                polls += 1
                assert(polls < 10000000, 'the GPU never finished a copy of four bytes')
                found = later:poll()
            end
            assert(later.ready and tostring(later) == 'GpuRead(ready)', tostring(later))
            assert(buffer.tostring(found) == 'cdef' and buffer.tostring(later:wait()) == 'cdef')
            local texture = device:texture({ width = 2, height = 1, format = 'rgba8Unorm', usage = 'sampled' })
            texture:write('abcdefgh')
            assert(buffer.tostring(texture:readLater():wait()) == 'abcdefgh')
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A texture takes a level of a layer's texels and reads them back; its getters say what it is.
#[cfg(feature = "gpu")]
#[test]
fn a_texture_round_trips_texels() {
    let Some(runtime) = gpu_runtime("a_texture_round_trips_texels") else {
        return;
    };
    runtime
        .exec(
            r"
            local device = jess.gpu.device()
            local texture = device:texture({
              width = 2,
              height = 2,
              format = 'rgba8Unorm',
              usage = { 'sampled', 'target' },
              shape = '2dArray',
              layers = 3,
              mips = 2,
            })
            assert(texture.width == 2 and texture.height == 2 and texture.format == 'rgba8Unorm')
            assert(texture.shape == '2dArray' and texture.layers == 3 and texture.mips == 2)
            assert(tostring(texture) == 'GpuTexture(2×2 rgba8Unorm, 2dArray)', tostring(texture))

            local texels = buffer.create(16)
            for index = 0, 15 do
                buffer.writeu8(texels, index, 255 - index)
            end
            texture:write(texels, 0, 2)
            assert(buffer.tostring(texture:read(0, 2)) == buffer.tostring(texels))
            texture:write('wxyz', 1, 1)
            assert(buffer.tostring(texture:read(1, 1)) == 'wxyz')

            local plain = device:texture({ width = 4, height = 1, format = 'r32Float', usage = 'sampled' })
            assert(plain.shape == '2d' and plain.layers == 1 and plain.mips == 1)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A sampler is made from names, every one optional.
#[cfg(feature = "gpu")]
#[test]
fn a_sampler_is_made_from_names() {
    let Some(runtime) = gpu_runtime("a_sampler_is_made_from_names") else {
        return;
    };
    runtime
        .exec(
            r"
            local device = jess.gpu.device()
            assert(tostring(device:sampler()) == 'GpuSampler(nearest)')
            local sampler = device:sampler({ filter = 'linear', mipmapFilter = 'linear', address = 'repeat' })
            assert(tostring(sampler) == 'GpuSampler(linear)', tostring(sampler))
            assert(tostring(device:sampler({ compare = 'lessEqual' })) == 'GpuSampler(nearest, comparing)')
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// What a script gets wrong is named: the function, the value, and what was expected.
#[cfg(feature = "gpu")]
#[test]
fn resource_errors_name_the_mistake() {
    let Some(runtime) = gpu_runtime("resource_errors_name_the_mistake") else {
        return;
    };
    for (script, expected) in [
        (
            "device:buffer(16, 'vertexx')",
            "GpuDevice:buffer: a usage is one of vertex, index, uniform, storage, indirect, not \"vertexx\"",
        ),
        (
            "device:buffer(1.5, 'vertex')",
            "GpuDevice:buffer: the size is a whole number from 0 to 4294967295, not 1.5",
        ),
        (
            "device:buffer(6, 'vertex')",
            "GpuDevice:buffer: a buffer of 6 bytes is invalid: expected a multiple of 4",
        ),
        ("device:buffer(8, 'vertex'):write(0, 'abc')", "GpuBuffer:write: "),
        (
            "device:buffer(8, 'vertex'):write(0, 'abcd', 2, 4)",
            "GpuBuffer:write: 4 bytes from 2 run past the 4 given",
        ),
        (
            "device:buffer(8, 'vertex'):write(0, {})",
            "GpuBuffer:write: expected a buffer or string, not table",
        ),
        (
            "device:texture({ width = 1, height = 1, format = 'rgba8', usage = 'sampled' })",
            "GpuDevice:texture: no format \"rgba8\": expected one of rgba8Unorm, rgba8UnormSrgb, ",
        ),
        (
            "device:texture({ width = 1, height = 1, format = 'rgba8Unorm', usage = 'sampled', layer = 2 })",
            "unknown GpuDevice:texture option 'layer': expected depth, format, height, layers, mips, samples, shape, usage, or width",
        ),
        (
            "device:texture({ width = 1, height = 1, usage = 'sampled' })",
            "GpuDevice:texture: format is a format's name",
        ),
        ("device:texture('big')", "GpuDevice:texture takes a table, not string"),
        (
            "device:sampler({ address = 'wrap' })",
            "GpuDevice:sampler: address is one of clamp, repeat, mirror, not \"wrap\"",
        ),
    ] {
        let error = runtime
            .exec(&format!("local device = jess.gpu.device()\n{script}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// What a window is described as is checked before anything opens, and the displays are the
/// window system's: asking for them needs `gpu.window`, as opening a window does.
#[cfg(feature = "window")]
#[test]
fn a_window_is_checked_before_it_opens() {
    let Some(runtime) = gpu_runtime("a_window_is_checked_before_it_opens") else {
        return;
    };
    let denied = runtime.exec("jess.gpu.monitors()").unwrap_err().to_string();
    assert!(
        denied.contains("jess.gpu.monitors") && denied.contains("gpu.window"),
        "{denied}"
    );

    let capabilities = ["gpu.device".to_owned(), "gpu.window".to_owned()];
    let runtime = jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &capabilities).unwrap();
    let refusal = runtime
        .exec("jess.gpu.window(jess.gpu.device(), { title = 'jess mode test', fullscreen = 'huge' })")
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("jess.gpu.window: fullscreen is 'windowed', 'borderless', or 'exclusive', not \"huge\""),
        "{refusal}"
    );
    let refusal = runtime
        .exec("jess.gpu.window(jess.gpu.device(), { title = 'jess mode test', maximized = 'yes' })")
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("jess.gpu.window: maximized is a boolean, not \"yes\""),
        "{refusal}"
    );
}

/// A tinted, textured triangle drawn from Luau over a cleared target: a render pipeline, a
/// material bind group by the binding numbers the program's layout reports, a vertex buffer, a
/// depth target, and the pixels read back.
#[cfg(feature = "gpu")]
#[test]
fn a_script_draws_a_triangle() {
    let Some(runtime) = gpu_runtime("a_script_draws_a_triangle") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local program = shader.program({
              attributes = { position = shader.vec2 },
              material = { tint = shader.vec4, diffuse = shader.texture2d },
              vertex = function(input)
                return { position = shader.vec4(input.attributes.position, 0.5, 1) }
              end,
              fragment = function(input)
                return shader.sample(input.material.diffuse, shader.vec2(0.5, 0.5)) * input.material.tint
              end,
            })

            local device = jess.gpu.device()
            local pipeline = device:pipeline(program, { colors = { 'rgba8Unorm' }, depth = 'depth32Float' })
            assert(pipeline.kind == 'render')
            assert(tostring(pipeline) == 'GpuPipeline(render, 1 color target, depth)', tostring(pipeline))

            local tint = device:buffer(program.layout.material.size, 'uniform')
            local tintBytes = buffer.create(16)
            buffer.writef32(tintBytes, 0, 1)
            buffer.writef32(tintBytes, 12, 1)
            tint:write(0, tintBytes)
            local white = device:texture({ width = 1, height = 1, format = 'rgba8Unorm', usage = 'sampled' })
            white:write('\255\255\255\255')

            local bindings = { [0] = tint }
            for _, binding in program.layout.material.bindings do
              bindings[binding.binding] = if binding.kind == 'Sampler' then device:sampler() else white
            end
            local material = pipeline:bind('material', bindings)
            assert(material.frequency == 'material' and tostring(material) == 'GpuBindGroup(material)')

            local corners = buffer.create(24)
            for index, value in { -1, -1, 3, -1, -1, 3 } do
              buffer.writef32(corners, (index - 1) * 4, value)
            end
            local vertices = device:buffer(24, 'vertex')
            vertices:write(0, corners)

            local color = device:texture({ width = 4, height = 4, format = 'rgba8Unorm', usage = 'target' })
            local depth = device:texture({ width = 4, height = 4, format = 'depth32Float', usage = 'target' })
            device:render({
              colors = { { texture = color, clear = { 0, 0, 1, 1 } } },
              depth = { texture = depth, clear = 1 },
              draws = { { pipeline = pipeline, material = material, vertices = vertices, count = 3 } },
            })
            assert(buffer.tostring(color:read()) == string.rep('\255\0\0\255', 16))

            device:render({ colors = { { texture = color, clear = { 0, 0, 1, 1 } } } })
            assert(buffer.tostring(color:read()) == string.rep('\0\0\255\255', 16))
            device:render({
              colors = { color },
              depth = { texture = depth, clear = 0.25 },
              draws = { { pipeline = pipeline, material = material, vertices = vertices, count = 3 } },
            })
            assert(buffer.tostring(color:read()) == string.rep('\0\0\255\255', 16), 'the depth test passed')

            -- A pass reads its draws one at a time, so ten thousand hold no more of the stack than one.
            local one = { pipeline = pipeline, material = material, vertices = vertices, count = 3 }
            device:render({
              colors = { { texture = color, clear = { 0, 0, 0, 0 } } },
              depth = { texture = depth, clear = 1 },
              draws = table.create(10000, one),
            })
            assert(buffer.tostring(color:read()) == string.rep('\255\0\0\255', 16))
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A compute program run from Luau over storage buffers it reads and writes.
#[cfg(feature = "gpu")]
#[test]
fn a_script_dispatches_a_compute_program() {
    let Some(runtime) = gpu_runtime("a_script_dispatches_a_compute_program") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local integrate = shader.compute({
              workgroupSize = { 64 },
              pass = {
                positions = shader.storage(shader.vec4, 'readWrite'),
                step = shader.float,
                velocities = shader.storage(shader.vec4),
              },
              compute = function(input)
                local index = input.builtin.globalInvocationId.x
                local pass = input.pass
                shader.when(shader.less(index, shader.arrayLength(pass.positions)), function()
                  shader.write(pass.positions, index, pass.positions[index] + pass.velocities[index] * pass.step)
                end)
              end,
            })

            local device = jess.gpu.device()
            local pipeline = device:pipeline(integrate)
            assert(pipeline.kind == 'compute' and tostring(pipeline) == 'GpuPipeline(compute 64×1×1)')

            local bytes = buffer.create(64)
            for index = 0, 15 do
              buffer.writef32(bytes, index * 4, index)
            end
            local positions, velocities = device:buffer(64, 'storage'), device:buffer(64, 'storage')
            positions:write(0, bytes)
            velocities:write(0, bytes)
            local step = device:buffer(16, 'uniform')
            local stepBytes = buffer.create(16)
            buffer.writef32(stepBytes, 0, 0.5)
            step:write(0, stepBytes)

            local pass = pipeline:bind('pass', { [0] = step, [1] = positions, [2] = velocities })
            device:dispatch({ pipeline = pipeline, pass = pass, workgroups = { 1, 1, 1 } })
            device:dispatch({ pipeline = pipeline, pass = pass, workgroups = 1 })
            local moved = positions:read()
            for index = 0, 15 do
              assert(buffer.readf32(moved, index * 4) == index * 2, `{index}: {buffer.readf32(moved, index * 4)}`)
            end
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// Each mistake [`pipeline_errors_name_the_mistake`] makes, and what its error says.
#[cfg(feature = "gpu")]
const PIPELINE_MISTAKES: [(&str, &str); 30] = [
    (
        "device:pipeline('shader')",
        "GpuDevice:pipeline takes a shader program, not string",
    ),
    (
        "device:pipeline(draw)",
        "GpuDevice:pipeline: a vertex and fragment program needs a state naming its color targets",
    ),
    (
        "device:pipeline(fill, {})",
        "GpuDevice:pipeline: a compute program has no drawing state, and was given table",
    ),
    (
        "device:pipeline(draw, { color = { 'rgba8Unorm' } })",
        "unknown GpuDevice:pipeline option 'color'",
    ),
    (
        "device:pipeline(draw, { colors = { { format = 'rgba8Unorm', blend = 'over' } } })",
        "blend is one of replace, alpha, premultiplied, additive, not \"over\"",
    ),
    (
        "device:pipeline(draw, { colors = {} })",
        "the program writes 1 color outputs, and the pipeline has 0 color targets",
    ),
    (
        "drawing:bind('frame', {})",
        "GpuPipeline:bind: a frequency is pass, material, or draw, not \"frame\"",
    ),
    (
        "drawing:bind('material', { [5] = target })",
        "the program binds nothing at material binding 5: it binds 0 (the uniform block), 1 (the texture diffuse), 2 (diffuse's sampler)",
    ),
    (
        "drawing:bind('material', { [1] = device:sampler() })",
        "material binding 1 is the texture diffuse: expected a GpuTexture, not userdata",
    ),
    (
        "drawing:bind('pass', {})",
        "GpuPipeline:bind: the program binds nothing per pass",
    ),
    (
        "drawing:bind('material', { [1] = target })",
        "GpuPipeline:bind: the material bind group needs exactly one uniform",
    ),
    (
        "device:render({ colors = { { texture = target, clear = { 0, 0, 0 } } } })",
        "GpuDevice:render: color target 0's clear is four channels, not 3",
    ),
    (
        "device:render({ colors = { { texture = target, clear = 1 } } })",
        "GpuDevice:render: color target 0's clear, four channels, is a table, not 1",
    ),
    (
        "device:render({ colors = { 'target' } })",
        "GpuDevice:render: color target 0, a GpuTexture or is a table, not \"target\"",
    ),
    (
        "device:render({ colors = { target }, draws = { { pipeline = computing, count = 3 } } })",
        "GpuDevice:render: draw 0's pipeline computes: dispatch it with GpuDevice:dispatch",
    ),
    (
        "device:render({ colors = { target }, draws = { { pipeline = drawing } } })",
        "GpuDevice:render: the count is a whole number",
    ),
    (
        "device:render({ colors = { target }, draws = { { pipeline = drawing, count = 3 } } })",
        "draw 0 is invalid: its program binds a material group, and the draw gives none",
    ),
    (
        "device:dispatch({ pipeline = drawing, workgroups = 1 })",
        "GpuDevice:dispatch: the pipeline draws: draw it with GpuDevice:render",
    ),
    (
        "device:dispatch({ pipeline = computing, workgroups = 1 })",
        "the dispatch is invalid: its program binds a pass group, and the dispatch gives none",
    ),
    (
        "device:dispatch({ pipeline = computing, workgroups = { 1, 1, 1, 1 } })",
        "GpuDevice:dispatch: workgroups is a count, or one to three of them, not 4",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, alphaToCoverage = 1 })",
        "GpuDevice:pipeline: alphaToCoverage is a boolean, not 1",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, alphaToCoverage = true })",
        "GpuDevice:pipeline: alpha-to-coverage needs more than one sample a texel to cover: make the pipeline multisampled",
    ),
    (
        "device:pipeline(draw, { colors = { 'rg8Unorm' }, multisampled = true, alphaToCoverage = true })",
        "alpha-to-coverage reads the alpha of color output 0, and a Rg8Unorm target has no alpha it can read",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = 2 } })",
        "GpuDevice:pipeline: the depth bias is a table, not 2",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = { slope = 2 } } })",
        "unknown GpuDevice:pipeline option 'slope'",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = { constant = 0.5 } } })",
        "GpuDevice:pipeline: the depth bias's constant is a whole number from -2147483648 to 2147483647, not 0.5",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = { slopeScale = 'steep' } } })",
        "GpuDevice:pipeline: the depth bias's slopeScale is a number, not \"steep\"",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = { clamp = 1e39, constant = 1 } } })",
        "the depth bias has a slope scale of 0 and a clamp of inf: expected finite numbers",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, depth = { format = 'depth32Float', bias = { slopeScale = -math.huge } } })",
        "GpuDevice:pipeline: the depth bias's slopeScale is a number, not -inf",
    ),
    (
        "device:pipeline(draw, { colors = { 'rgba8Unorm' }, topology = 'lineStrip', depth = { format = 'depth32Float', bias = { constant = 1 } } })",
        "the depth bias moves triangles, and the pipeline draws lines: leave it out of a pipeline of lines or points",
    ),
];

/// What a script gets wrong about pipelines, bind groups, passes, and dispatches is named.
#[cfg(feature = "gpu")]
#[test]
fn pipeline_errors_name_the_mistake() {
    let Some(runtime) = gpu_runtime("pipeline_errors_name_the_mistake") else {
        return;
    };
    // What every case starts from: a device, a render pipeline whose material binds a uniform
    // block and a texture, a compute pipeline, and a target.
    let prelude = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local draw = shader.program({
              material = { tint = shader.vec4, diffuse = shader.texture2d },
              vertex = function(input) return { position = shader.vec4(0, 0, 0, 1) } end,
              fragment = function(input) return input.material.tint end,
            })
            local fill = shader.compute({
              workgroupSize = 1,
              pass = { values = shader.storage(shader.uint, 'readWrite') },
              compute = function(input) shader.write(input.pass.values, 0, shader.uint(7)) end,
            })
            local drawing = device:pipeline(draw, { colors = { 'rgba8Unorm' } })
            local computing = device:pipeline(fill)
            local target = device:texture({ width = 1, height = 1, format = 'rgba8Unorm', usage = 'target' })
        ";
    for (script, expected) in PIPELINE_MISTAKES {
        let error = runtime.exec(&format!("{prelude}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// A script's pipeline covers samples by alpha and biases depth: half-transparent red over blue
/// resolves to some of each, nothing at all is drawn at alpha 0, and of two surfaces at one depth
/// the biased one wins.
#[cfg(feature = "gpu")]
#[test]
fn a_script_covers_samples_by_alpha_and_biases_depth() {
    let Some(runtime) = gpu_runtime("a_script_covers_samples_by_alpha_and_biases_depth") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            assert(type(device.depthBiasClamp) == 'boolean')
            local flat = shader.program({
              material = { color = shader.vec4 },
              vertex = function(input)
                local index = input.builtin.vertexIndex
                local corner = shader.vec2(
                  shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2))),
                  shader.float(shader.bitAnd(index, shader.uint(2)))
                )
                return { position = shader.vec4(corner * 2 - 1, 0.5, 1) }
              end,
              fragment = function(input) return input.material.color end,
            })
            local function draw(pipeline, values: { number })
              local bytes = buffer.create(16)
              for index, value in values do
                buffer.writef32(bytes, (index - 1) * 4, value)
              end
              local block = device:buffer(16, 'uniform')
              block:write(0, bytes)
              return { pipeline = pipeline, material = pipeline:bind('material', { [0] = block }), count = 3 }
            end
            local function image(format: string, samples: number?)
              return device:texture({ width = 4, height = 4, format = format, usage = 'target', samples = samples })
            end

            local covering = device:pipeline(flat, {
              colors = { 'rgba8Unorm' },
              multisampled = true,
              alphaToCoverage = true,
            })
            local function resolved(alpha: number)
              local screen = image('rgba8Unorm')
              device:render({
                colors = { { texture = image('rgba8Unorm', 4), clear = { 0, 0, 1, 1 }, store = false, resolve = screen } },
                draws = { draw(covering, { 1, 0, 0, alpha }) },
              })
              local pixels = screen:read()
              return buffer.readu8(pixels, 0), buffer.readu8(pixels, 2)
            end
            local red, blue = resolved(0)
            assert(red == 0 and blue == 255, `alpha 0 covers nothing, not {red} red and {blue} blue`)
            red, blue = resolved(1)
            assert(red == 255 and blue == 0, `alpha 1 covers everything, not {red} red and {blue} blue`)
            red, blue = resolved(0.5)
            assert(red > 0 and red < 255 and blue > 0 and blue < 255, `{red} red and {blue} blue`)

            local function tested(bias)
              return device:pipeline(flat, {
                colors = { 'rgba8Unorm' },
                depth = { format = 'depth32Float', bias = bias },
              })
            end
            local plain, nearer = tested(nil), tested({ constant = -1024, slopeScale = -1 })
            local function winner(over)
              local screen = image('rgba8Unorm')
              device:render({
                colors = { { texture = screen, clear = { 0, 0, 0, 1 } } },
                depth = { texture = image('depth32Float'), clear = 1 },
                draws = { draw(plain, { 1, 0, 0, 1 }), draw(over, { 0, 1, 0, 1 }) },
              })
              return buffer.readu32(screen:read(), 0)
            end
            assert(winner(plain) == 0xff0000ff, 'the first drawn keeps a depth it ties for')
            assert(winner(nearer) == 0xff00ff00, 'the nearer one wins')

            -- A bias of nothing is the state without one, and a bias is part of the state.
            local before = device.pipelines
            assert(tested({}) ~= nil and tested({ constant = 0, clamp = 0 }) ~= nil)
            assert(tested({ slopeScale = -1, constant = -1024 }) ~= nil)
            local after = device.pipelines
            assert(after.compiled == before.compiled and after.reused == before.reused + 3)
            assert(tostring(nearer) == 'GpuPipeline(render, 1 color target, depth)', tostring(nearer))
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// What `a_script_keeps_draw_sets` runs first.
#[cfg(feature = "gpu")]
const DRAW_SETS: &str = r"
            local shader = require('@jess/shader')
            local program = shader.program({
              attributes = { position = shader.vec2 },
              pass = { tint = shader.vec4 },
              material = { color = shader.vec4 },
              vertex = function(input)
                return { position = shader.vec4(input.attributes.position, 0.5, 1) }
              end,
              fragment = function(input) return input.material.color * input.pass.tint end,
            })
            local device = jess.gpu.device()
            local pipeline = device:pipeline(program, { colors = { 'rgba8Unorm' } })
            local color = device:buffer(16, 'uniform')
            local material = pipeline:bind('material', { [0] = color })
            local vertices = device:buffer(48, 'vertex')

            local set = device:drawSet({
              pipeline = pipeline,
              material = material,
              vertices = vertices,
              count = 6,
              tags = { 'opaque', 'shadow' },
            })
            -- What a script changes is what the next commit applies, all of it at once.
            assert(not set.added and device:commit() and set.added and not device:commit())
            assert(set.count == 6 and set.instanceCount == 1 and set.visible)
            assert(table.concat(set.tags, ' ') == 'opaque shadow')
            assert(tostring(set) == 'GpuDrawSet(6 vertices, opaque shadow)', tostring(set))

            set.count = 3
            set.visible = false
            assert(set.count == 6 and set.visible, 'not yet committed')
            assert(device.room.changes == 65536 - 2, tostring(device.room.changes))
            device:commit()
            assert(set.count == 3 and not set.visible)
            assert(tostring(set) == 'GpuDrawSet(3 vertices, opaque shadow, hidden)', tostring(set))

            assert(set:remove() and set.added)
            device:commit()
            assert(not set.added and not set:remove())
            set:add()
            set:add()
            device:commit()
            assert(set.added)

            -- A material change writes a buffer; it compiles nothing, and the same program and
            -- state made again is the pipeline the device already has.
            local before = device.pipelines
            color:write(0, buffer.create(16))
            assert(device:pipeline(program, { colors = { 'rgba8Unorm' } }) ~= nil)
            local after = device.pipelines
            assert(after.compiled == before.compiled and after.reused == before.reused + 1)
";

/// A draw set made from Luau is kept on its device until it is removed; its count, instance
/// count, and visibility change in place, checked as a pass checks a draw.
#[cfg(feature = "gpu")]
#[test]
fn a_script_keeps_draw_sets() {
    let Some(runtime) = gpu_runtime("a_script_keeps_draw_sets") else {
        return;
    };
    runtime.exec(DRAW_SETS).unwrap_or_else(|error| panic!("{error}"));

    let prelude = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local program = shader.program({
              attributes = { position = shader.vec2 },
              material = { color = shader.vec4 },
              vertex = function(input) return { position = shader.vec4(input.attributes.position, 0, 1) } end,
              fragment = function(input) return input.material.color end,
            })
            local pipeline = device:pipeline(program, { colors = { 'rgba8Unorm' } })
            local material = pipeline:bind('material', { [0] = device:buffer(16, 'uniform') })
            local vertices = device:buffer(48, 'vertex')
            local set = device:drawSet({ pipeline = pipeline, material = material, vertices = vertices, count = 6 })
        ";
    for (script, expected) in [
        ("device:drawSet(1)", "GpuDevice:drawSet takes a table, not number"),
        (
            "device:drawSet({ pipeline = pipeline, pass = material, count = 1 })",
            "unknown GpuDevice:drawSet option 'pass'",
        ),
        (
            "device:drawSet({ pipeline = pipeline, vertices = vertices, count = 6 })",
            "GpuDevice:drawSet: the draw set is invalid: its program binds a material group, and the draw gives none",
        ),
        (
            "device:drawSet({ pipeline = device:pipeline(shader.compute({ workgroupSize = 1, \
             compute = function() end })), count = 1 })",
            "GpuDevice:drawSet: the pipeline computes: a draw set draws, so it needs a render pipeline",
        ),
        (
            "device:drawSet({ pipeline = pipeline, material = material, vertices = vertices, count = 6, tags = { 1 } })",
            "GpuDevice:drawSet: a tag is a string, not 1",
        ),
        (
            "set.count = 7",
            "GpuDrawSet.count: the draw set is invalid: 7 vertices of 8 bytes run past its 48-byte vertex buffer",
        ),
        ("set.visible = 1", "GpuDrawSet.visible: visible is a boolean, not 1"),
    ] {
        let error = runtime.exec(&format!("{prelude}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// What `a_script_draws_ranges_of_shared_buffers` runs, and what its mistakes start from.
#[cfg(feature = "gpu")]
const RANGES: &str = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local program = shader.program({
              attributes = { position = shader.vec2 },
              instance = { offset = shader.vec2, tint = shader.vec4 },
              vertex = function(input)
                return {
                  position = shader.vec4(input.attributes.position + input.instance.offset, 0, 1),
                  tint = input.instance.tint,
                }
              end,
              fragment = function(input) return input.tint end,
            })
            local pipeline = device:pipeline(program, { colors = { 'rgba8Unorm' } })

            local function floats(usage: string, values: { number })
              local bytes = buffer.create(#values * 4)
              for index, value in values do
                buffer.writef32(bytes, (index - 1) * 4, value)
              end
              local made = device:buffer(#values * 4, usage)
              made:write(0, bytes)
              return made
            end

            -- A bar as tall as the target, then a short one: two meshes in one vertex buffer, each
            -- indexed from its own first vertex, in one index buffer.
            local vertices = floats('vertex', {
              -0.5, -1, 0.5, -1, 0.5, 1, -0.5, 1,
              -0.5, -0.25, 0.5, -0.25, 0.5, 0.25, -0.5, 0.25,
            })
            local listed = buffer.create(48)
            for index, vertex in { 0, 1, 2, 0, 2, 3, 0, 1, 2, 0, 2, 3 } do
              buffer.writeu32(listed, (index - 1) * 4, vertex)
            end
            local indices = device:buffer(48, 'index')
            indices:write(0, listed)
            -- Two groups of one instance: white on the left, red on the right.
            local instances = floats('vertex', { -0.5, 0, 1, 1, 1, 1, 0.5, 0, 1, 0, 0, 1 })
            assert(program.layout.instance.stride == 24)

            local tall = device:drawSet({
              pipeline = pipeline,
              vertices = vertices,
              indices = indices,
              instances = instances,
              count = 6,
              tags = { 'scene' },
            })
            local short = device:drawSet({
              pipeline = pipeline,
              vertices = vertices,
              indices = indices,
              instances = instances,
              count = 6,
              first = 6,
              baseVertex = 4,
              instancesOffset = 24,
              tags = { 'scene' },
            })
            local plan = device:plan({
              name = 'ranges',
              viewport = { width = 16, height = 16 },
              targets = { { name = 'color', format = 'rgba8Unorm', kept = true } },
              passes = {
                { name = 'scene', kind = 'draw', tags = { 'scene' }, colors = { { target = 'color', clear = { 0, 0, 0, 1 } } } },
              },
            })

            local function drawn(): string
              device:commit()
              plan:run()
              local pixels = plan:read('color')
              local seen = {}
              for _, at in { { 4, 8 }, { 4, 1 }, { 12, 8 }, { 12, 1 } } do
                local start = (at[2] * 16 + at[1]) * 4
                local red, green = buffer.readu8(pixels, start), buffer.readu8(pixels, start + 1)
                table.insert(seen, if red == 0 then 'black' elseif green == 0 then 'red' else 'white')
              end
              return table.concat(seen, ' ')
            end

            assert(drawn() == 'white white red black', drawn())
            assert(short.first == 6 and short.baseVertex == 4 and short.instancesOffset == 24 and short.verticesOffset == 0)

";

/// What `RANGES` goes on to do with its sets.
#[cfg(feature = "gpu")]
const RANGE_CHANGES: &str = r"
            -- The same set draws the other mesh from the next commit on: nothing is made again.
            local made = device.made
            short:change({ first = 0, baseVertex = 0 })
            assert(short.first == 6, 'not yet committed')
            assert(device.room.changes == 65536 - 1, 'one change')
            assert(drawn() == 'white white red red', drawn())
            assert(short.first == 0 and short.baseVertex == 0)
            short.baseVertex = 4
            assert(drawn() == 'white white red black', drawn())
            short.verticesOffset = 32
            short.baseVertex = 0
            assert(drawn() == 'white white red black', drawn())
            assert(device.made.buffers == made.buffers and device.made.pipelines == made.pipelines)

            -- Changes made between two commits add up: the count asked for is the one `first` is checked with.
            tall.count = 3
            tall.first = 9
            assert(tall.count == 6 and tall.first == 0)
            device:commit()
            assert(tall.count == 3 and tall.first == 9)
            tall:change({ count = 6, first = 0 })

            -- No instances draw nothing, as no vertices do.
            short.instanceCount = 0
            assert(drawn() == 'white white black black', drawn())
            short.instanceCount = 1
            tall.count = 0
            assert(drawn() == 'black black red black', drawn())
";

/// Two meshes in one vertex buffer and one index buffer, two groups of instances in one instance
/// buffer, and two draw sets that each draw one mesh with one group; a set's range changes what it
/// draws without anything being made again, and a range its buffers don't hold is refused.
#[cfg(feature = "gpu")]
#[test]
fn a_script_draws_ranges_of_shared_buffers() {
    let Some(runtime) = gpu_runtime("a_script_draws_ranges_of_shared_buffers") else {
        return;
    };
    runtime
        .exec(&format!("{RANGES}{RANGE_CHANGES}"))
        .unwrap_or_else(|error| panic!("{error}"));

    for (script, expected) in [
        (
            "short.first = 7",
            "GpuDrawSet.first: the draw set is invalid: 6 indices of 4 bytes from index 7 run past its 48-byte index \
             buffer",
        ),
        (
            "short:change({ count = 12, first = 6 })",
            "GpuDrawSet:change: the draw set is invalid: 12 indices of 4 bytes from index 6 run past its 48-byte index \
             buffer",
        ),
        (
            "short.instancesOffset = 48",
            "GpuDrawSet.instancesOffset: the draw set is invalid: its instances start 48 bytes into its 48-byte \
             instance buffer: expected a multiple of 4 before its end",
        ),
        (
            "short.instanceCount = 2",
            "GpuDrawSet.instanceCount: the draw set is invalid: 2 instances of 24 bytes, 24 bytes in, run past its \
             48-byte instance buffer",
        ),
        (
            "short.verticesOffset = 6",
            "GpuDrawSet.verticesOffset: the draw set is invalid: its vertices start 6 bytes into its 64-byte vertex \
             buffer: expected a multiple of 4 before its end",
        ),
        (
            "short.baseVertex = 0.5",
            "GpuDrawSet.baseVertex: the base vertex is a whole number from -2147483648 to 2147483647, not 0.5",
        ),
        (
            "short.first = -1",
            "GpuDrawSet.first: first is a whole number from 0 to 4294967295, not -1",
        ),
        ("short:change(6)", "GpuDrawSet:change takes a table, not number"),
        (
            "short:change({ visible = false })",
            "unknown GpuDrawSet:change option 'visible'",
        ),
        (
            "device:drawSet({ pipeline = pipeline, vertices = vertices, instances = instances, count = 3, \
             baseVertex = 4 })",
            "GpuDevice:drawSet: the draw set is invalid: its base vertex is added to indices, and the draw has none",
        ),
        (
            "device:render({ colors = { { texture = device:texture({ width = 16, height = 16, format = 'rgba8Unorm', \
             usage = 'target' }), clear = { 0, 0, 0, 1 } } }, draws = { { pipeline = pipeline, vertices = vertices, \
             instances = instances, count = 6, first = 3 } } })",
            "GpuDevice:render: draw 0 is invalid: 6 vertices of 8 bytes from vertex 3 run past its 64-byte vertex \
             buffer",
        ),
    ] {
        let error = runtime.exec(&format!("{RANGES}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// A mask shows and hides many sets as one change; a plan says what each pass of its last run
/// drew; and the device says how many bytes its buffers and textures hold.
#[cfg(feature = "gpu")]
#[test]
fn a_script_masks_sets_and_counts_what_it_drew() {
    let Some(runtime) = gpu_runtime("a_script_masks_sets_and_counts_what_it_drew") else {
        return;
    };
    let script = format!(
        "{RANGES}
            local stats = plan:stats()
            assert(#stats == 1 and stats[1].pass == 'scene' and stats[1].ran, 'one pass')
            assert(stats[1].draws == 2 and stats[1].indirect == 0 and stats[1].instances == 2)
            assert(stats[1].vertices == 12 and stats[1].primitives == 4)

            local both = device:visibility({{ tall, short }})
            assert(both.count == 2 and tostring(both) == 'GpuVisibility(2 sets)', tostring(both))
            local room = device.room.bytes
            both:show(buffer.fromstring('\\0\\1'))
            assert(tall.visible, 'not yet committed')
            assert(device.room.changes == 65536 - 1 and device.room.bytes == room - 2)
            assert(drawn() == 'black black red black', drawn())
            assert(not tall.visible and short.visible)
            assert(plan:stats()[1].draws == 1 and plan:stats()[1].vertices == 6)
            -- A mask may be part of a longer one; a set's own `visible` still works after it.
            both:show('\\1\\1\\0', 1)
            tall.visible = true
            assert(drawn() == 'white white black black', drawn())
            short:change({{ instanceCount = 0 }})
            short.visible = true
            assert(drawn() == 'white white black black', drawn())
            assert(plan:stats()[1].draws == 1, 'a draw of nothing is not a draw')

            local before = device.memory
            assert(before.buffers >= 64 + 48 + 48 and before.textures >= 16 * 16 * 4)
            local more = device:buffer(64, 'vertex')
            local mipped = device:texture({{ width = 8, height = 8, format = 'rgba8Unorm', mips = 2, usage = 'sampled' }})
            assert(device.memory.buffers == before.buffers + 64, 'a buffer holds its size')
            assert(device.memory.textures == before.textures + (64 + 16) * 4, 'a texture holds every level')
            assert(more.size == 64 and mipped.width == 8)
            -- Every slice of a volume, every face of a cube, and a depth of four bytes a texel.
            for _, case in {{
              {{ {{ shape = '3d', depth = 16, mips = 2 }}, (16 * 16 * 16 + 8 * 8 * 8) * 4 }},
              {{ {{ shape = 'cube' }}, 16 * 16 * 6 * 4 }},
              {{ {{ format = 'depth24Plus' }}, 16 * 16 * 4 }},
            }} do
              local desc = {{ width = 16, height = 16, format = 'rgba8Unorm', usage = 'sampled' }}
              for key, value in case[1] do
                desc[key] = value
              end
              local held = device.memory.textures
              local texture = device:texture(desc)
              assert(device.memory.textures == held + case[2], `{{texture}}: {{device.memory.textures - held}}`)
            end

            -- A pass left out of a run ran nothing, which is not the same as drawing nothing.
            plan:setEnabled('scene', false)
            plan:run()
            assert(not plan:stats()[1].ran and plan:stats()[1].draws == 0)
            plan:setEnabled('scene', true)
            plan:run()
            assert(plan:stats()[1].ran and plan:stats()[1].draws == 1)
            local none = device:visibility({{}})
            none:show('')
            assert(none.count == 0 and not device:commit(), 'a mask of nothing is no change')
        "
    );
    runtime.exec(&script).unwrap_or_else(|error| panic!("{error}"));

    for (script, expected) in [
        (
            "device:visibility({ tall, short }):show(buffer.create(1))",
            "GpuVisibility:show: the mask is 1 bytes long from where it starts, and there are 2 sets: expected a \
             byte for each",
        ),
        (
            "device:visibility({ tall, 3 })",
            "GpuDevice:visibility takes a GpuDrawSet, not number",
        ),
        ("device:visibility(tall)", "GpuDevice:visibility: the sets"),
        (
            "device:visibility({ tall }):show(4)",
            "GpuVisibility:show: expected a buffer or string, not number",
        ),
    ] {
        let error = runtime.exec(&format!("{RANGES}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// An indexed indirect draw whose arguments start at the second instance draws that instance, on
/// a device that can; one that can't refuses it by name. It never draws nothing and says nothing.
#[cfg(feature = "gpu")]
#[test]
fn a_script_draws_indirectly_from_a_first_instance() {
    let Some(runtime) = gpu_runtime("a_script_draws_indirectly_from_a_first_instance") else {
        return;
    };
    let script = format!(
        "{RANGES}
            local words = buffer.create(20)
            for index, word in {{ 6, 1, 0, 0, 1 }} do
              buffer.writeu32(words, (index - 1) * 4, word)
            end
            local arguments = device:buffer(20, 'indirect')
            arguments:write(0, words)
            tall:remove()
            short:remove()
            device:drawSet({{
              pipeline = pipeline,
              vertices = vertices,
              indices = indices,
              instances = instances,
              indirect = arguments,
              tags = {{ 'scene' }},
            }})
            assert(drawn() == 'black black red red', drawn())
            assert(device.indirectFirstInstance and device.baseVertex)
        "
    );
    match runtime.exec(&script) {
        Ok(()) => {}
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains("its indirect arguments start at instance 1"), "{error}");
            runtime
                .exec("assert(not jess.gpu.device().indirectFirstInstance, 'a device that can was refused')")
                .unwrap_or_else(|error| panic!("{error}"));
        }
    }
}

/// What `a_script_draws_from_vertex_streams` runs, and what its mistakes start from.
#[cfg(feature = "gpu")]
const STREAMS: &str = r"
            local render = require('@jess/render')
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local program = shader.program({
              attributes = { position = shader.vec2 },
              streams = { { color = shader.vec3 }, { fade = shader.float } },
              vertex = function(input)
                return {
                  position = shader.vec4(input.attributes.position, 0, 1),
                  color = input.attributes.color * input.attributes.fade,
                }
              end,
              fragment = function(input) return shader.vec4(input.color, 1) end,
            })
            local layout = program.layout
            assert(layout.attributes.stride == 8 and #layout.streams == 2)
            assert(layout.streams[1].stride == 12 and layout.streams[2].stride == 4)
            assert(layout.streams[1].attributes[1].name == 'color' and layout.streams[1].attributes[1].location == 1)
            assert(layout.streams[2].attributes[1].location == 2)

            -- Two triangles, the left half then the right, in every buffer: red at full strength, then
            -- green at half.
            local function filled(stream: number?, name: string, values)
              local vertices = render.vertices(layout, 6, stream)
              for index = 1, 6 do
                vertices:set(index, name, values(index))
              end
              local gpuBuffer = device:buffer(vertices.stride * vertices.count, 'vertex')
              vertices:upload(gpuBuffer)
              return gpuBuffer
            end

            local corners = { { -1, -1 }, { 0, -1 }, { -1, 3 }, { 0, -1 }, { 1, -1 }, { 0, 3 } }
            local positions = filled(nil, 'position', function(index) return corners[index] end)
            local colors = filled(1, 'color', function(index) return if index <= 3 then { 1, 0, 0 } else { 0, 1, 0 } end)
            local fades = filled(2, 'fade', function(index) return if index <= 3 then 1 else 0.6 end)

            local pipeline = device:pipeline(program, { colors = { 'rgba8Unorm' } })
            local target = device:texture({ width = 16, height = 16, format = 'rgba8Unorm', usage = 'target' })
            local function drawn(draw): string
              draw.pipeline = pipeline
              device:render({ colors = { { texture = target, clear = { 0, 0, 0, 1 } } }, draws = { draw } })
              local pixels = target:read()
              local seen = {}
              for _, column in { 2, 13 } do
                local at = (12 * 16 + column) * 4
                table.insert(seen, `{buffer.readu8(pixels, at)},{buffer.readu8(pixels, at + 1)},{buffer.readu8(pixels, at + 2)}`)
              end
              return table.concat(seen, ' ')
            end

            local all = { positions, colors, fades }
            assert(drawn({ vertices = all, count = 6 }) == '255,0,0 0,153,0', drawn({ vertices = all, count = 6 }))
            -- A range of the vertices is a range of every stream.
            assert(drawn({ vertices = all, count = 3, first = 3 }) == '0,0,0 0,153,0')

            local set = device:drawSet({ pipeline = pipeline, vertices = all, count = 6, tags = { 'scene' } })
            assert(set.count == 6)
";

/// A program's per-vertex attributes in three buffers: the vertex buffer and two streams, bound
/// in the order the program declares them, drawn whole and as a range; a draw that gives too few,
/// one too short, or its vertices from an offset is refused.
#[cfg(feature = "gpu")]
#[test]
fn a_script_draws_from_vertex_streams() {
    let Some(runtime) = gpu_runtime("a_script_draws_from_vertex_streams") else {
        return;
    };
    runtime.exec(STREAMS).unwrap_or_else(|error| panic!("{error}"));

    for (script, expected) in [
        (
            "drawn({ vertices = positions, count = 6 })",
            "GpuDevice:render: draw 0 is invalid: its program reads 2 streams, and the draw gives 0",
        ),
        (
            "drawn({ vertices = { positions, colors, fades, fades }, count = 6 })",
            "draw 0 is invalid: its program reads 2 streams, and the draw gives 3",
        ),
        (
            "drawn({ vertices = { positions, colors, device:buffer(16, 'vertex') }, count = 6 })",
            "draw 0 is invalid: 6 vertices of 4 bytes run past its 16-byte stream 2",
        ),
        (
            "drawn({ vertices = { positions, colors, device:buffer(24, 'uniform') }, count = 6 })",
            "draw 0 is invalid: its stream 2 isn't a vertex buffer",
        ),
        (
            "drawn({ vertices = all, count = 3, verticesOffset = 24 })",
            "draw 0 is invalid: its vertices start 24 bytes in, and its streams at their starts: with streams, name \
             a range by its first vertex or base vertex",
        ),
        (
            "drawn({ vertices = { positions, 3 }, count = 6 })",
            "GpuDevice:render: vertices is a GpuBuffer or a list of them, and the list holds number",
        ),
        (
            "drawn({ vertices = {}, count = 6 })",
            "GpuDevice:render: vertices is a GpuBuffer or a list of them, and this is empty",
        ),
        (
            "drawn({ vertices = { positions, colors, fades = fades }, count = 6 })",
            "GpuDevice:render: vertices is a GpuBuffer or a list of them, and this is not a list",
        ),
        (
            "device:drawSet({ pipeline = pipeline, vertices = { positions, colors }, count = 6 })",
            "GpuDevice:drawSet: the draw set is invalid: its program reads 2 streams, and the draw gives 1",
        ),
        (
            // Room for seven vertices, and streams for six: the range is every buffer's.
            "local roomy = device:buffer(56, 'vertex') \
             device:drawSet({ pipeline = pipeline, vertices = { roomy, colors, fades }, count = 6 }).first = 1",
            "GpuDrawSet.first: the draw set is invalid: 7 vertices of 12 bytes run past its 72-byte stream 1",
        ),
        (
            "shader.program({ attributes = { position = shader.vec2 }, streams = { { position = shader.vec2 } }, \
             vertex = function(input) return { position = shader.vec4(input.attributes.position, 0, 1) } end, \
             fragment = function() return shader.vec4(1) end })",
            "attribute \"position\" is declared twice",
        ),
        (
            "shader.program({ streams = { { color = shader.vec3 } }, \
             vertex = function(input) return { position = shader.vec4(input.attributes.color, 1) } end, \
             fragment = function() return shader.vec4(1) end })",
            "streams sit beside attributes: a program with streams declares at least one attribute",
        ),
        (
            "shader.program({ attributes = { position = shader.vec2 }, streams = { skin = { weight = shader.float } }, \
             vertex = function(input) return { position = shader.vec4(input.attributes.position, 0, 1) } end, \
             fragment = function() return shader.vec4(1) end })",
            "streams must be a list",
        ),
        (
            "shader.program({ streams = { {} }, vertex = function() return { position = shader.vec4(0) } end, \
             fragment = function() return shader.vec4(1) end })",
            "streams[1] declares nothing: a stream holds at least one attribute",
        ),
        (
            "shader.program({ streams = { 3 }, vertex = function() return { position = shader.vec4(0) } end, \
             fragment = function() return shader.vec4(1) end })",
            "streams[1] must be a table of shader types, not number",
        ),
        (
            "render.vertices(layout, 3, 3)",
            "@jess/render: the program has no stream 3 attributes",
        ),
    ] {
        let error = runtime.exec(&format!("{STREAMS}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// Streams beside everything else a draw has: instances, indices with a base vertex, and a draw
/// set a plan draws; and two programs that lower to the same WGSL, one with a stream and one
/// without, each get a pipeline of their own.
#[cfg(feature = "gpu")]
#[test]
fn streams_draw_with_instances_and_indices_and_never_share_a_pipeline() {
    let Some(runtime) = gpu_runtime("streams_draw_with_instances_and_indices_and_never_share_a_pipeline") else {
        return;
    };
    runtime.exec(BESIDE_STREAMS).unwrap_or_else(|error| panic!("{error}"));
}

/// What `streams_draw_with_instances_and_indices_and_never_share_a_pipeline` runs.
#[cfg(feature = "gpu")]
const BESIDE_STREAMS: &str = r"
            local render = require('@jess/render')
            local shader = require('@jess/shader')
            local device = jess.gpu.device()

            local function program(streams)
              return shader.program({
                attributes = if streams then { position = shader.vec2 } else { position = shader.vec2, shade = shader.float },
                streams = if streams then { { shade = shader.float } } else nil,
                instance = { offset = shader.vec2 },
                vertex = function(input)
                  return {
                    position = shader.vec4(input.attributes.position + input.instance.offset, 0, 1),
                    shade = input.attributes.shade,
                  }
                end,
                fragment = function(input) return shader.vec4(input.shade, input.shade, input.shade, 1) end,
              })
            end

            -- The same attributes at the same locations: one program keeps them in one buffer,
            -- the other splits them, and a pipeline of one is no pipeline of the other.
            local joined, split = program(false), program(true)
            assert(joined.layout.attributes.stride == 12 and #joined.layout.streams == 0)
            assert(split.layout.attributes.stride == 8 and split.layout.streams[1].stride == 4)
            local state = { colors = { 'rgba8Unorm' } }
            local before = device.pipelines.compiled
            local joinedPipeline, splitPipeline = device:pipeline(joined, state), device:pipeline(split, state)
            assert(device.pipelines.compiled == before + 2, 'two layouts, two pipelines')

            -- Two quads' worth of corners: a tall one, then a short one, with a shade a corner.
            local corners = {
              { -0.5, -1 }, { 0.5, -1 }, { 0.5, 1 }, { -0.5, 1 },
              { -0.5, -0.25 }, { 0.5, -0.25 }, { 0.5, 0.25 }, { -0.5, 0.25 },
            }
            local function filled(layout, stream, name, values)
              local vertices = render.vertices(layout, 8, stream)
              for index = 1, 8 do
                vertices:set(index, name, values(index))
              end
              local gpuBuffer = device:buffer(vertices.stride * vertices.count, 'vertex')
              vertices:upload(gpuBuffer)
              return gpuBuffer
            end
            local positions = filled(split.layout, nil, 'position', function(index) return corners[index] end)
            local shades = filled(split.layout, 1, 'shade', function(index) return if index <= 4 then 1 else 0.6 end)

            local listed = buffer.create(24)
            for index, corner in { 0, 1, 2, 0, 2, 3 } do
              buffer.writeu32(listed, (index - 1) * 4, corner)
            end
            local indices = device:buffer(24, 'index')
            indices:write(0, listed)
            local offsets = render.vertices(split.layout, 2, 'instance')
            offsets:set(1, 'offset', { -0.5, 0 })
            offsets:set(2, 'offset', { 0.5, 0 })
            local instances = device:buffer(offsets.stride * 2, 'vertex')
            offsets:upload(instances)

            -- The short quad, by base vertex, at the second instance: every per-vertex buffer
            -- moves with the base vertex, and the instances with their own offset.
            device:drawSet({
              pipeline = splitPipeline,
              vertices = { positions, shades },
              instances = instances,
              instancesOffset = 8,
              indices = indices,
              count = 6,
              baseVertex = 4,
              tags = { 'scene' },
            })
            local plan = device:plan({
              name = 'streams',
              viewport = { width = 16, height = 16 },
              targets = { { name = 'color', format = 'rgba8Unorm', kept = true } },
              passes = {
                { name = 'scene', kind = 'draw', tags = { 'scene' }, colors = { { target = 'color', clear = { 0, 0, 0, 1 } } } },
              },
            })
            device:commit()
            plan:run()
            local pixels = plan:read('color')
            local function red(column, row) return buffer.readu8(pixels, (row * 16 + column) * 4) end
            assert(red(12, 8) == 153, `the short quad's shade, on the right: {red(12, 8)}`)
            assert(red(12, 1) == 0 and red(4, 8) == 0, 'nothing above it, and nothing on the left')

            -- The joined program's pipeline still takes one buffer, after the split one was made.
            local target = device:texture({ width = 16, height = 16, format = 'rgba8Unorm', usage = 'target' })
            local both = render.vertices(joined.layout, 3)
            for index, corner in { { -1, -1 }, { 3, -1 }, { -1, 3 } } do
              both:set(index, 'position', corner)
              both:set(index, 'shade', 1)
            end
            local single = device:buffer(both.stride * 3, 'vertex')
            both:upload(single)
            device:render({
              colors = { { texture = target, clear = { 0, 0, 0, 1 } } },
              draws = { { pipeline = joinedPipeline, vertices = single, instances = instances, count = 3 } },
            })
            assert(buffer.readu8(target:read(), (8 * 16 + 8) * 4) == 255)
";

/// A plan described in Luau: opaque draw sets with depth, an overlay depth tested read-only, a
/// fullscreen pass sampling the result into an imported target, and a copy of that into an
/// imported buffer, run again after a set changes, and resized.
#[cfg(feature = "gpu")]
#[test]
fn a_script_plans_a_frame_and_runs_it() {
    let Some(runtime) = gpu_runtime("a_script_plans_a_frame_and_runs_it") else {
        return;
    };
    runtime.exec(FRAME_PLAN).unwrap_or_else(|error| panic!("{error}"));
}

/// What `a_script_plans_a_frame_and_runs_it` runs.
#[cfg(feature = "gpu")]
const FRAME_PLAN: &str = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()

            local lit = shader.program({
              attributes = { position = shader.vec3 },
              pass = { tint = shader.vec4 },
              material = { color = shader.vec4 },
              vertex = function(input) return { position = shader.vec4(input.attributes.position, 1) } end,
              fragment = function(input) return input.material.color * input.pass.tint end,
            })
            local solid = device:pipeline(lit, { colors = { 'rgba8Unorm' }, depth = 'depth32Float' })
            local glaze = device:pipeline(lit, {
              colors = { 'rgba8Unorm' },
              depth = { format = 'depth32Float', write = false },
            })

            local function uniform(values: { number })
              local bytes = buffer.create(16)
              for index, value in values do
                buffer.writef32(bytes, (index - 1) * 4, value)
              end
              local block = device:buffer(16, 'uniform')
              block:write(0, bytes)
              return block
            end

            local function rectangle(pipeline, left, right, depth, color, tag)
              local corners = { left, -1, right, -1, left, 1, right, -1, right, 1, left, 1 }
              local bytes = buffer.create(72)
              for vertex = 0, 5 do
                buffer.writef32(bytes, vertex * 12, corners[vertex * 2 + 1])
                buffer.writef32(bytes, vertex * 12 + 4, corners[vertex * 2 + 2])
                buffer.writef32(bytes, vertex * 12 + 8, depth)
              end
              local vertices = device:buffer(72, 'vertex')
              vertices:write(0, bytes)
              return device:drawSet({
                pipeline = pipeline,
                material = pipeline:bind('material', { [0] = uniform(color) }),
                vertices = vertices,
                count = 6,
                tags = { tag },
              })
            end

            local green = rectangle(solid, -1, 0, 0.25, { 0, 1, 0, 1 }, 'opaque')
            local red = rectangle(solid, -1, 1, 0.5, { 1, 0, 0, 1 }, 'opaque')
            local overlay = rectangle(glaze, -1, 1, 0.4, { 0, 0, 1, 1 }, 'overlay')
            local tint = solid:bind('pass', { [0] = uniform({ 0.6, 0.6, 0.6, 1 }) })

            local swap = shader.program({
              material = { scene = shader.texture2d },
              vertex = function(input)
                local index = input.builtin.vertexIndex
                local corner = shader.vec2(
                  shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2))),
                  shader.float(shader.bitAnd(index, shader.uint(2)))
                )
                return { position = shader.vec4(corner * 2 - 1, 0, 1) }
              end,
              fragment = function(input)
                local texel = shader.load(input.material.scene, shader.vec2u(input.builtin.position.xy), 0)
                return texel.zyxw
              end,
            })
            local present = device:pipeline(swap, { colors = { 'rgba8Unorm' } })
            local material = {}
            for _, binding in swap.layout.material.bindings do
              material[binding.binding] = if binding.kind == 'Sampler' then device:sampler() else 'color'
            end

            local plan = device:plan({
              timed = true,
              name = 'scene',
              viewport = { width = 16, height = 16 },
              targets = {
                { name = 'color', format = 'rgba8Unorm' },
                { name = 'depth', format = 'depth32Float' },
                { name = 'debug', format = 'rgba8Unorm', scale = 0.5 },
                { name = 'output', format = 'rgba8Unorm', imported = true },
              },
              buffers = { { name = 'pixels', size = 256 * 16, imported = true } },
              passes = {
                {
                  name = 'opaque',
                  kind = 'draw',
                  tags = { 'opaque' },
                  pass = tint,
                  colors = { { target = 'color', clear = { 0, 0, 0, 1 } } },
                  depth = { target = 'depth', clear = 1 },
                },
                { name = 'debug', kind = 'draw', tags = { 'debug' }, colors = { 'debug' } },
                {
                  name = 'overlay',
                  kind = 'draw',
                  tags = { 'overlay' },
                  pass = tint,
                  depthTest = 'depth',
                  colors = { { target = 'color', load = true } },
                },
                {
                  name = 'present',
                  kind = 'fullscreen',
                  pipeline = present,
                  material = material,
                  reads = { 'color' },
                  colors = { 'output' },
                },
                { name = 'readBack', kind = 'copy', from = 'output', to = 'pixels' },
              },
            })
            assert(table.concat(plan.order, ' ') == 'opaque overlay present readBack', table.concat(plan.order, ' '))
            assert(plan.allocations == 2 and plan.viewport.width == 16 and plan.name == 'scene')
            assert(tostring(plan) == 'GpuPlan(scene, 4 of 5 passes, 16×16)', tostring(plan))
            assert(string.find(plan:dump(), 'culled\n    debug', 1, true), plan:dump())
            assert(string.find(plan:dump(), 'opaque\n    from:   exec:', 1, true), plan:dump())

            local output = device:texture({ width = 16, height = 16, format = 'rgba8Unorm', usage = 'target' })
            local pixels = device:buffer(256 * 16, {})
            local function texel(x, y)
              return buffer.readu32(pixels:read(y * 256 + x * 4, 4), 0)
            end
            plan:run({ output = output, pixels = pixels })
            assert(texel(2, 8) == 0xff009900, string.format('%08x', texel(2, 8)))
            assert(texel(14, 8) == 0xff000099, string.format('%08x', texel(14, 8)))

            overlay.visible = false
            plan:run({ output = output, pixels = pixels })
            assert(texel(14, 8) == 0xff990000, string.format('%08x', texel(14, 8)))

            local timings = plan:timings()
            if device.timestamps then
              assert(timings and #timings == 4 and timings[1].pass == 'opaque' and timings[1].ms >= 0)
              assert(timings[4].pass == 'readBack' and timings[4].ms == nil, 'a copy is not timed')
            else
              assert(timings == nil)
            end

            local small = plan:resized(8, 8)
            assert(small.viewport.width == 8 and plan.viewport.width == 16)

            -- A collection of its own: the red rectangle alone, red swapped to blue.
            local scene = device:drawSets()
            scene:add(red)
            device:commit()
            assert(scene:has(red) and not scene:has(green) and scene.count == 1, tostring(scene))
            assert(tostring(scene) == 'GpuDrawSets(1 set)' and device.sets:has(red))
            overlay.visible = true
            plan:run({ output = output, pixels = pixels }, scene)
            assert(texel(2, 8) == 0xff990000, string.format('%08x', texel(2, 8)))

            -- The copy left out, the pixels keep what they held; put back, one texel of them.
            pixels:write(0, buffer.create(256 * 16))
            plan:setEnabled('readBack', false)
            plan:run({ output = output, pixels = pixels })
            assert(texel(2, 8) == 0 and not plan:enabled('readBack'))
            plan:setEnabled({ 'readBack' }, true)
            plan:setRegion('readBack', { from = { column = 14, row = 8 }, size = { width = 1, height = 1 } })
            plan:run({ output = output, pixels = pixels })
            assert(texel(0, 0) == 0xff000099, string.format('%08x', texel(0, 0)))

            -- A run with nothing new to draw makes nothing new.
            local made = device.made.bindGroups
            plan:run({ output = output, pixels = pixels })
            plan:run({ output = output, pixels = pixels })
            assert(device.made.bindGroups == made, `{device.made.bindGroups} bind groups, not {made}`)
";

/// A plan described in Luau over levels, layers, and samples: a mip chain drawn level by level
/// inside one target, a corner of its last level copied into a buffer, and a multisampled target
/// resolved into the host's.
#[cfg(feature = "gpu")]
#[test]
fn a_script_plans_levels_and_samples() {
    let Some(runtime) = gpu_runtime("a_script_plans_levels_and_samples") else {
        return;
    };
    runtime.exec(LEVELS_PLAN).unwrap_or_else(|error| panic!("{error}"));
}

/// What `a_script_plans_levels_and_samples` runs.
#[cfg(feature = "gpu")]
const LEVELS_PLAN: &str = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local function covering(input)
              local index = input.builtin.vertexIndex
              local corner = shader.vec2(
                shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2))),
                shader.float(shader.bitAnd(index, shader.uint(2)))
              )
              return { position = shader.vec4(corner * 2 - 1, 0, 1) }
            end
            local flat = shader.program({
              material = { color = shader.vec4 },
              vertex = covering,
              fragment = function(input) return input.material.color end,
            })
            local halve = shader.program({
              material = { above = shader.texture2d },
              vertex = covering,
              fragment = function(input)
                local at = shader.vec2u(input.builtin.position.xy * 2)
                return shader.load(input.material.above, at, 0) * 0.5
              end,
            })
            local fill = device:pipeline(flat, { colors = { 'rgba8Unorm' } })
            local fillSamples = device:pipeline(flat, { colors = { 'rgba8Unorm' }, multisampled = true })
            local down = device:pipeline(halve, { colors = { 'rgba8Unorm' } })
            local function color(values: { number })
              local bytes = buffer.create(16)
              for index, value in values do
                buffer.writef32(bytes, (index - 1) * 4, value)
              end
              local block = device:buffer(16, 'uniform')
              block:write(0, bytes)
              return { [0] = block }
            end
            local above = {}
            for _, binding in halve.layout.material.bindings do
              above[binding.binding] = if binding.kind == 'Sampler' then device:sampler() else 'chain'
            end

            local plan = device:plan({
              name = 'levels',
              viewport = { width = 8, height = 8 },
              targets = {
                { name = 'chain', format = 'rgba8Unorm', width = 16, height = 16, mips = 3 },
                { name = 'samples', format = 'rgba8Unorm', samples = 4 },
                { name = 'screen', format = 'rgba8Unorm', imported = true },
              },
              buffers = { { name = 'pixels', size = 256 * 4, imported = true } },
              passes = {
                { name = 'fill', kind = 'fullscreen', pipeline = fill, material = color({ 1, 0, 0, 1 }), colors = { 'chain' } },
                {
                  name = 'down1',
                  kind = 'fullscreen',
                  pipeline = down,
                  material = above,
                  reads = { { target = 'chain', level = 0 } },
                  colors = { { target = 'chain', level = 1 } },
                },
                {
                  name = 'down2',
                  kind = 'fullscreen',
                  pipeline = down,
                  material = above,
                  reads = { { target = 'chain', level = 1 } },
                  colors = { { target = 'chain', level = 2 } },
                },
                {
                  name = 'corner',
                  kind = 'copy',
                  from = { target = 'chain', level = 2, column = 1, row = 1 },
                  to = { buffer = 'pixels', offset = 256 },
                  size = { width = 2, height = 2 },
                },
                {
                  name = 'smooth',
                  kind = 'fullscreen',
                  pipeline = fillSamples,
                  material = color({ 0, 1, 0, 1 }),
                  colors = { { target = 'samples', store = false, resolve = 'screen' } },
                },
              },
            })
            local dump = plan:dump()
            assert(string.find(dump, 'reads:  chain[level 1]\n    writes: chain[level 2]', 1, true), dump)
            assert(string.find(dump, 'writes: samples -> screen', 1, true), dump)
            assert(string.find(dump, '16x16, 3 levels', 1, true), dump)

            local screen = device:texture({ width = 8, height = 8, format = 'rgba8Unorm', usage = 'target' })
            local pixels = device:buffer(256 * 4, {})
            plan:run({ screen = screen, pixels = pixels })
            local corner = pixels:read(256, 8)
            local red = buffer.readu8(corner, 0)
            assert(red >= 63 and red <= 65, `a quarter of 255, not {red}`)
            assert(buffer.readu32(pixels:read(0, 4), 0) == 0, 'the first row is untouched')
            assert(buffer.readu32(screen:read(), 0) == 0xff00ff00, string.format('%08x', buffer.readu32(screen:read(), 0)))
";

/// A plan keeps a frame in a buffer sized by its viewport, for the script to read from the plan.
#[cfg(feature = "gpu")]
#[test]
fn a_script_reads_what_a_plan_kept() {
    let Some(runtime) = gpu_runtime("a_script_reads_what_a_plan_kept") else {
        return;
    };
    runtime
        .exec(
            r"
            local device = jess.gpu.device()
            local plan = device:plan({
              viewport = { width = 4, height = 2 },
              targets = { { name = 'color', format = 'rgba8Unorm' } },
              buffers = { { name = 'pixels', image = 'rgba8Unorm', kept = true } },
              passes = {
                { name = 'clear', kind = 'draw', colors = { { target = 'color', clear = { 0, 1, 0, 1 } } } },
                { name = 'readBack', kind = 'copy', from = 'color', to = 'pixels' },
              },
            })
            assert(plan:bytes('pixels') == 512, tostring(plan:bytes('pixels')))
            local extent = plan:extent('color')
            assert(extent.width == 4 and extent.height == 2)
            plan:run()
            assert(buffer.readu32(plan:read('pixels'), 256) == 0xff00ff00)
            assert(buffer.len(plan:readLater('pixels'):wait()) == 512)
            assert(plan:resized(8, 8):bytes('pixels') == 256 * 8)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A plan described in Luau whose compute passes write a transient buffer, which a fullscreen pass
/// reads and a copy keeps.
#[cfg(feature = "gpu")]
#[test]
fn a_script_plans_compute_for_later_passes() {
    let Some(runtime) = gpu_runtime("a_script_plans_compute_for_later_passes") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local output = device:texture({ width = 16, height = 16, format = 'rgba8Unorm', usage = 'target' })
            local brighten = shader.compute({
              workgroupSize = 4,
              pass = { colors = shader.storage(shader.vec4, 'readWrite') },
              compute = function(input)
                local index = input.builtin.globalInvocationId.x
                shader.write(input.pass.colors, index, input.pass.colors[index] + 0.2)
              end,
            })
            local paint = shader.program({
              material = { colors = shader.storage(shader.vec4) },
              vertex = function(input)
                local index = input.builtin.vertexIndex
                local corner = shader.vec2(
                  shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2))),
                  shader.float(shader.bitAnd(index, shader.uint(2)))
                )
                return { position = shader.vec4(corner * 2 - 1, 0, 1) }
              end,
              fragment = function(input) return input.material.colors[shader.uint(0)] end,
            })
            local computing = device:pipeline(brighten)
            local painting = device:pipeline(paint, { colors = { 'rgba8Unorm' } })
            local storage = brighten.layout.pass.bindings[1].binding
            local read = paint.layout.material.bindings[1].binding
            local computed = device:plan({
              viewport = { width = 16, height = 16 },
              targets = { { name = 'output', format = 'rgba8Unorm', imported = true } },
              buffers = { { name = 'colors', size = 64 }, { name = 'kept', size = 64, imported = true } },
              passes = {
                {
                  name = 'fill',
                  kind = 'compute',
                  pipeline = computing,
                  pass = { [storage] = 'colors' },
                  storage = { { buffer = 'colors', clear = true } },
                },
                {
                  name = 'again',
                  kind = 'compute',
                  pipeline = computing,
                  pass = { [storage] = 'colors' },
                  storage = { { buffer = 'colors', load = true } },
                  workgroups = { 1 },
                },
                {
                  name = 'paint',
                  kind = 'fullscreen',
                  pipeline = painting,
                  material = { [read] = 'colors' },
                  reads = { 'colors' },
                  colors = { 'output' },
                },
                { name = 'keep', kind = 'copy', from = 'colors', to = 'kept' },
              },
            })
            local kept = device:buffer(64, {})
            for _ = 1, 2 do
              computed:run({ output = output, kept = kept })
              local first = buffer.readf32(kept:read(0, 4), 0)
              assert(math.abs(first - 0.4) < 1e-6, first)
              assert(buffer.readu32(output:read(), 0) == 0x66666666)
            end

        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// What `device:plan` and `plan:run` refuse, each naming the mistake: (script, what the error
/// says).
#[cfg(feature = "gpu")]
const PLAN_MISTAKES: [(&str, &str); 24] = [
    (
        "device:plan({ viewport = viewport, targets = { { name = 't', format = 'rgba8Unorm', imported = true, \
         kept = true } } })",
        "GpuDevice:plan: target 1 is imported and kept: the run gives it, or the plan keeps it",
    ),
    (
        "plan:read('output')",
        "GpuPlan:read: output is imported, not kept: only the plan's kept resources are read from it",
    ),
    ("plan:setEnabled('p', 1)", "GpuPlan:setEnabled: enabled is a boolean, not 1"),
    (
        "plan:setEnabled('nowhere', false)",
        "GpuPlan:setEnabled: the plan has no pass called nowhere",
    ),
    (
        "plan:setRegion('p', { from = { column = 1, offset = 4 } })",
        "GpuPlan:setRegion: its from starts at an offset or at a column and row, not both",
    ),
    (
        "plan:setRegion('p', {})",
        "GpuPlan:setRegion: pass p isn't a copy, so it has no region",
    ),
    (
        "device:plan({ viewport = viewport, targets = { { name = 't', format = 'rgba8Unorm', samples = 3 } } })",
        "GpuDevice:plan: target \"t\" needs 1 or 4 samples a pixel, not 3",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'fullscreen', \
         pipeline = filling, colors = { { target = 'output', level = 1 } } } } })",
        "GpuDevice:plan: pass \"p\" uses level 1 of layer 0 of \"output\", which it doesn't have",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'q', kind = 'copy', \
         from = { target = 'output', offset = 4 }, to = 'output' } } })",
        "GpuDevice:plan: pass q's from is a target, which starts at a column and row, not an offset",
    ),
    ("device:plan(1)", "GpuDevice:plan takes a table, not number"),
    (
        "device:plan({ viewport = viewport, pass = {} })",
        "unknown GpuDevice:plan option 'pass'",
    ),
    (
        "device:plan({ viewport = viewport, passes = { { name = 'p', kind = 'mesh' } } })",
        "GpuDevice:plan: pass 1's kind is one of draw, fullscreen, compute, copy, not \"mesh\"",
    ),
    (
        "device:plan({ viewport = viewport, passes = { { name = 'p', kind = 'copy', colors = {} } } })",
        "unknown GpuDevice:plan copy pass option 'colors'",
    ),
    (
        "device:plan({ viewport = viewport, passes = { { name = 'p', kind = 'draw', colors = { 'nowhere' } } } })",
        "GpuDevice:plan: pass p uses nowhere, which the plan has no target or buffer called",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'compute', \
         pipeline = computing, storage = { 'output' } } } })",
        "GpuDevice:plan: pass \"p\" writes render target \"output\" through a storage attachment, which only a \
         buffer allows",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'fullscreen', \
         pipeline = filling, colors = { { target = 'output', clear = { 0, 0, 0, 1 }, load = true } } } } })",
        "GpuDevice:plan: pass p's write clears output and loads it: expected one or the other",
    ),
    (
        "device:plan({ viewport = viewport, buffers = { { name = 'b', size = 16 } }, passes = { { name = 'p', \
         kind = 'compute', pipeline = computing, storage = { { buffer = 'b', clear = 1 } } } } })",
        "a buffer's clear is true, to zero",
    ),
    (
        "device:plan({ viewport = viewport, targets = { { name = 't', format = 'rgba8Unorm', scale = 1, width = 2, \
         height = 2 } } })",
        "GpuDevice:plan: target 1 has a scale and a width and height: expected one or the other",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'compute', \
         pipeline = filling } } })",
        "GpuDevice:plan: pass p's pipeline draws, and the pass computes",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'draw', \
         pass = {}, colors = { 'output' } } } })",
        "GpuDevice:plan: pass p makes its pass group from bindings, and names no pipeline to lay them out for",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'fullscreen', \
         pipeline = tinted, material = { [0] = 'output' }, colors = { 'output' } } } })",
        "GpuDevice:plan: pass p's material group: binding 0 is the uniform block: expected a resource, not a name",
    ),
    (
        "device:plan({ viewport = viewport, targets = targets, passes = { { name = 'p', kind = 'fullscreen', \
         pipeline = filling, colors = { 'output' } }, { name = 'q', kind = 'copy', from = 'output', to = 'output' \
         } } })",
        "GpuDevice:plan: pass \"q\" both reads and writes \"output\"",
    ),
    (
        "plan:run({ output = 1 })",
        "GpuPlan:run: output is a GpuTexture or a GpuBuffer, not number",
    ),
    (
        "plan:run()",
        "GpuPlan:run: pass p is invalid: the run gives nothing for output",
    ),
];

#[cfg(feature = "gpu")]
#[test]
fn plan_errors_name_the_mistake() {
    let Some(runtime) = gpu_runtime("plan_errors_name_the_mistake") else {
        return;
    };
    let prelude = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local function fullscreen(material)
              return shader.program({
                material = material,
                vertex = function(input) return { position = shader.vec4(0, 0, 0, 1) } end,
                fragment = function(input) return shader.vec4(1) end,
              })
            end
            local filling = device:pipeline(fullscreen(nil), { colors = { 'rgba8Unorm' } })
            local tinted = device:pipeline(fullscreen({ tint = shader.vec4 }), { colors = { 'rgba8Unorm' } })
            local computing = device:pipeline(shader.compute({ workgroupSize = 1, compute = function() end }))
            local viewport = { width = 4, height = 4 }
            local targets = { { name = 'output', format = 'rgba8Unorm', imported = true } }
            local plan = device:plan({
              viewport = viewport,
              targets = targets,
              passes = { { name = 'p', kind = 'fullscreen', pipeline = filling, colors = { 'output' } } },
            })
        ";
    for (script, expected) in PLAN_MISTAKES {
        let error = runtime.exec(&format!("{prelude}\n{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// What `a_script_shows_a_plan_in_a_window` runs: everything up to showing its plan in a second
/// window, which is refused.
#[cfg(feature = "window")]
const WINDOW: &str = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()
            local window = jess.gpu.window(device, {
              title = 'jess window test',
              width = 64,
              height = 48,
            })
            assert(window.open and window.width > 0 and window.scale > 0, tostring(window))
            assert(string.find(tostring(window), 'GpuWindow(jess window test, ', 1, true) == 1, tostring(window))
            -- It opened as a window, on one of the displays the window system lists.
            assert(window:fullscreen() == 'windowed')
            local monitors = jess.gpu.monitors()
            assert(#monitors >= 1, 'a desktop has a display')
            for _, monitor in monitors do
              assert(monitor.width > 0 and monitor.height > 0 and monitor.scale > 0)
              assert(type(monitor.primary) == 'boolean' and type(monitor.x) == 'number')
              assert(monitor.refreshRate == nil or monitor.refreshRate > 0)
            end
            -- The pointer is shown until the window is asked otherwise, and says how it is held.
            assert(window:cursor() == 'normal')
            assert(window:cursor('hidden') == 'hidden' and window:cursor() == 'hidden')
            assert(window:cursor('normal') == 'normal' and window:cursor() == 'normal')

            local green = shader.program({
              vertex = function(input)
                local index = input.builtin.vertexIndex
                local corner = shader.vec2(
                  shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2))),
                  shader.float(shader.bitAnd(index, shader.uint(2)))
                )
                return { position = shader.vec4(corner * 2 - 1, 0, 1) }
              end,
              fragment = function() return shader.vec4(0, 1, 0, 1) end,
            })
            local pipeline = device:pipeline(green, { colors = { window.format } })
            local plan = device:plan({
              viewport = { width = window.width, height = window.height },
              targets = { { name = 'screen', format = window.format, imported = true } },
              buffers = { { name = 'pixels', image = window.format, kept = true } },
              passes = {
                { name = 'fill', kind = 'fullscreen', pipeline = pipeline, colors = { 'screen' } },
                { name = 'grab', kind = 'copy', from = 'screen', to = 'pixels' },
              },
            })
            window:show(plan, 'screen')
            for _ = 1, 10 do
              jess.gpu.pump()
            end
            -- The script's plan is the plan the window draws, at the window's size.
            local extent = plan:extent('screen')
            assert(extent.width == window.width and extent.height == window.height)
            local row = plan:bytes('pixels') // window.height
            local middle = row * (window.height // 2) + 4 * (window.width // 2)
            local texel = buffer.readu32(plan:read('pixels'), middle)
            assert(texel == 0xff00ff00, string.format('%08x', texel))
            -- A scene nothing changes draws nothing more; a commit that changes something draws it.
            local frames = window.frames
            assert(frames >= 1, tostring(frames))
            for _ = 1, 5 do
              jess.gpu.pump()
            end
            assert(window.frames == frames, `{window.frames} frames, not {frames}`)
            device:buffer(4, {}):write(0, 'abcd')
            jess.gpu.pump()
            assert(window.frames == frames + 1, `{window.frames} frames, not {frames + 1}`)

            -- What happened is the script's to read, once.
            assert(typeof(window:events()) == 'table')
            local input = jess.input.runtime({ windows = true })
            assert(typeof(input:tick()) == 'table')
            assert(window.number > 0 and window.number ~= jess.gpu.window(device, { title = 'two', width = 8, height = 8 }).number)
            -- An input method may compose for it while it asks for text.
            window:textInput(true, { x = 4, y = 4, width = 64, height = 16 })
            window:textInput(false)
            -- Asked for a size, it says what it got, and the plan goes with it.
            window:resize(96, 72)
            local resized = nil
            for _ = 1, 50 do
              jess.gpu.pump()
              for _, event in window:events() do
                if event.kind == 'resized' then resized = event end
              end
              if resized then break end
            end
            assert(resized and resized.width == window.width and resized.height == window.height)
            extent = plan:extent('screen')
            assert(extent.width == window.width and extent.height == window.height)
            -- Left unread, its news is the host's to announce.
            window:resize(window.width + 16, window.height + 16)
            for _ = 1, 10 do
              jess.gpu.pump()
            end

            local closing = jess.gpu.window(device, { title = 'closing', width = 32, height = 32 })
            closing:close()
            jess.gpu.pump()
            assert(not closing.open and closing.format == nil)

            -- A plan takes the size of the one window that shows it: showing it in another fails.
            jess.gpu.window(device, { title = 'other', width = 32, height = 32 }):show(plan, 'screen')
";

/// A window shows a plan every frame `jess.gpu.pump` draws, here copying what it drew into a
/// buffer to read, and closes. It opens a real window, so it runs only where `JESS_WINDOW_TESTS`
/// is set, on a desktop: winit allows one event loop a process, so this is the suite's only
/// window.
#[cfg(feature = "window")]
#[test]
fn a_script_shows_a_plan_in_a_window() {
    if std::env::var_os("JESS_WINDOW_TESTS").is_none() {
        eprintln!("SKIPPED a_script_shows_a_plan_in_a_window: set JESS_WINDOW_TESTS on a desktop to open one");
        return;
    }
    if crate::integration::gpu::gpu("a_script_shows_a_plan_in_a_window").is_none() {
        return;
    }
    let capabilities = ["gpu.device".to_owned(), "gpu.window".to_owned(), "input.actions".to_owned()];
    let runtime = jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &capabilities).unwrap();
    let refusal = runtime.exec(WINDOW).unwrap_err().to_string();
    assert!(refusal.contains("shown in another window"), "{refusal}");
    let refusal = runtime
        .exec("jess.gpu.window(jess.gpu.device(), { title = 'jess cursor test' }):cursor('grabbed')")
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("GpuWindow:cursor: the mode is 'normal', 'hidden', or 'captured', not \"grabbed\""),
        "{refusal}"
    );
    jess::window::pump();
    let news = jess::window::news();
    assert!(!news.is_empty(), "the windows had news no one read");
    assert!(jess::window::news().is_empty(), "news is announced once until it is read");
    drop(runtime);
    kept_windows_outlive_their_code(&capabilities);
    a_shown_scene_that_does_not_change_runs_no_luau();
}

/// What `a_shown_scene_that_does_not_change_runs_no_luau` launches: an application that shows a
/// plan in a window and handles input and the window's news, as a viewer does.
#[cfg(feature = "window")]
const STILL: [(&str, &str); 3] = [
    (
        "jess.toml",
        r#"manifest_version = 1

[package]
id = "org.example.still"
version = "1.0.0"
jess_api = "1"
include = ["src"]

[managed.handlers]
module = "src/handlers.jsl"

[targets.still]
kind = "application"
entry = "src/main.jsl"
capabilities = ["gpu.device", "gpu.window"]
"#,
    ),
    (
        "src/handlers.jsl",
        r"--!strict
return {
  on = {
    host = { input = function() end },
    event = { ['jess.window'] = function() end },
  },
}
",
    ),
    (
        "src/main.jsl",
        r"--!strict
local shader = jess.shader
local device = jess.gpu.device()
local window = jess.gpu.window(device, { title = 'still', width = 48, height = 32 })
local format = assert(window.format)
local fill = shader.program {
  vertex = function(input)
    local index = input.builtin.vertexIndex
    local x = shader.float(shader.bitAnd(shader.shiftLeft(index, shader.uint(1)), shader.uint(2)))
    local y = shader.float(shader.bitAnd(index, shader.uint(2)))
    return { position = shader.vec4(shader.vec2(x, y) * 2 - 1, 0, 1) }
  end,
  fragment = function() return shader.vec4(0, 0, 1, 1) end,
}
local plan = device:plan {
  viewport = { width = window.width, height = window.height },
  targets = { { name = 'screen', format = format, imported = true } },
  passes = {
    { name = 'fill', kind = 'fullscreen', pipeline = device:pipeline(fill, { colors = { format } }), colors = { 'screen' } },
  },
}
window:show(plan, 'screen')
",
    ),
];

/// An application showing a scene that doesn't change: frame after frame, its host runs no Luau,
/// and its window presents nothing new, nor when the display paces its frames. Part of
/// `a_script_shows_a_plan_in_a_window`, on the thread its windows are on.
#[cfg(feature = "window")]
fn a_shown_scene_that_does_not_change_runs_no_luau() {
    use jess::lua::package::{self, Launched, TargetRequest};

    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("still");
    for (path, text) in STILL {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let request = TargetRequest {
        package: root.display().to_string(),
        target: Some("still".to_owned()),
        grant: Some(vec!["gpu.device".to_owned(), "gpu.window".to_owned()]),
        ..TargetRequest::default()
    };
    let Launched::Application(mut application) =
        package::launch(&jess::lua::Options::default(), &request).unwrap_or_else(|error| panic!("{error}"))
    else {
        panic!("still is an application");
    };
    application.start().unwrap();
    let frame = |application: &mut jess::lua::application::Application| -> usize {
        let report = application
            .step(std::time::Duration::from_millis(16), &mut |line| panic!("{line}"))
            .unwrap();
        let input = report.input.map_or(0, |phase| phase.ran);
        let phases: usize = report.tick.phases.iter().map(|phase| phase.ran).sum();
        input + phases + report.tick.events.delivered
    };
    // Its first frames show the plan, and the window manager may say a few things about it.
    for _ in 0..10 {
        frame(&mut application);
    }
    jess::window::wait_presented(std::time::Duration::from_secs(1));
    let window = jess::window::windows()
        .into_iter()
        .find(|window| window.title() == "still")
        .expect("the application's window is open");
    let presented = window.frames();
    assert!(presented >= 1, "the scene was drawn");
    let entered: usize = (0..30).map(|_| frame(&mut application)).sum();
    jess::window::wait_presented(std::time::Duration::from_secs(1));
    assert_eq!(entered, 0, "no handler ran in 30 frames of a scene that doesn't change");
    assert_eq!(window.frames(), presented, "nothing new was presented");
    drop(window);
    application.stop().unwrap();

    // Run as the command line runs it, paced by its display by default: the window, which waits
    // on its display, draws the scene and counts that frame as one its display paced, and the
    // run's frames make it draw nothing more.
    let Launched::Application(application) =
        package::launch(&jess::lua::Options::default(), &request).unwrap_or_else(|error| panic!("{error}"))
    else {
        panic!("still is an application");
    };
    assert_eq!(application.pacing().chosen(), jess::lua::application::Pace::Display);
    let window = jess::window::windows()
        .into_iter()
        .find(|window| window.title() == "still")
        .expect("the application's window is open");
    let status = application
        .run(Some(60), &std::sync::atomic::AtomicBool::new(false), |line| panic!("{line}"))
        .unwrap();
    assert_eq!(status, 0, "the run ran out of frames");
    assert!(window.frames() >= 1, "the scene was drawn");
    assert!(
        jess::window::pacer().is_some_and(|pacer| pacer.frames() == window.frames() && pacer.waits()),
        "its one window, which waits on its display, is the one that paces"
    );
    assert!(
        window.frames() < 10,
        "60 frames of a still scene drew {} times",
        window.frames()
    );
}

/// A window kept by a key outlives the code that opened it, and the next code takes it back, on
/// its own device: part of `a_script_shows_a_plan_in_a_window`, on the thread its windows are on.
#[cfg(feature = "window")]
fn kept_windows_outlive_their_code(capabilities: &[String]) {
    let generation = || jess::lua::runtime_with_capabilities(jess::lua::Options::default(), capabilities).unwrap();
    generation()
        .exec(
            "local window = jess.gpu.window(jess.gpu.device(), { key = 'kept', title = 'one', width = 64, height = 48 })
             assert(window.key == 'kept' and window.open)",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    jess::window::pump();
    assert_eq!(jess::window::kept(), ["kept"], "every handle dropped with its runtime");
    let reclaimed: Result<(), l3i::Error> = jess::window::reclaim(|| {
        generation().exec(
            "local window = jess.gpu.window(jess.gpu.device(), { key = 'kept', title = 'two' })
             assert(window.open and window.title == 'two' and window.format ~= nil, tostring(window))",
        )
    });
    reclaimed.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(jess::window::kept(), ["kept"]);
    assert!(jess::window::reclaim(|| Err::<(), _>("the load failed")).is_err());
    assert_eq!(jess::window::kept(), ["kept"], "a failed load closes nothing");
    jess::window::reclaim(|| Ok::<(), ()>(())).unwrap();
    jess::window::pump();
    assert!(jess::window::kept().is_empty(), "a load that didn't open it closed it");
}

/// A compute program compacts what it keeps through an atomic counter: every invocation that
/// keeps its index takes its own slot from `atomicAdd`.
#[cfg(feature = "gpu")]
#[test]
fn a_script_compacts_through_atomics() {
    let Some(runtime) = gpu_runtime("a_script_compacts_through_atomics") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local compact = shader.compute({
              workgroupSize = 64,
              pass = {
                counts = shader.storage(shader.uint, 'atomic'),
                kept = shader.storage(shader.uint, 'readWrite'),
              },
              compute = function(input)
                local index = input.builtin.globalInvocationId.x
                shader.atomicAdd(input.pass.counts, 0, shader.uint(1))
                shader.atomicMax(input.pass.counts, 1, index)
                shader.when(shader.equal(index % shader.uint(2), shader.uint(0)), function()
                  local slot = shader.atomicAdd(input.pass.counts, 2, shader.uint(1))
                  shader.write(input.pass.kept, slot, index)
                end)
              end,
            })
            local device = jess.gpu.device()
            local pipeline = device:pipeline(compact)
            local counts = device:buffer(16, 'storage')
            local kept = device:buffer(128 * 4, 'storage')
            local bindings = {}
            for _, binding in compact.layout.pass.bindings do
              bindings[binding.binding] = if binding.name == 'counts' then counts else kept
            end
            device:dispatch({ pipeline = pipeline, pass = pipeline:bind('pass', bindings), workgroups = 4 })
            local total, largest, keptCount = string.unpack('<I4I4I4', buffer.tostring(counts:read(0, 12)))
            assert(total == 256 and largest == 255 and keptCount == 128, `{total} {largest} {keptCount}`)
            local sum = 0
            local bytes = kept:read()
            for slot = 0, 127 do
              local index = buffer.readu32(bytes, slot * 4)
              assert(index % 2 == 0, index)
              sum += index
            end
            assert(sum == 127 * 128, sum)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A workgroup sums what each of its invocations holds through memory they share: a tree of halvings,
/// a barrier before each, and every invocation reaching every barrier.
#[cfg(feature = "gpu")]
#[test]
fn a_script_sums_a_workgroup_through_shared_memory() {
    let Some(runtime) = gpu_runtime("a_script_sums_a_workgroup_through_shared_memory") else {
        return;
    };
    runtime
        .exec(
            r"
            local shader = require('@jess/shader')
            local sum = shader.compute({
              workgroupSize = 64,
              pass = { totals = shader.storage(shader.float, 'readWrite') },
              compute = function(input)
                local index = input.builtin.localInvocationIndex
                local held = shader.shared(shader.float, 64)
                assert(#held == 64)
                shader.write(held, index, shader.float(index + input.builtin.workgroupId.x * shader.uint(64)))
                local apart = 32
                while apart >= 1 do
                  shader.barrier()
                  shader.when(shader.less(index, shader.uint(apart)), function()
                    shader.write(held, index, held[index] + held[index + shader.uint(apart)])
                  end)
                  apart //= 2
                end
                shader.when(shader.equal(index, shader.uint(0)), function()
                  shader.write(input.pass.totals, input.builtin.workgroupId.x, held[0])
                end)
              end,
            })
            local device = jess.gpu.device()
            local pipeline = device:pipeline(sum)
            local totals = device:buffer(8, 'storage')
            device:dispatch({ pipeline = pipeline, pass = pipeline:bind('pass', { [0] = totals }), workgroups = 2 })
            local first, second = string.unpack('<ff', buffer.tostring(totals:read(0, 8)))
            assert(first == 63 * 64 / 2 and second == 64 * 64 + 63 * 64 / 2, `{first} {second}`)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    for (call, expected) in [
        (
            "shader.shared(shader.mat4, 4)",
            "a workgroup shares Mat4fs: expected numbers or vectors of them",
        ),
        (
            "shader.shared(shader.float, 0)",
            "shader.shared takes a whole number of elements from 1 to 65536, not 0",
        ),
        (
            "shader.shared(shader.vec4, 4097)",
            "a workgroup shares 65552 bytes: expected 1 to 65536 in all",
        ),
    ] {
        let script = format!(
            "local shader = require('@jess/shader')
             shader.compute({{ workgroupSize = 64, compute = function() {call} end }})"
        );
        let error = runtime.exec(&script).unwrap_err().to_string();
        assert!(error.contains(expected), "{call}: {error}");
    }
}

/// What `a_script_culls_on_the_gpu` runs.
#[cfg(feature = "gpu")]
const GPU_CULLING: &str = r"
            local shader = require('@jess/shader')
            local device = jess.gpu.device()

            -- Eight instances across the target; the cull keeps the four on the right half.
            local cull = shader.compute({
              workgroupSize = 64,
              pass = {
                everything = shader.storage(shader.vec4),
                kept = shader.storage(shader.vec4, 'readWrite'),
                arguments = shader.storage(shader.uint, 'atomic'),
              },
              compute = function(input)
                local index = input.builtin.globalInvocationId.x
                local pass = input.pass
                shader.when(shader.less(index, shader.arrayLength(pass.everything)), function()
                  local offset = pass.everything[index]
                  shader.when(shader.greater(offset.x, 0), function()
                    local slot = shader.atomicAdd(pass.arguments, 1, shader.uint(1))
                    shader.write(pass.kept, slot, offset)
                  end)
                end)
              end,
            })
            local square = shader.program({
              attributes = { corner = shader.vec2 },
              instance = { offset = shader.vec4 },
              vertex = function(input)
                local at = input.attributes.corner * shader.vec2(0.05, 0.9) + input.instance.offset.xy
                return { position = shader.vec4(at, 0, 1) }
              end,
              fragment = function() return shader.vec4(1, 1, 1, 1) end,
            })
            local culling = device:pipeline(cull)
            local drawing = device:pipeline(square, { colors = { 'rgba8Unorm' } })

            local function filled(size, usage, values, format)
              local bytes = buffer.create(size)
              for index, value in values do
                if format == 'u32' then
                  buffer.writeu32(bytes, (index - 1) * 4, value)
                else
                  buffer.writef32(bytes, (index - 1) * 4, value)
                end
              end
              local made = device:buffer(size, usage)
              made:write(0, bytes)
              return made
            end
            local positions = {}
            for index = 0, 7 do
              for _, value in { -0.875 + index * 0.25, 0, 0, 1 } do
                table.insert(positions, value)
              end
            end
            local everything = filled(128, 'storage', positions)
            local kept = filled(128, { 'storage', 'vertex' }, {})
            local arguments = filled(16, { 'storage', 'indirect' }, {}, 'u32')
            local template = filled(16, {}, { 6, 0, 0, 0 }, 'u32')
            local corners = filled(48, 'vertex', { -1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1 })

            device:drawSet({
              pipeline = drawing,
              vertices = corners,
              instances = kept,
              indirect = arguments,
              tags = { 'squares' },
            })
            local storage = {}
            for _, binding in cull.layout.pass.bindings do
              storage[binding.binding] = binding.name
            end
            local plan = device:plan({
              viewport = { width = 64, height = 8 },
              targets = { { name = 'screen', format = 'rgba8Unorm', imported = true } },
              buffers = {
                { name = 'template', size = 16, imported = true },
                { name = 'arguments', size = 16, imported = true },
                { name = 'everything', size = 128, imported = true },
                { name = 'kept', size = 128, imported = true },
              },
              passes = {
                { name = 'reset', kind = 'copy', from = 'template', to = 'arguments' },
                {
                  name = 'cull',
                  kind = 'compute',
                  pipeline = culling,
                  pass = storage,
                  reads = { 'everything' },
                  storage = { 'kept', { buffer = 'arguments', load = true } },
                },
                {
                  name = 'draw',
                  kind = 'draw',
                  tags = { 'squares' },
                  reads = { 'kept', 'arguments' },
                  colors = { { target = 'screen', clear = { 0, 0, 0, 1 } } },
                },
              },
            })
            assert(table.concat(plan.order, ' ') == 'reset cull draw', table.concat(plan.order, ' '))

            local screen = device:texture({ width = 64, height = 8, format = 'rgba8Unorm', usage = 'target' })
            local imports = { screen = screen, template = template, arguments = arguments, everything = everything, kept = kept }
            for _ = 1, 2 do
              plan:run(imports)
              local counts = arguments:read()
              assert(buffer.readu32(counts, 0) == 6 and buffer.readu32(counts, 4) == 4, buffer.readu32(counts, 4))
              local pixels = screen:read()
              local function lit(column) return buffer.readu8(pixels, (4 * 64 + column) * 4) == 255 end
              -- Instance 1 at -0.625 and instance 6 at 0.625: culled, and drawn.
              assert(not lit(12), 'a culled instance is not drawn')
              assert(lit(52), 'a kept instance is drawn')
            end
";

/// A compute pass culls instances on the GPU, compacting the ones it keeps through an atomic
/// count in the arguments a draw set draws indirectly from: no count goes back to Luau.
#[cfg(feature = "gpu")]
#[test]
fn a_script_culls_on_the_gpu() {
    let Some(runtime) = gpu_runtime("a_script_culls_on_the_gpu") else {
        return;
    };
    runtime.exec(GPU_CULLING).unwrap_or_else(|error| panic!("{error}"));
}

/// A headless input runtime asked for its windows' input polls them at every tick, which takes
/// nothing before a window has seen any; a live one has its host's already.
#[cfg(feature = "window")]
#[test]
fn a_headless_input_runtime_takes_its_windows_input_when_asked() {
    let capabilities = ["input.actions".to_owned()];
    let runtime = jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &capabilities).unwrap();
    runtime
        .exec(
            r"
            local input = jess.input.runtime({ windows = true })
            assert(#input:tick() == 0)
            assert(#jess.input.runtime({ windows = false }):tick() == 0)
        ",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let error = runtime.exec("jess.input.runtime({ windows = 1 })").unwrap_err().to_string();
    assert!(
        error.contains("jess.input.runtime: windows is a boolean, not number"),
        "{error}"
    );
    let error = runtime.exec("jess.input.runtime({ window = true })").unwrap_err().to_string();
    assert!(error.contains("'window'"), "{error}");
}

/// A plan of one compute pass and no viewport: each invocation adds one to its own word of a kept
/// buffer of 256, in workgroups of 4.
#[cfg(feature = "gpu")]
const COUNTING_PLAN: &str = r"
    local shader = require('@jess/shader')
    local device = jess.gpu.device()
    local count = device:pipeline(shader.compute({
      workgroupSize = { 4 },
      pass = { counts = shader.storage(shader.uint, 'readWrite') },
      compute = function(input)
        local index = input.builtin.globalInvocationId.x
        shader.write(input.pass.counts, index, input.pass.counts[index] + shader.uint(1))
      end,
    }))
    local plan = device:plan({
      name = 'counting',
      buffers = { { name = 'counts', size = 1024, kept = true } },
      passes = {
        {
          name = 'count',
          kind = 'compute',
          pipeline = count,
          pass = { [0] = 'counts' },
          storage = { { buffer = 'counts', load = true } },
          workgroups = 1,
        },
      },
    })
    local function word(index)
      return buffer.readu32(plan:read('counts'), index * 4)
    end
";

/// A plan with no viewport computes, changes how many workgroups a pass runs at the next commit,
/// and makes nothing after its first run.
#[cfg(feature = "gpu")]
#[test]
fn a_plan_without_a_viewport_changes_its_workgroups() {
    let Some(runtime) = gpu_runtime("a_plan_without_a_viewport_changes_its_workgroups") else {
        return;
    };
    runtime
        .exec(&format!(
            "{COUNTING_PLAN}{}",
            r"
            assert(plan.viewport == nil)
            assert(tostring(plan) == 'GpuPlan(counting, 1 of 1 passes)', tostring(plan))
            assert(#plan:dump() > 0)
            plan:run()
            assert(word(0) == 1 and word(3) == 1 and word(4) == 0)

            local made = device.made
            plan:setWorkgroups('count', 3)
            device:commit()
            plan:run()
            assert(word(0) == 2 and word(11) == 1 and word(12) == 0)
            plan:setWorkgroups('count', { 2, 1, 1 })
            device:commit()
            plan:run()
            assert(word(0) == 3 and word(7) == 2 and word(8) == 1)
            local now = device.made
            assert(now.buffers == made.buffers and now.bindGroups == made.bindGroups and now.pipelines == made.pipelines)
            "
        ))
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A plan with no viewport copies what its compute pass wrote.
#[cfg(feature = "gpu")]
#[test]
fn a_plan_without_a_viewport_copies() {
    let Some(runtime) = gpu_runtime("a_plan_without_a_viewport_copies") else {
        return;
    };
    runtime
        .exec(&format!(
            "{COUNTING_PLAN}{}",
            r"
            local copying = device:plan({
              buffers = { { name = 'counts', size = 64, kept = true }, { name = 'copied', size = 32, kept = true } },
              passes = {
                {
                  name = 'count',
                  kind = 'compute',
                  pipeline = count,
                  pass = { [0] = 'counts' },
                  storage = { { buffer = 'counts', load = true } },
                  workgroups = 3,
                },
                { name = 'copy', kind = 'copy', from = { buffer = 'counts', offset = 32 }, to = 'copied', size = 32 },
              },
            })
            assert(copying.viewport == nil)
            copying:run()
            copying:run()
            local copied = copying:read('copied')
            for index = 0, 7 do
              assert(buffer.readu32(copied, index * 4) == (if index < 4 then 2 else 0))
            end
            "
        ))
        .unwrap_or_else(|error| panic!("{error}"));
}

/// What a plan with no viewport, and `setWorkgroups`, refuse.
#[cfg(feature = "gpu")]
#[test]
fn a_plan_without_a_viewport_refuses_what_needs_one() {
    let Some(runtime) = gpu_runtime("a_plan_without_a_viewport_refuses_what_needs_one") else {
        return;
    };
    for (script, expected) in [
        (
            "plan:setWorkgroups('count', 0)",
            "pass count is invalid: a dispatch of 0×1×1 workgroups is invalid",
        ),
        (
            "plan:setWorkgroups('count', device.limits.workgroups + 1)",
            "pass count is invalid: a dispatch of ",
        ),
        (
            "plan:setWorkgroups('count', 1.5)",
            "GpuPlan:setWorkgroups: workgroups is a whole number",
        ),
        ("plan:setWorkgroups('other', 1)", "the plan has no pass called other"),
        (
            "plan:setWorkgroups(1, 1)",
            "GpuPlan:setWorkgroups takes a compute pass's name, not 1",
        ),
        (
            "plan:resized(8, 8)",
            "the plan has no viewport, so nothing in it is sized by one",
        ),
        (
            "device:plan({ targets = { { name = 'color', format = 'rgba8Unorm' } }, passes = {} })",
            "color is sized by the viewport, and the plan has none",
        ),
        (
            "device:plan({ buffers = { { name = 'pixels', image = 'rgba8Unorm' } }, passes = {} })",
            "pixels is sized by the viewport, and the plan has none",
        ),
    ] {
        let error = runtime.exec(&format!("{COUNTING_PLAN}{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }
}

/// A pipeline that writes each word of `source` plus one to `target`, as far as `source` goes, and
/// how many words it found there to the last word of `target`; and a buffer of 4096 words, each
/// holding its own index.
#[cfg(feature = "gpu")]
const BINDING_RANGES: &str = r"
    local shader = require('@jess/shader')
    local device = jess.gpu.device()
    local function copying(access)
      return device:pipeline(shader.compute({
        workgroupSize = { 1 },
        pass = {
          source = shader.storage(shader.uint, access),
          target = shader.storage(shader.uint, 'readWrite'),
        },
        compute = function(input)
          local index = input.builtin.globalInvocationId.x
          local source, target = input.pass.source, input.pass.target
          shader.when(shader.less(index, shader.arrayLength(source)), function()
            shader.write(target, index, source[index] + shader.uint(1))
          end)
          shader.write(target, shader.arrayLength(target) - shader.uint(1), shader.arrayLength(source))
        end,
      }))
    end
    local adding = copying('read')
    local inPlace = copying('readWrite')
    local alignment = device.limits.storageOffsetAlignment
    local words = buffer.create(16384)
    for index = 0, 4095 do
      buffer.writeu32(words, index * 4, index)
    end
    local source = device:buffer(16384, 'storage')
    local target = device:buffer(16384, 'storage')
    source:write(0, words)
    device:commit()
    local function word(of, index)
      return buffer.readu32(of:read(index * 4, 4), 0)
    end
";

/// A pass reads one range of a buffer and writes another's, at the first, a middle, and the last
/// aligned offset, seeing only the ranges.
#[cfg(feature = "gpu")]
#[test]
fn a_dispatch_binds_ranges_of_buffers() {
    let Some(runtime) = gpu_runtime("a_dispatch_binds_ranges_of_buffers") else {
        return;
    };
    runtime
        .exec(&format!(
            "{BINDING_RANGES}{}",
            r"
            local last = 16384 - alignment
            for _, offset in { 0, alignment * 3, last } do
              for _, into in { 0, alignment * 5, last } do
                target:write(0, buffer.create(16384))
                device:commit()
                local group = adding:bind('pass', {
                  [0] = { buffer = source, offset = offset, size = 12 },
                  [1] = { buffer = target, offset = into, size = 20 },
                })
                device:dispatch({ pipeline = adding, pass = group, workgroups = 16 })
                for index = 0, 2 do
                  assert(word(target, into // 4 + index) == offset // 4 + index + 1)
                end
                assert(word(target, into // 4 + 3) == 0)
                assert(word(target, into // 4 + 4) == 3, 'arrayLength is the range it is bound to')
              end
            end

            -- Without a size, a range goes to the end of the buffer.
            local rest = adding:bind('pass', { [0] = { buffer = source, offset = last }, [1] = target })
            device:dispatch({ pipeline = adding, pass = rest, workgroups = 1 })
            assert(word(target, 4095) == alignment // 4)
            "
        ))
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A range is refused by the number that is wrong with it.
#[cfg(feature = "gpu")]
#[test]
fn a_range_is_refused_by_what_is_wrong_with_it() {
    let Some(runtime) = gpu_runtime("a_range_is_refused_by_what_is_wrong_with_it") else {
        return;
    };
    for (range, expected) in [
        ("{ buffer = source, offset = 4 }", "storageOffsetAlignment, not at 4"),
        (
            "{ buffer = source, size = 6 }",
            "a range of whole 4-byte elements, not of 6 bytes",
        ),
        (
            "{ buffer = source, size = 16388 }",
            "a range inside the buffer's 16384 bytes, not bytes 0 to 16388",
        ),
        ("{ buffer = source, offset = 16384 }", "not bytes 16384 to 16384"),
        ("{ buffer = source, size = 0 }", "not bytes 0 to 0"),
        ("{ buffer = source, offset = 1.5 }", "a range's offset is a whole number"),
        ("{ buffer = 'source' }", "buffer is a GpuBuffer, not"),
        ("{ buffer = source, stride = 4 }", "stride"),
        (
            "{ buffer = device:buffer(64, {}) }",
            "a storage buffer, not a copies only buffer",
        ),
    ] {
        let script = format!("{BINDING_RANGES}adding:bind('pass', {{ [0] = {range}, [1] = target }})");
        let error = runtime.exec(&script).unwrap_err().to_string();
        assert!(error.contains(expected), "{range}: {error}");
    }
}

/// One dispatch reads a buffer or writes it. Written ranges may share one buffer if they're apart,
/// and read ones may overlap.
#[cfg(feature = "gpu")]
#[test]
fn ranges_of_one_buffer_are_read_or_written_apart() {
    let Some(runtime) = gpu_runtime("ranges_of_one_buffer_are_read_or_written_apart") else {
        return;
    };
    runtime
        .exec(&format!(
            "{BINDING_RANGES}{}",
            r"
            -- Two written ranges apart, in one arena.
            local group = inPlace:bind('pass', {
              [0] = { buffer = source, offset = 0, size = 16 },
              [1] = { buffer = source, offset = alignment * 2, size = 32 },
            })
            device:dispatch({ pipeline = inPlace, pass = group, workgroups = 4 })
            assert(word(source, alignment // 2) == 1 and word(source, alignment // 2 + 3) == 4)

            -- Two reads of one buffer, overlapping.
            local both = device:pipeline(shader.compute({
              workgroupSize = { 1 },
              pass = {
                first = shader.storage(shader.uint),
                second = shader.storage(shader.uint),
                total = shader.storage(shader.uint, 'readWrite'),
              },
              compute = function(input)
                local pass = input.pass
                shader.write(pass.total, shader.uint(0), pass.first[shader.uint(1)] + pass.second[shader.uint(1)])
              end,
            }))
            source:write(0, words)
            device:commit()
            local reading = both:bind('pass', {
              [0] = { buffer = source, size = 1024 },
              [1] = { buffer = source, size = 512 },
              [2] = target,
            })
            device:dispatch({ pipeline = both, pass = reading, workgroups = 1 })
            assert(word(target, 0) == 2)
            "
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    for (pipeline, second, expected) in [
        (
            "adding",
            "offset = alignment * 2",
            "storage buffer \"source\" reads the buffer storage buffer \"target\" writes",
        ),
        (
            "inPlace",
            "offset = 0",
            "write one buffer and overlap: bytes 0 to 16 and 0 to 32",
        ),
    ] {
        let script = format!(
            "{BINDING_RANGES}local group = {pipeline}:bind('pass', {{
               [0] = {{ buffer = source, size = 16 }}, [1] = {{ buffer = source, {second}, size = 32 }} }})
             device:dispatch({{ pipeline = {pipeline}, pass = group, workgroups = 1 }})"
        );
        let error = runtime.exec(&script).unwrap_err().to_string();
        assert!(error.contains(expected), "{pipeline}: {error}");
    }
}

/// A plan binds ranges of its own buffers and of a script's, and orders passes by whole buffers.
#[cfg(feature = "gpu")]
#[test]
fn a_plan_binds_ranges_of_buffers() {
    let Some(runtime) = gpu_runtime("a_plan_binds_ranges_of_buffers") else {
        return;
    };
    runtime
        .exec(&format!(
            "{BINDING_RANGES}{}",
            r"
            local function step(name, from, to)
              return {
                name = name,
                kind = 'compute',
                pipeline = inPlace,
                pass = {
                  [0] = { buffer = 'arena', offset = from, size = 16 },
                  [1] = { buffer = 'arena', offset = to, size = 32 },
                },
                storage = { { buffer = 'arena', load = true } },
                workgroups = 4,
              }
            end
            local plan = device:plan({
              name = 'arena',
              buffers = { { name = 'arena', size = 16384, imported = true } },
              passes = { step('one', 0, alignment), step('two', alignment, alignment * 2) },
            })
            plan:run({ arena = source })
            assert(plan.order[1] == 'one' and plan.order[2] == 'two')
            assert(word(source, alignment // 2) == 2 and word(source, alignment // 2 + 3) == 5)

            local mixed = device:plan({
              name = 'mixed',
              buffers = { { name = 'kept', size = 1024, kept = true } },
              passes = {
                {
                  name = 'read',
                  kind = 'compute',
                  pipeline = adding,
                  pass = {
                    [0] = { buffer = source, offset = 1024, size = 16 },
                    [1] = { buffer = 'kept', offset = alignment, size = 32 },
                  },
                  storage = { { buffer = 'kept', load = true } },
                  workgroups = 4,
                },
              },
            })
            mixed:run()
            assert(buffer.readu32(mixed:read('kept'), alignment) == 257)
            "
        ))
        .unwrap_or_else(|error| panic!("{error}"));
    let script = format!(
        "{BINDING_RANGES}device:plan({{ buffers = {{ {{ name = 'kept', size = 1024, kept = true }} }}, passes = {{ {{
           name = 'read', kind = 'compute', pipeline = adding, storage = {{ 'kept' }},
           pass = {{ [0] = source, [1] = {{ buffer = 'kept', offset = 4 }} }} }} }} }})"
    );
    let error = runtime.exec(&script).unwrap_err().to_string();
    assert!(
        error.contains("pass read is invalid") && error.contains("not at 4"),
        "{error}"
    );
}

/// A file of `chunks` loading chunks and 12 bytes more, each word holding its own index, in a
/// directory of its own; a runtime that may read it; and locals that name it and the sizes.
#[cfg(feature = "gpu")]
fn loading(test: &str, chunks: u64, capabilities: &[&str]) -> Option<(l3i::Runtime, tempfile::TempDir, String)> {
    crate::integration::gpu::gpu(test)?;
    let directory = tempfile::tempdir().unwrap();
    let words = u32::try_from(jess::gpu::LOAD_CHUNK * chunks / 4 + 3).unwrap();
    let bytes: Vec<u8> = (0..words).flat_map(u32::to_le_bytes).collect();
    std::fs::write(directory.path().join("weights"), bytes).unwrap();
    let granted: Vec<String> = capabilities.iter().map(|name| (*name).to_owned()).collect();
    let runtime = jess::lua::runtime_with_capabilities(jess::lua::Options::default(), &granted).unwrap();
    let path = directory.path().join("weights").display().to_string();
    let locals = format!(
        "local path, chunk, staging = {path:?}, {}, {} ",
        jess::gpu::LOAD_CHUNK,
        jess::gpu::LOAD_STAGING
    );
    Some((runtime, directory, locals))
}

/// A file's bytes land in a buffer, read back at the start, across a chunk's end, and at the end,
/// through staging no larger than the device says it holds.
#[cfg(feature = "gpu")]
#[test]
fn a_file_loads_into_a_buffer() {
    let Some((runtime, _directory, locals)) = loading("a_file_loads_into_a_buffer", 5, &["gpu.device", "filesystem.read"])
    else {
        return;
    };
    runtime
        .exec(
            &(locals
                + r"
            local device = jess.gpu.device()
            local size = chunk * 5 + 12
            local target = device:buffer(size + 8, 'storage')
            local before = device.memory.buffers
            local load = target:writeFile(4, path)
            assert(load.size == size)
            local most = 0
            while not load:poll() do
              most = math.max(most, device.memory.buffers - before)
            end
            assert(most <= chunk * staging, tostring(most))
            assert(load.loaded == size and tostring(load) == `GpuLoad({size} of {size} bytes)`, tostring(load))
            local function word(index)
              return buffer.readu32(target:read(4 + index * 4, 4), 0)
            end
            for _, index in { 0, chunk // 4 - 1, chunk // 4, chunk // 2, chunk + 3, size // 4 - 1 } do
              assert(word(index) == index, tostring(index))
            end
            assert(buffer.readu32(target:read(0, 4), 0) == 0 and buffer.readu32(target:read(size + 4, 4), 0) == 0)

            -- Part of the file, and a load that is asked for after another.
            local first = target:writeFile(0, path, chunk - 8, 16)
            local second = target:writeFile(8, path, 4, 4)
            second:wait()
            first:wait()
            assert(word(-1) == chunk // 4 - 2 and word(0) == chunk // 4 - 1 and word(1) == 1 and word(2) == chunk // 4 + 1)
            assert(target:writeFile(0, path, 0, 0):wait() == nil)
            "),
        )
        .unwrap_or_else(|error| panic!("{error}"));
}

/// A load is refused before it starts by what is wrong with it, and without `filesystem.read`.
#[cfg(feature = "gpu")]
#[test]
fn a_load_is_refused_by_what_is_wrong_with_it() {
    let Some((runtime, _directory, locals)) = loading(
        "a_load_is_refused_by_what_is_wrong_with_it",
        0,
        &["gpu.device", "filesystem.read"],
    ) else {
        return;
    };
    let target = "local target = jess.gpu.device():buffer(64, 'storage') ";
    let setup = locals + target;
    for (script, expected) in [
        (
            "target:writeFile(0, path, 0, 16)",
            "16 bytes at 0 run past the end of a file of 12 bytes",
        ),
        (
            "target:writeFile(0, path, 8, 8)",
            "8 bytes at 8 run past the end of a file of 12 bytes",
        ),
        ("target:writeFile(2, path)", "12 bytes at 2 are invalid in a buffer of 64"),
        (
            "target:writeFile(0, path, 0, 6)",
            "6 bytes at 0 are invalid in a buffer of 64",
        ),
        ("target:writeFile(60, path)", "12 bytes at 60 are invalid in a buffer of 64"),
        ("target:writeFile(0, path .. 'none')", "weightsnone: "),
        ("target:writeFile(0, '.')", "GpuBuffer:writeFile: .: "),
        ("target:writeFile(0, 5)", "the path is a string, not 5"),
        (
            "target:writeFile(0, path, -4)",
            "the file offset is a whole number of bytes, not -4",
        ),
    ] {
        let error = runtime.exec(&format!("{setup}{script}")).unwrap_err().to_string();
        assert!(error.contains(expected), "{script}: {error}");
    }

    let (denied, _directory, locals) = loading("a_load_is_refused_by_what_is_wrong_with_it", 0, &["gpu.device"]).unwrap();
    let load = denied
        .exec(&format!("{locals}{target}target:writeFile(0, path)"))
        .unwrap_err()
        .to_string();
    let read = denied
        .exec(&format!("{locals}require('@dream/fs').readFile(path)"))
        .unwrap_err()
        .to_string();
    for (message, function) in [(&load, "GpuBuffer:writeFile"), (&read, "dream.fs.readFile")] {
        assert!(message.contains(function) && message.contains("filesystem.read"), "{message}");
    }
    let after = |message: &str, name: &str| message.split(name).nth(1).unwrap().lines().next().unwrap().to_owned();
    assert_eq!(after(&load, "GpuBuffer:writeFile"), after(&read, "dream.fs.readFile"));
}
