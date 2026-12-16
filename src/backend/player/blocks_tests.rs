use super::byte_ring;

#[test]
fn spsc_byte_ring_wraparound_full_empty_and_stride_boundaries() {
    let stride = 6; // 24-bit stereo frame
    let (mut tx, mut rx) = byte_ring(4, stride); // capacity = 24 bytes

    // Reading from empty ring returns 0.
    let mut empty = [0xff_u8; 12];
    assert_eq!(rx.read(&mut empty), 0);

    // Partial non-stride-aligned input only commits complete frames.
    let input1 = (0_u8..17).collect::<Vec<_>>();
    assert_eq!(tx.write(&input1), 12); // 2 frames = 12 bytes
    assert_eq!(tx.stride(), stride);

    // Fill remaining 2 frames; excess beyond capacity is not written.
    let input2 = (100_u8..124).collect::<Vec<_>>();
    assert_eq!(tx.write(&input2), 12);
    assert_eq!(tx.write(&[1, 2, 3, 4, 5, 6]), 0); // full

    // Read 3 frames (18 bytes), leaving 1 frame.
    let mut out = [0_u8; 18];
    assert_eq!(rx.read(&mut out), 18);
    assert_eq!(&out[..12], &input1[..12]);
    assert_eq!(&out[12..18], &input2[..6]);

    // Write across wraparound boundary (3 frames = 18 bytes).
    let input3 = (200_u8..218).collect::<Vec<_>>();
    assert_eq!(tx.write(&input3), 18);
    assert_eq!(tx.write(&[9_u8; 6]), 0); // full again (4 frames)

    // Non-aligned destination buffer only receives whole frames.
    let mut odd_out = [0_u8; 29];
    assert_eq!(rx.read(&mut odd_out), 24);
    assert_eq!(&odd_out[..6], &input2[6..12]);
    assert_eq!(&odd_out[6..24], &input3[..18]);
    assert_eq!(rx.read(&mut odd_out), 0);

    // Clear discards buffered frames and leaves ring reusable across wraparound.
    assert_eq!(tx.write(&[7_u8; 12]), 12);
    rx.clear();
    assert_eq!(rx.read(&mut odd_out), 0);
    assert_eq!(tx.write(&[42_u8; 24]), 24);
    assert_eq!(rx.read(&mut odd_out), 24);
    assert!(odd_out[..24].iter().all(|&b| b == 42));
}

#[test]
fn spsc_byte_ring_concurrent_producer_consumer_integrity() {
    const STRIDE: usize = 8; // stereo f32
    const TOTAL_FRAMES: usize = 250_000;
    let (mut tx, mut rx) = byte_ring(64, STRIDE);

    let producer = std::thread::spawn(move || {
        let mut frame = 0_usize;
        let mut buf = [0_u8; 17 * STRIDE];
        while frame < TOTAL_FRAMES {
            let batch = (TOTAL_FRAMES - frame).min(17);
            for i in 0..batch {
                let bytes = ((frame + i) as u64).to_le_bytes();
                buf[i * STRIDE..(i + 1) * STRIDE].copy_from_slice(&bytes);
            }
            let mut offset = 0;
            while offset < batch * STRIDE {
                let wrote = tx.write(&buf[offset..batch * STRIDE]);
                if wrote == 0 {
                    std::thread::yield_now();
                } else {
                    offset += wrote;
                }
            }
            frame += batch;
        }
    });

    let consumer = std::thread::spawn(move || {
        let mut expected = 0_usize;
        let mut buf = [0_u8; 13 * STRIDE];
        while expected < TOTAL_FRAMES {
            let read = rx.read(&mut buf);
            if read == 0 {
                std::thread::yield_now();
                continue;
            }
            assert_eq!(read % STRIDE, 0);
            for chunk in buf[..read].as_chunks::<STRIDE>().0 {
                let value = u64::from_le_bytes(*chunk);
                assert_eq!(value, expected as u64, "corrupted frame at {expected}");
                expected += 1;
            }
        }
    });

    producer.join().expect("producer thread");
    consumer.join().expect("consumer thread");
}
