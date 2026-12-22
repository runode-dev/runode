//! 标准 base64（带 `=` 补齐）的编码。

/// 把 `data` 编好接在 `out` 后面。
pub fn encode_into(data: &[u8], out: &mut Vec<u8>) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in data.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let digits = [(n >> 18) & 63, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        for (k, digit) in digits.iter().enumerate() {
            out.push(if k <= chunk.len() { ALPHABET[*digit as usize] } else { b'=' });
        }
    }
}

/// `data` 编成的文字。
pub fn encode(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    encode_into(data, &mut out);
    String::from_utf8(out).expect("base64 is ASCII")
}
