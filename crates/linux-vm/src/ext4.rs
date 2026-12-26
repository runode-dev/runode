//! 数据盘上的 ext4 有多大。

use std::io::{self, Read};

/// `disk` 开头的超级块里记着的文件系统大小，字节数；不是 ext4 时为 0。
pub fn size(mut disk: impl Read) -> io::Result<u64> {
    let mut start = [0; 2048];
    disk.read_exact(&mut start)?;
    let word = |at: usize| u32::from_le_bytes(std::array::from_fn(|byte| start[1024 + at + byte]));
    if word(0x38) & 0xffff != 0xef53 {
        return Ok(0);
    }
    // 块数的高 32 位有这个特性时才算数。
    let high = if word(0x60) & 0x80 == 0 { 0 } else { u64::from(word(0x150)) << 32 };
    Ok((high | u64::from(word(0x4))) << (10 + word(0x18).min(6)))
}

/// 有 `gigabytes` GB 那么大的文件系统的开头，只写了认得出大小的几项。
#[cfg(all(test, target_os = "macos"))]
pub fn pretend(gigabytes: u32) -> Vec<u8> {
    let mut disk = vec![0; 4096];
    let mut put = |at: usize, value: u32| disk[1024 + at..][..4].copy_from_slice(&value.to_le_bytes());
    put(0x38, 0x0001_ef53);
    // 4 KB 一块。
    put(0x18, 2);
    put(0x4, gigabytes << 18);
    disk
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn the_size_comes_from_the_superblock() {
        let mut disk = vec![0; 4096];
        assert_eq!(size(&*disk).unwrap(), 0);
        let mut put = |at: usize, value: u32| disk[1024 + at..][..4].copy_from_slice(&value.to_le_bytes());
        put(0x38, 0x0001_ef53);
        // 4 KB 一块，2 TB。
        put(0x18, 2);
        put(0x4, 1 << 29);
        put(0x150, 1);
        assert_eq!(size(&*disk).unwrap(), 2 << 40);
        disk[1024 + 0x60] = 0x80;
        assert_eq!(size(&*disk).unwrap(), 18 << 40);
    }
}
