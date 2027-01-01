use super::dto::{PcmAlignment, PcmFormatDto, PcmRepresentation, PlayerTrackIdentity};
use super::output::AudioFrames;
use rtrb::{Consumer, Producer, RingBuffer};
use std::thread::Thread;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TransportToken {
    pub command_id: u64,
    pub generation: u64,
    pub track: PlayerTrackIdentity,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct NegotiatedPcm {
    pub rate: u32,
    pub channels: u16,
    pub valid_bits: u8,
    pub container_bits: u8,
    pub representation: PcmRepresentation,
    pub alignment: PcmAlignment,
}

impl From<&PcmFormatDto> for NegotiatedPcm {
    fn from(format: &PcmFormatDto) -> Self {
        Self {
            rate: format.sample_rate,
            channels: format.channels,
            valid_bits: format.valid_bits,
            container_bits: format.container_bits,
            representation: format.representation,
            alignment: format.alignment,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BlockHeader {
    pub token: TransportToken,
    pub session_id: u64,
    pub source_frame_origin: u64,
    pub source_frames: u32,
    // Slots carry SOURCE PCM into the native owner; conversion happens there.
    // Device period/padding/counts live only in SinkMeasurement, never slot offsets.
    pub source_rate: u32,
    pub output_format: Option<NegotiatedPcm>,
    pub channels: u16,
    pub valid_bits: u8,
    pub representation: PcmRepresentation,
}

/// Both representations are reserved at session creation; publication never grows a buffer.
pub(crate) struct PcmBlock {
    pub header: BlockHeader,
    storage: PcmStorage,
}

enum PcmStorage {
    Integer(Box<[i32]>),
    Processed(Box<[f32]>),
}

pub(super) struct DecoderPipe {
    pub blocks: Producer<PcmBlock>,
    pub returned: Consumer<PcmBlock>,
    pub output_thread: Thread,
}

pub(super) struct OutputPipe {
    pub blocks: Consumer<PcmBlock>,
    pub returned: Producer<PcmBlock>,
    pub decoder_thread: Thread,
}

/// Wait-free SPSC frame-aligned byte ring producer (sole writer, `!Sync`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct ByteRingProducer {
    tx: Producer<u8>,
    stride: usize,
}

/// Wait-free SPSC frame-aligned byte ring consumer (sole reader, `!Sync`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct ByteRingConsumer {
    rx: Consumer<u8>,
    stride: usize,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn byte_ring(frames: usize, stride: usize) -> (ByteRingProducer, ByteRingConsumer) {
    let stride = stride.max(1);
    let capacity = frames.max(1).saturating_mul(stride);
    let (tx, rx) = RingBuffer::new(capacity);
    (
        ByteRingProducer { tx, stride },
        ByteRingConsumer { rx, stride },
    )
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl ByteRingProducer {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn stride(&self) -> usize {
        self.stride
    }

    pub fn write(&mut self, src: &[u8]) -> usize {
        let avail = (self.tx.slots() / self.stride) * self.stride;
        let aligned = (src.len() / self.stride) * self.stride;
        let take = avail.min(aligned);
        if take == 0 {
            return 0;
        }
        let Ok(mut chunk) = self.tx.write_chunk(take) else {
            return 0;
        };
        let (first, second) = chunk.as_mut_slices();
        let split = first.len();
        first.copy_from_slice(&src[..split]);
        second.copy_from_slice(&src[split..take]);
        chunk.commit_all();
        take
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl ByteRingConsumer {
    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        let avail = (self.rx.slots() / self.stride) * self.stride;
        let aligned = (dst.len() / self.stride) * self.stride;
        let want = avail.min(aligned);
        if want == 0 {
            return 0;
        }
        let Ok(chunk) = self.rx.read_chunk(want) else {
            return 0;
        };
        let (first, second) = chunk.as_slices();
        let split = first.len();
        dst[..split].copy_from_slice(first);
        dst[split..want].copy_from_slice(second);
        chunk.commit_all();
        want
    }

    pub fn clear(&mut self) {
        let avail = self.rx.slots();
        if avail > 0
            && let Ok(chunk) = self.rx.read_chunk(avail)
        {
            chunk.commit_all();
        }
    }
}

pub(super) fn create_pipe(
    header: BlockHeader,
    period: usize,
    slots: usize,
    decoder: Thread,
    output: Thread,
) -> (DecoderPipe, OutputPipe) {
    let (blocks, incoming) = RingBuffer::new(slots);
    let (mut returned, available) = RingBuffer::new(slots);
    for _ in 0..slots {
        returned
            .push(PcmBlock::new(period, header.channels, header))
            .expect("rtrb ring buffer has capacity for preallocated slots");
    }
    (
        DecoderPipe {
            blocks,
            returned: available,
            output_thread: output,
        },
        OutputPipe {
            blocks: incoming,
            returned,
            decoder_thread: decoder,
        },
    )
}

impl PcmBlock {
    pub fn new(capacity_frames: usize, channels: u16, header: BlockHeader) -> Self {
        let capacity = capacity_frames * usize::from(channels);
        let storage = match header.representation {
            PcmRepresentation::SignedInteger => {
                PcmStorage::Integer(vec![0; capacity].into_boxed_slice())
            }
            PcmRepresentation::Float => {
                PcmStorage::Processed(vec![0.0; capacity].into_boxed_slice())
            }
        };
        Self { header, storage }
    }

    pub fn copy_from(
        &mut self,
        frames: AudioFrames<'_>,
        header: BlockHeader,
    ) -> Result<(), String> {
        let count = frames.frame_count(usize::from(header.channels)) * usize::from(header.channels);
        self.header = header;
        match (frames, &mut self.storage) {
            (
                AudioFrames::I32 {
                    samples,
                    bits_per_sample,
                },
                PcmStorage::Integer(storage),
            ) => {
                if count > storage.len() {
                    return Err("PCM block capacity exceeded.".into());
                }
                storage[..count].copy_from_slice(&samples[..count]);
                self.header.valid_bits = bits_per_sample;
            }
            (AudioFrames::F32 { samples }, PcmStorage::Processed(storage)) => {
                if count > storage.len() {
                    return Err("PCM block capacity exceeded.".into());
                }
                storage[..count].copy_from_slice(&samples[..count]);
            }
            _ => return Err("PCM slot representation changed without negotiation.".into()),
        }
        Ok(())
    }

    pub fn view(&self, offset: usize) -> AudioFrames<'_> {
        let start = offset * usize::from(self.header.channels);
        let end = self.header.source_frames as usize * usize::from(self.header.channels);
        match &self.storage {
            PcmStorage::Integer(storage) => AudioFrames::I32 {
                samples: &storage[start..end],
                bits_per_sample: self.header.valid_bits,
            },
            PcmStorage::Processed(storage) => AudioFrames::F32 {
                samples: &storage[start..end],
            },
        }
    }
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;
