const CRC8_TABLE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

const CRC16_TABLE: [[u16; 256]; 8] = {
    let mut t = [[0u16; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        t[0][i] = crc;
        i += 1;
    }
    let mut slice = 1;
    while slice < 8 {
        let mut b = 0;
        while b < 256 {
            let prev = t[slice - 1][b];
            t[slice][b] = (prev << 8) ^ t[0][(prev >> 8) as usize];
            b += 1;
        }
        slice += 1;
    }
    t
};

pub(super) fn crc8(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0u8, |crc, &b| CRC8_TABLE[(crc ^ b) as usize])
}

pub(super) fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for c in chunks {
        let hi = ((crc >> 8) as u8 ^ c[0]) as usize;
        let lo = ((crc & 0xFF) as u8 ^ c[1]) as usize;
        crc = CRC16_TABLE[7][hi]
            ^ CRC16_TABLE[6][lo]
            ^ CRC16_TABLE[5][c[2] as usize]
            ^ CRC16_TABLE[4][c[3] as usize]
            ^ CRC16_TABLE[3][c[4] as usize]
            ^ CRC16_TABLE[2][c[5] as usize]
            ^ CRC16_TABLE[1][c[6] as usize]
            ^ CRC16_TABLE[0][c[7] as usize];
    }
    for &b in rem {
        crc = (crc << 8) ^ CRC16_TABLE[0][((crc >> 8) as u8 ^ b) as usize];
    }
    crc
}
