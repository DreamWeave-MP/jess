//! The functions of bits and packed values, run in a compute pass and held to what the CPU gives.

use super::gpu;

use jess::gpu::{Binding, BufferUsage, Gpu};
use jess::shader::{
    Access, Builtin, Element, Frequency, Function, Place, PlaceRoot, ProgramBuilder, Site, Stage, Step, Swizzle, Type, Value,
};

/// What `map` makes of each word of `words`, a `UInt`, in a compute pass.
fn mapped(gpu: &Gpu, words: &[u32], map: impl FnOnce(&mut Site<'_>, Value) -> Value) -> Vec<u32> {
    let mut builder = ProgramBuilder::compute([64, 1, 1]);
    let mut site = builder.site();
    let from = site
        .storage(Frequency::Pass, "from", Element::Value(Type::UInt), Access::Read)
        .unwrap();
    let to = site
        .storage(Frequency::Pass, "to", Element::Value(Type::UInt), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let invocation = site.builtin(Builtin::GlobalInvocationId);
    let index = site.swizzle(invocation, Swizzle::parse("x").unwrap()).unwrap();
    let at = |storage| Place::new(PlaceRoot::Storage(storage), &[Step::Index(index.expression())]).unwrap();
    let word = site.load(at(from), &[index]).unwrap();
    let result = map(&mut site, word);
    site.write(at(to), result, &[index]).unwrap();
    let program = builder.finish().unwrap_or_else(|errors| panic!("{errors:#?}"));

    // Whole workgroups: an invocation past the end would write over the last element.
    let mut padded = words.to_vec();
    padded.resize(words.len().next_multiple_of(64), 0);
    let bytes: Vec<u8> = padded.iter().flat_map(|word| word.to_le_bytes()).collect();
    let length = bytes.len() as u64;
    let input = gpu.buffer(length, BufferUsage::STORAGE).unwrap();
    gpu.write_buffer(&input, 0, &bytes).unwrap();
    let output = gpu.buffer(length, BufferUsage::STORAGE).unwrap();
    let pipeline = gpu.compute_pipeline(&program).unwrap();
    let bindings = [Binding::Storage(from, &input), Binding::Storage(to, &output)];
    let group = gpu.compute_bind_group(&pipeline, Frequency::Pass, &bindings).unwrap();
    let workgroups = u32::try_from(padded.len() / 64).unwrap();
    gpu.dispatch(&pipeline, [Some(&group), None, None], [workgroups, 1, 1])
        .unwrap();
    let read = gpu.read_buffer(&output, 0, length).unwrap();
    read.chunks(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .take(words.len())
        .collect()
}

/// Component `name` of `vector`.
fn component(site: &mut Site<'_>, vector: Value, name: &str) -> Value {
    site.swizzle(vector, Swizzle::parse(name).unwrap()).unwrap()
}

/// `value`'s bits as a `UInt`.
fn bits(site: &mut Site<'_>, value: Value) -> Value {
    site.call(Function::BitcastUInt, &[value]).unwrap()
}

/// The float a half is, exactly.
fn half(bits: u32) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let fraction = f32::from(u16::try_from(bits & 0x3ff).unwrap());
    match (bits >> 10) & 0x1f {
        0 => sign * fraction * 2f32.powi(-24),
        0x1f if fraction > 0.0 => f32::NAN,
        0x1f => sign * f32::INFINITY,
        exponent => sign * (1.0 + fraction / 1024.0) * 2f32.powi(i32::try_from(exponent).unwrap() - 15),
    }
}

/// Words of every sort: the edges, and a spread of the rest.
fn words() -> Vec<u32> {
    let edges = [
        0,
        1,
        0xff,
        0x80,
        0x7f,
        0x8080_8080,
        0x7f7f_7f7f,
        0x7fff_ffff,
        0x8000_0000,
        u32::MAX,
    ];
    let spread = (0..1000u32).map(|index| index.wrapping_mul(2_654_435_769));
    edges.into_iter().chain(spread).collect()
}

#[test]
fn every_half_unpacks_to_its_float() {
    let Some(gpu) = gpu("every_half_unpacks_to_its_float") else {
        return;
    };
    // Every half, in the low bits beside another in the high ones.
    let packed: Vec<u32> = (0..0x1_0000u32).map(|low| low | ((0xffff - low) << 16)).collect();
    for (name, shift) in [("x", 0), ("y", 16)] {
        let found = mapped(&gpu, &packed, |site, word| {
            let halves = site.call(Function::Unpack2x16Float, &[word]).unwrap();
            let one = component(site, halves, name);
            bits(site, one)
        });
        for (word, found) in packed.iter().zip(found) {
            let expected = half((word >> shift) & 0xffff);
            let found = f32::from_bits(found);
            let same = found.to_bits() == expected.to_bits() || (found.is_nan() && expected.is_nan());
            assert!(same, "{name} of {word:#010x}: {found:e}, not {expected:e}");
        }
    }
}

#[test]
fn packing_halves_undoes_unpacking_them() {
    let Some(gpu) = gpu("packing_halves_undoes_unpacking_them") else {
        return;
    };
    // Every finite half.
    let packed: Vec<u32> = (0..0x1_0000u32)
        .filter(|half| half & 0x7c00 != 0x7c00)
        .map(|half| half | (half << 16))
        .collect();
    let found = mapped(&gpu, &packed, |site, word| {
        let halves = site.call(Function::Unpack2x16Float, &[word]).unwrap();
        site.call(Function::Pack2x16Float, &[halves]).unwrap()
    });
    assert_eq!(found, packed);
}

#[test]
fn packed_bytes_unpack_and_dot_exactly() {
    const OTHER: u32 = 0x80ff_7f03;
    let Some(gpu) = gpu("packed_bytes_unpack_and_dot_exactly") else {
        return;
    };
    let words = words();
    let signed = |word: u32| word.to_le_bytes().map(|byte| i32::from(byte.cast_signed()));
    let unsigned = |word: u32| word.to_le_bytes().map(u32::from);
    for (index, name) in ["x", "y", "z", "w"].into_iter().enumerate() {
        let found = mapped(&gpu, &words, |site, word| {
            let bytes = site.call(Function::Unpack4xI8, &[word]).unwrap();
            let one = component(site, bytes, name);
            bits(site, one)
        });
        let expected: Vec<u32> = words.iter().map(|word| signed(*word)[index].cast_unsigned()).collect();
        assert_eq!(found, expected, "unpack4xI8 {name}");
        let found = mapped(&gpu, &words, |site, word| {
            let bytes = site.call(Function::Unpack4xU8, &[word]).unwrap();
            component(site, bytes, name)
        });
        let expected: Vec<u32> = words.iter().map(|word| unsigned(*word)[index]).collect();
        assert_eq!(found, expected, "unpack4xU8 {name}");
    }
    let found = mapped(&gpu, &words, |site, word| {
        let other = site.uint(OTHER);
        let sum = site.call(Function::Dot4I8Packed, &[word, other]).unwrap();
        bits(site, sum)
    });
    let dot = |word: u32| -> i32 { signed(word).iter().zip(signed(OTHER)).map(|(left, right)| left * right).sum() };
    let expected: Vec<u32> = words.iter().map(|word| dot(*word).cast_unsigned()).collect();
    assert_eq!(found, expected, "dot4I8Packed");
    let found = mapped(&gpu, &words, |site, word| {
        let other = site.uint(OTHER);
        site.call(Function::Dot4U8Packed, &[word, other]).unwrap()
    });
    let dot = |word: u32| -> u32 {
        unsigned(word)
            .iter()
            .zip(unsigned(OTHER))
            .map(|(left, right)| left * right)
            .sum()
    };
    let expected: Vec<u32> = words.iter().map(|word| dot(*word)).collect();
    assert_eq!(found, expected, "dot4U8Packed");
}

#[test]
fn bits_are_extracted_inserted_and_counted() {
    let Some(gpu) = gpu("bits_are_extracted_inserted_and_counted") else {
        return;
    };
    let words = words();
    let mask = |count: u32| u32::MAX.checked_shr(32 - count).unwrap_or(0);
    for (offset, count) in [(0, 0), (0, 4), (4, 6), (12, 8), (31, 1), (0, 32), (30, 2)] {
        let call = |site: &mut Site<'_>, function, first: &[Value]| {
            let mut arguments = first.to_vec();
            arguments.push(site.uint(offset));
            arguments.push(site.uint(count));
            site.call(function, &arguments).unwrap()
        };
        let found = mapped(&gpu, &words, |site, word| call(site, Function::ExtractBits, &[word]));
        let field = |word: u32| (word >> offset) & mask(count);
        let expected: Vec<u32> = words.iter().map(|word| field(*word)).collect();
        assert_eq!(found, expected, "extractBits of a UInt, {count} from {offset}");

        let found = mapped(&gpu, &words, |site, word| {
            let signed = site.call(Function::BitcastInt, &[word]).unwrap();
            let field = call(site, Function::ExtractBits, &[signed]);
            bits(site, field)
        });
        let widened = |field: u32| {
            let sign = count > 0 && field >> (count - 1) == 1;
            if sign { field | !mask(count) } else { field }
        };
        let expected: Vec<u32> = words.iter().map(|word| widened(field(*word))).collect();
        assert_eq!(found, expected, "extractBits of an Int, {count} from {offset}");

        let found = mapped(&gpu, &words, |site, word| {
            let inserted = site.uint(0xdead_beef);
            call(site, Function::InsertBits, &[word, inserted])
        });
        let place = mask(count) << offset;
        let expected: Vec<u32> = words
            .iter()
            .map(|word| (word & !place) | ((0xdead_beef << offset) & place))
            .collect();
        assert_eq!(found, expected, "insertBits, {count} at {offset}");
    }
    let found = mapped(&gpu, &words, |site, word| site.call(Function::CountOneBits, &[word]).unwrap());
    let expected: Vec<u32> = words.iter().map(|word| word.count_ones()).collect();
    assert_eq!(found, expected, "countOneBits");
    let found = mapped(&gpu, &words, |site, word| {
        site.call(Function::FirstLeadingBit, &[word]).unwrap()
    });
    let expected: Vec<u32> = words.iter().map(|word| word.checked_ilog2().unwrap_or(u32::MAX)).collect();
    assert_eq!(found, expected, "firstLeadingBit");
}

#[test]
fn hyperbolic_functions_and_fma_are_close_to_the_cpus() {
    type OnCpu = fn(f32) -> f32;
    let Some(gpu) = gpu("hyperbolic_functions_and_fma_are_close_to_the_cpus") else {
        return;
    };
    let inputs: Vec<f32> = (-40..=40i8).map(|step| f32::from(step) / 8.0).collect();
    let words: Vec<u32> = inputs.iter().map(|input| input.to_bits()).collect();
    let cases: [(Function, OnCpu); 3] = [
        (Function::Sinh, f32::sinh),
        (Function::Cosh, f32::cosh),
        (Function::Tanh, f32::tanh),
    ];
    for (function, expected) in cases {
        let found = mapped(&gpu, &words, |site, word| {
            let value = site.call(Function::BitcastFloat, &[word]).unwrap();
            let value = site.call(function, &[value]).unwrap();
            bits(site, value)
        });
        for (input, found) in inputs.iter().zip(found) {
            let (found, expected) = (f32::from_bits(found), expected(*input));
            // WGSL derives each from exp, whose error is a few parts in a million here.
            let close = (found - expected).abs() <= 1e-5 * expected.abs().max(1.0);
            assert!(close, "{}({input}): {found}, not {expected}", function.name());
        }
    }
    let found = mapped(&gpu, &words, |site, word| {
        let value = site.call(Function::BitcastFloat, &[word]).unwrap();
        let (scale, offset) = (site.float(0.5).unwrap(), site.float(3.0).unwrap());
        let value = site.call(Function::Fma, &[value, scale, offset]).unwrap();
        bits(site, value)
    });
    // Exact in floats, so one rounding and two agree.
    let expected: Vec<u32> = inputs.iter().map(|input| (input * 0.5 + 3.0).to_bits()).collect();
    assert_eq!(found, expected, "fma");
}

#[test]
fn a_device_that_packs_no_halves_refuses_a_program_that_does() {
    if gpu("a_device_that_packs_no_halves_refuses_a_program_that_does").is_none() {
        return;
    }
    let plain = Gpu::headless_plain().unwrap();
    assert!(!plain.info().packed_halves);
    let mut builder = ProgramBuilder::compute([1, 1, 1]);
    let mut site = builder.site();
    let to = site
        .storage(Frequency::Pass, "to", Element::Value(Type::Vec2f), Access::ReadWrite)
        .unwrap();
    site.enter(Stage::Compute).unwrap();
    let word = site.uint(0x3c00);
    let halves = site.call(Function::Unpack2x16Float, &[word]).unwrap();
    let first = site.uint(0);
    let place = Place::new(PlaceRoot::Storage(to), &[Step::Index(first.expression())]).unwrap();
    site.write(place, halves, &[first]).unwrap();
    let error = plain.compute_pipeline(&builder.finish().unwrap()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the program calls unpack2x16float, and this device packs no halves: it reports packedHalves as false"
    );
}

/// Bits past the last are left out, an offset and a count the program computes included.
#[test]
fn extracting_past_the_last_bit_stops_at_it() {
    let Some(gpu) = gpu("extracting_past_the_last_bit_stops_at_it") else {
        return;
    };
    // The low byte is the offset, the next the count.
    let words: Vec<u32> = [(24, 16), (31, 32), (32, 8), (0, 40), (200, 200), (8, 8)]
        .into_iter()
        .map(|(offset, count): (u32, u32)| 0xa5c3_0000 | (count << 8) | offset)
        .collect();
    let found = mapped(&gpu, &words, |site, word| {
        let bytes = site.call(Function::Unpack4xU8, &[word]).unwrap();
        let (offset, count) = (component(site, bytes, "x"), component(site, bytes, "y"));
        site.call(Function::ExtractBits, &[word, offset, count]).unwrap()
    });
    let expected: Vec<u32> = words
        .iter()
        .map(|word| {
            let offset = (word & 0xff).min(32);
            let count = ((word >> 8) & 0xff).min(32 - offset);
            (0..count).fold(0, |field, bit| field | (((word >> (offset + bit)) & 1) << bit))
        })
        .collect();
    assert_eq!(found, expected);
}
