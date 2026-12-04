//! Changes deferred to a commit: applied together, in order, under the frame lock, and bounded.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::gpu;

use jess::gpu::{BYTES, BufferUsage, CHANGES, GpuError, TextureDesc, TextureShape, TextureUsage};
use jess::render::TextureFormat;

#[test]
fn deferred_changes_apply_together_at_the_commit() {
    let Some(gpu) = gpu("deferred_changes_apply_together_at_the_commit") else {
        return;
    };
    let buffer = Arc::new(gpu.buffer(8, BufferUsage::STORAGE).unwrap());
    gpu.write_buffer_later(&buffer, 0, vec![1, 2, 3, 4]).unwrap();
    gpu.write_buffer_later(&buffer, 4, vec![5, 6, 7, 8]).unwrap();
    assert_eq!(gpu.room().changes, CHANGES - 2);
    assert_eq!(gpu.room().bytes, BYTES - 8);
    assert_eq!(
        gpu.read_buffer(&buffer, 0, 8).unwrap(),
        [0; 8],
        "nothing applied before the commit"
    );

    let commits = gpu.commits();
    assert!(gpu.commit().unwrap());
    assert_eq!(gpu.commits(), commits + 1);
    assert_eq!(gpu.read_buffer(&buffer, 0, 8).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(!gpu.commit().unwrap(), "nothing left to apply");
    assert_eq!(gpu.commits(), commits + 1);

    // In order, and every change applied even when one before it failed: whole, not transactional.
    let order = Arc::new(AtomicU32::new(0));
    for step in 1..=3 {
        let order = Arc::clone(&order);
        gpu.defer(0, move |_| {
            order.store(order.load(Ordering::Relaxed) * 10 + step, Ordering::Relaxed);
            if step == 2 {
                return Err(GpuError::Invalid("the second change failed".to_owned()));
            }
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(gpu.commit().unwrap_err().to_string(), "the second change failed");
    assert_eq!(order.load(Ordering::Relaxed), 123);

    // Checked when it is asked for, not when it is applied.
    assert!(gpu.write_buffer_later(&buffer, 4, vec![0; 8]).is_err());
    assert!(gpu.defer(BYTES + 1, |_| Ok(())).unwrap_err().to_string().contains("no room"));
    for _ in 0..CHANGES {
        gpu.defer(0, |_| Ok(())).unwrap();
    }
    assert_eq!(gpu.room().changes, 0);
    assert!(gpu.defer(0, |_| Ok(())).is_err());
    gpu.commit().unwrap();
    assert_eq!(gpu.room().changes, CHANGES);
}

#[test]
fn a_frame_of_many_writes_lands_whole_and_in_order() {
    let Some(gpu) = gpu("a_frame_of_many_writes_lands_whole_and_in_order") else {
        return;
    };
    // More than one staging buffer's worth of small writes, each word written twice: the later
    // write is the one that lands.
    let words: u32 = 3 << 18;
    let buffer = Arc::new(gpu.buffer(u64::from(words) * 4, BufferUsage::STORAGE).unwrap());
    for word in 0..words {
        gpu.write_buffer_later(&buffer, u64::from(word) * 4, u32::MAX.to_le_bytes().to_vec())
            .unwrap();
        gpu.write_buffer_later(&buffer, u64::from(word) * 4, word.to_le_bytes().to_vec())
            .unwrap();
        if gpu.room().changes < 4 {
            gpu.commit().unwrap();
        }
    }
    // Rows narrower than a staging row, of two layers, with a buffer write between them.
    let layered = TextureDesc {
        shape: TextureShape::D2Array { layers: 2 },
        ..TextureDesc::d2(3, 5, TextureFormat::Rgba8Unorm, TextureUsage::SAMPLED)
    };
    let texture = Arc::new(gpu.texture(&layered).unwrap());
    let texels = |layer: u8| -> Vec<u8> { (0..60).map(|byte| byte + layer * 64).collect() };
    gpu.write_texture_later(&texture, 0, 1, texels(1)).unwrap();
    gpu.write_buffer_later(&buffer, 0, vec![9, 9, 9, 9]).unwrap();
    gpu.write_texture_later(&texture, 0, 0, texels(0)).unwrap();
    gpu.commit().unwrap();

    let read = gpu.read_buffer(&buffer, 0, u64::from(words) * 4).unwrap();
    let expected: Vec<u8> = (0..words).flat_map(u32::to_le_bytes).collect();
    assert_eq!(read[..4], [9, 9, 9, 9]);
    assert!(read[4..] == expected[4..], "every word is its own number");
    assert_eq!(gpu.read_texture(&texture, 0, 0).unwrap(), texels(0));
    assert_eq!(gpu.read_texture(&texture, 0, 1).unwrap(), texels(1));
}
