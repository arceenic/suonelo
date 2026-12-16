use super::{crc8, parse_seektable_entries, read_flac_metadata, skip_id3v2};
use decibri_decode::{AudioSpec, FlacWriter};
use std::io::{Read, Seek, SeekFrom, Write};

fn reference_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn synchsafe_u32(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7f) as u8,
        ((val >> 14) & 0x7f) as u8,
        ((val >> 7) & 0x7f) as u8,
        (val & 0x7f) as u8,
    ]
}

#[test]
fn const_crc8_lut_matches_bitwise_reference_for_all_bytes_and_sequences() {
    for byte in 0..=u8::MAX {
        assert_eq!(crc8(&[byte]), reference_crc8(&[byte]));
        assert_eq!(
            crc8(&[0xff, 0xf8, byte, 0x00, 0x7a]),
            reference_crc8(&[0xff, 0xf8, byte, 0x00, 0x7a])
        );
    }
    let long: Vec<u8> = (0..1024).map(|i| ((i * 37) & 0xff) as u8).collect();
    assert_eq!(crc8(&long), reference_crc8(&long));
}

#[test]
fn id3v24_footer_flag_skips_tag_plus_ten_byte_footer_to_flac_magic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("id3v24-footer.flac");
    let flac = FlacWriter::new(AudioSpec::new(48_000, 2), 16)
        .to_bytes(&[0.1_f32; 960])
        .expect("encode flac");

    let tag_payload_len = 23_u32;
    let mut blob = Vec::new();
    blob.extend_from_slice(b"ID3");
    blob.push(4); // ID3v2.4
    blob.push(0);
    blob.push(0x10); // footer present
    blob.extend_from_slice(&synchsafe_u32(tag_payload_len));
    blob.resize(10 + tag_payload_len as usize, 0xaa);
    // 10-byte footer
    blob.extend_from_slice(b"3DI");
    blob.push(4);
    blob.push(0);
    blob.push(0x10);
    blob.extend_from_slice(&synchsafe_u32(tag_payload_len));
    let expected_audio = blob.len() as u64;
    blob.extend_from_slice(&flac);
    std::fs::write(&path, &blob).expect("write test file");

    let mut file = std::fs::File::open(&path).expect("open file");
    let skipped = skip_id3v2(&mut file).expect("skip id3v2.4");
    assert_eq!(skipped, expected_audio);
    let mut magic = [0_u8; 4];
    file.read_exact(&mut magic).expect("read magic");
    assert_eq!(&magic, b"fLaC");

    file.seek(SeekFrom::Start(0)).expect("rewind");
    let meta = read_flac_metadata(&mut file, blob.len() as u64).expect("read flac metadata");
    assert_eq!(meta.info.spec.sample_rate, 48_000);
}

#[test]
fn unsorted_duplicate_placeholder_and_zero_sample_seektable_entries_normalize() {
    let mut raw = Vec::new();
    let mut push = |sample: u64, off: u64, frames: u16| {
        raw.extend_from_slice(&sample.to_be_bytes());
        raw.extend_from_slice(&off.to_be_bytes());
        raw.extend_from_slice(&frames.to_be_bytes());
    };
    push(4096, 2000, 4096);
    push(u64::MAX, 0, 0); // standard placeholder
    push(0, 0, 0); // zero-sample blank entry
    push(1024, 500, 1024);
    push(4096, 2000, 4096); // duplicate sample
    push(0, 0, 1024);

    let mut entries = Vec::new();
    parse_seektable_entries(&raw, &mut entries);
    assert_eq!(entries, vec![(0, 0), (1024, 500), (4096, 2000)]);

    // Empty SEEKTABLE block (length 0) inside a FLAC metadata stream parses cleanly.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("empty-seektable.flac");
    let flac = FlacWriter::new(AudioSpec::new(44_100, 2), 16)
        .to_bytes(&[0.25_f32; 882])
        .expect("encode flac");
    let mut edited = Vec::new();
    edited.extend_from_slice(&flac[..4]);
    let mut streaminfo_hdr = [flac[4] & 0x7f, flac[5], flac[6], flac[7]]; // clear is_last
    edited.extend_from_slice(&streaminfo_hdr);
    edited.extend_from_slice(&flac[8..42]);
    // Insert empty last SEEKTABLE block (kind=3, is_last=1, len=0)
    edited.extend_from_slice(&[0x83, 0, 0, 0]);
    edited.extend_from_slice(&flac[42..]);
    let mut f = std::fs::File::create(&path).expect("create");
    f.write_all(&edited).expect("write");
    drop(f);

    let mut rf = std::fs::File::open(&path).expect("open");
    let meta =
        read_flac_metadata(&mut rf, edited.len() as u64).expect("metadata with empty seektable");
    assert!(meta.seektable.is_empty());
    let _ = &mut streaminfo_hdr;
}
