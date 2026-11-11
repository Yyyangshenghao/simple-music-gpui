//! QQ 云端 QRC 变体三重 DES 解密。
//! 位映射、查表与测试向量移植自 jixunmoe-go/qrc（MIT，Copyright 2023 Jixun Wu）。
//! 来源：https://github.com/jixunmoe-go/qrc/tree/866e996416b0cec7bef648400633f6483c4200d5/internal/des
//! 完整许可见 licenses/qrc-MIT.txt；这里只支持公开接口的云端 QRC，不读取本地加密文件。
use super::parse::MAX_TEXT;
use flate2::read::ZlibDecoder;
use std::io::Read;

/// 云端接口的十六进制密文；解密、解压均有上限。
pub(super) fn decrypt(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > MAX_TEXT * 2 || !raw.len().is_multiple_of(16) {
        return Err("QQ 逐字歌词密文长度无效".into());
    }
    let mut bytes = Vec::with_capacity(raw.len() / 2);
    for pair in raw.as_bytes().as_chunks::<2>().0 {
        let digit = |c: u8| (c as char).to_digit(16).map(|n| n as u8);
        let (Some(high), Some(low)) = (digit(pair[0]), digit(pair[1])) else {
            return Err("QQ 逐字歌词密文编码无效".into());
        };
        bytes.push(high << 4 | low);
    }
    for (key, encrypt) in [
        (b"!@#)(NHL", false),
        (b"123ZXC!@", true),
        (b"!@#)(*$%", false),
    ] {
        transform(&mut bytes, key, encrypt);
    }
    let mut text = String::new();
    ZlibDecoder::new(bytes.as_slice())
        .take((MAX_TEXT * 2 + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|_| "QQ 逐字歌词解密失败".to_string())?;
    if text.len() > MAX_TEXT * 2 {
        return Err("QQ 逐字歌词解压后超过 512 KiB".into());
    }
    Ok(text)
}

fn mask(index: usize) -> u64 {
    1 << (31 - index % 32 + (index / 32) * 32)
}

fn map(value: u64, table: &[u8]) -> u64 {
    let mut result = 0;
    let half = table.len() / 2;
    for (index, source) in table.iter().enumerate() {
        if value & mask(*source as usize) != 0 {
            let target = if index < half {
                index
            } else {
                index - half + 32
            };
            result |= mask(target);
        }
    }
    result
}

fn transform(bytes: &mut [u8], key: &[u8; 8], encrypt: bool) {
    let permutation = map(u64::from_le_bytes(*key), KEY_PERMUTATION_TABLE);
    let mut c = permutation as u32;
    let mut d = (permutation >> 32) as u32;
    let mut keys = [0; 16];
    for (index, shift) in KEY_RND_SHIFTS.iter().enumerate() {
        let rotate = |part: u32| (part << shift) | ((part >> (28 - shift)) & 0xfffffff0);
        c = rotate(c);
        d = rotate(d);
        keys[if encrypt { index } else { 15 - index }] =
            map((d as u64) << 32 | c as u64, KEY_COMPRESSION);
    }
    for block in bytes.as_chunks_mut::<8>().0 {
        let mut state = map(u64::from_le_bytes(*block), IP);
        for key in keys {
            let hi = (state >> 32) as u32;
            let expanded = map((hi as u64) << 32 | hi as u64, KEY_EXPANSION) ^ key;
            let mut substituted = 0u32;
            for (index, shift) in LARGE_STATE_SHIFTS.iter().enumerate() {
                substituted =
                    (substituted << 4) | SBOXES[index][((expanded >> shift) & 63) as usize] as u32;
            }
            let mut permuted = 0u32;
            for (index, source) in P_BOX.iter().enumerate() {
                if substituted as u64 & mask(*source as usize) != 0 {
                    permuted |= mask(index) as u32;
                }
            }
            state = ((permuted ^ state as u32) as u64) << 32 | hi as u64;
        }
        block.copy_from_slice(&map(state.rotate_left(32), IP_INV).to_le_bytes());
    }
}

const KEY_RND_SHIFTS: &[u8] = &[
    0x01, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x01,
];

const LARGE_STATE_SHIFTS: &[u8] = &[0x1a, 0x14, 0x0e, 0x08, 0x3a, 0x34, 0x2e, 0x28];

const SBOXES: [[u8; 64]; 8] = [
    [
        14, 0, 4, 15, 13, 7, 1, 4, 2, 14, 15, 2, 11, 13, 8, 1, 3, 10, 10, 6, 6, 12, 12, 11, 5, 9,
        9, 5, 0, 3, 7, 8, 4, 15, 1, 12, 14, 8, 8, 2, 13, 4, 6, 9, 2, 1, 11, 7, 15, 5, 12, 11, 9, 3,
        7, 14, 3, 10, 10, 0, 5, 6, 0, 13,
    ],
    [
        15, 3, 1, 13, 8, 4, 14, 7, 6, 15, 11, 2, 3, 8, 4, 15, 9, 12, 7, 0, 2, 1, 13, 10, 12, 6, 0,
        9, 5, 11, 10, 5, 0, 13, 14, 8, 7, 10, 11, 1, 10, 3, 4, 15, 13, 4, 1, 2, 5, 11, 8, 6, 12, 7,
        6, 12, 9, 0, 3, 5, 2, 14, 15, 9,
    ],
    [
        10, 13, 0, 7, 9, 0, 14, 9, 6, 3, 3, 4, 15, 6, 5, 10, 1, 2, 13, 8, 12, 5, 7, 14, 11, 12, 4,
        11, 2, 15, 8, 1, 13, 1, 6, 10, 4, 13, 9, 0, 8, 6, 15, 9, 3, 8, 0, 7, 11, 4, 1, 15, 2, 14,
        12, 3, 5, 11, 10, 5, 14, 2, 7, 12,
    ],
    [
        7, 13, 13, 8, 14, 11, 3, 5, 0, 6, 6, 15, 9, 0, 10, 3, 1, 4, 2, 7, 8, 2, 5, 12, 11, 1, 12,
        10, 4, 14, 15, 9, 10, 3, 6, 15, 9, 0, 0, 6, 12, 10, 11, 10, 7, 13, 13, 8, 15, 9, 1, 4, 3,
        5, 14, 11, 5, 12, 2, 7, 8, 2, 4, 14,
    ],
    [
        2, 14, 12, 11, 4, 2, 1, 12, 7, 4, 10, 7, 11, 13, 6, 1, 8, 5, 5, 0, 3, 15, 15, 10, 13, 3, 0,
        9, 14, 8, 9, 6, 4, 11, 2, 8, 1, 12, 11, 7, 10, 1, 13, 14, 7, 2, 8, 13, 15, 6, 9, 15, 12, 0,
        5, 9, 6, 10, 3, 4, 0, 5, 14, 3,
    ],
    [
        12, 10, 1, 15, 10, 4, 15, 2, 9, 7, 2, 12, 6, 9, 8, 5, 0, 6, 13, 1, 3, 13, 4, 14, 14, 0, 7,
        11, 5, 3, 11, 8, 9, 4, 14, 3, 15, 2, 5, 12, 2, 9, 8, 5, 12, 15, 3, 10, 7, 11, 0, 14, 4, 1,
        10, 7, 1, 6, 13, 0, 11, 8, 6, 13,
    ],
    [
        4, 13, 11, 0, 2, 11, 14, 7, 15, 4, 0, 9, 8, 1, 13, 10, 3, 14, 12, 3, 9, 5, 7, 12, 5, 2, 10,
        15, 6, 8, 1, 6, 1, 6, 4, 11, 11, 13, 13, 8, 12, 1, 3, 4, 7, 10, 14, 7, 10, 9, 15, 5, 6, 0,
        8, 15, 0, 14, 5, 2, 9, 3, 2, 12,
    ],
    [
        13, 1, 2, 15, 8, 13, 4, 8, 6, 10, 15, 3, 11, 7, 1, 4, 10, 12, 9, 5, 3, 6, 14, 11, 5, 0, 0,
        14, 12, 9, 7, 2, 7, 2, 11, 1, 4, 14, 1, 7, 9, 4, 12, 10, 14, 8, 2, 13, 0, 15, 6, 12, 10, 9,
        13, 0, 15, 3, 3, 5, 5, 6, 8, 11,
    ],
];

const P_BOX: &[u8] = &[
    0x0f, 0x06, 0x13, 0x14, 0x1c, 0x0b, 0x1b, 0x10, 0x00, 0x0e, 0x16, 0x19, 0x04, 0x11, 0x1e, 0x09,
    0x01, 0x07, 0x17, 0x0d, 0x1f, 0x1a, 0x02, 0x08, 0x12, 0x0c, 0x1d, 0x05, 0x15, 0x0a, 0x03, 0x18,
];

const IP: &[u8] = &[
    0x39, 0x31, 0x29, 0x21, 0x19, 0x11, 0x09, 0x01, 0x3b, 0x33, 0x2b, 0x23, 0x1b, 0x13, 0x0b, 0x03,
    0x3d, 0x35, 0x2d, 0x25, 0x1d, 0x15, 0x0d, 0x05, 0x3f, 0x37, 0x2f, 0x27, 0x1f, 0x17, 0x0f, 0x07,
    0x38, 0x30, 0x28, 0x20, 0x18, 0x10, 0x08, 0x00, 0x3a, 0x32, 0x2a, 0x22, 0x1a, 0x12, 0x0a, 0x02,
    0x3c, 0x34, 0x2c, 0x24, 0x1c, 0x14, 0x0c, 0x04, 0x3e, 0x36, 0x2e, 0x26, 0x1e, 0x16, 0x0e, 0x06,
];

const IP_INV: &[u8] = &[
    0x27, 0x07, 0x2f, 0x0f, 0x37, 0x17, 0x3f, 0x1f, 0x26, 0x06, 0x2e, 0x0e, 0x36, 0x16, 0x3e, 0x1e,
    0x25, 0x05, 0x2d, 0x0d, 0x35, 0x15, 0x3d, 0x1d, 0x24, 0x04, 0x2c, 0x0c, 0x34, 0x14, 0x3c, 0x1c,
    0x23, 0x03, 0x2b, 0x0b, 0x33, 0x13, 0x3b, 0x1b, 0x22, 0x02, 0x2a, 0x0a, 0x32, 0x12, 0x3a, 0x1a,
    0x21, 0x01, 0x29, 0x09, 0x31, 0x11, 0x39, 0x19, 0x20, 0x00, 0x28, 0x08, 0x30, 0x10, 0x38, 0x18,
];

const KEY_PERMUTATION_TABLE: &[u8] = &[
    0x38, 0x30, 0x28, 0x20, 0x18, 0x10, 0x08, 0x00, 0x39, 0x31, 0x29, 0x21, 0x19, 0x11, 0x09, 0x01,
    0x3a, 0x32, 0x2a, 0x22, 0x1a, 0x12, 0x0a, 0x02, 0x3b, 0x33, 0x2b, 0x23, 0x3e, 0x36, 0x2e, 0x26,
    0x1e, 0x16, 0x0e, 0x06, 0x3d, 0x35, 0x2d, 0x25, 0x1d, 0x15, 0x0d, 0x05, 0x3c, 0x34, 0x2c, 0x24,
    0x1c, 0x14, 0x0c, 0x04, 0x1b, 0x13, 0x0b, 0x03,
];

const KEY_COMPRESSION: &[u8] = &[
    0x0d, 0x10, 0x0a, 0x17, 0x00, 0x04, 0x02, 0x1b, 0x0e, 0x05, 0x14, 0x09, 0x16, 0x12, 0x0b, 0x03,
    0x19, 0x07, 0x0f, 0x06, 0x1a, 0x13, 0x0c, 0x01, 0x2d, 0x38, 0x23, 0x29, 0x33, 0x3b, 0x22, 0x2c,
    0x37, 0x31, 0x25, 0x34, 0x30, 0x35, 0x2b, 0x3c, 0x26, 0x39, 0x32, 0x2e, 0x36, 0x28, 0x21, 0x24,
];

const KEY_EXPANSION: &[u8] = &[
    0x1f, 0x00, 0x01, 0x02, 0x03, 0x04, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x07, 0x08, 0x09, 0x0a,
    0x0b, 0x0c, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x13, 0x14,
    0x15, 0x16, 0x17, 0x18, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x00,
];

#[cfg(test)]
mod tests {
    use super::{decrypt, transform};

    #[test]
    fn rejects_decompressed_payload_over_limit() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&vec![b'a'; super::MAX_TEXT * 2 + 1])
            .unwrap();
        let mut bytes = encoder.finish().unwrap();
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        for (key, encrypt) in [
            (b"!@#)(*$%", true),
            (b"123ZXC!@", false),
            (b"!@#)(NHL", true),
        ] {
            transform(&mut bytes, key, encrypt);
        }
        let cipher: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert!(decrypt(&cipher).unwrap_err().contains("512 KiB"));
    }

    #[test]
    fn matches_upstream_variant_des_vector() {
        let mut input = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1, 2, 3, 4, 5, 6];
        transform(&mut input, b"TEST!KEY", false);
        assert_eq!(
            input,
            [
                0xfd, 0x0e, 0x64, 0x06, 0x65, 0xbe, 0x74, 0x13, 0x77, 0x63, 0x3b, 0x02, 0x45, 0x4e,
                0x70, 0x7a
            ]
        );
    }

    #[test]
    fn rejects_invalid_and_oversized_ciphertext() {
        for invalid in ["", "1234", "zzzzzzzzzzzzzzzz", "0000000000000000"] {
            assert!(decrypt(invalid).is_err());
        }
        assert!(decrypt(&"00".repeat(super::MAX_TEXT + 8)).is_err());
    }

    #[test]
    fn decrypts_independently_generated_qrc_fixture() {
        // 用上游位映射的独立 Python 实现生成，包含 UTF-8、zlib 与补零。
        let cipher = "c90db2e3f6940a43538b45865eb6753863c981f936a71a093b450246d48b65f0cc33f3e3c8c7ffa3d0209dd81d7c626110efec1931903f02940ce79922504590dcf1fc1d4ab2fda3";
        assert_eq!(
            decrypt(cipher).unwrap(),
            "<Lyric_1 LyricType=\"1\" LyricContent=\"[1000,1000]你(1000,400)好(1400,600)\"/>"
        );
    }
}
