//! A minimal static ELF64 executable for x86-64 Linux: one loadable
//! segment holding the headers, the code and the data, followed by zeroed
//! memory.

pub const BASE: u64 = 0x40_0000;
pub const HEADERS: u64 = 64 + 56;

/// `image` is the code and data (loaded right after the headers);
/// `bss` bytes of zeroed memory follow it. Execution starts at `entry`.
pub fn write(image: &[u8], bss: u64, entry: u64) -> Vec<u8> {
    let filesz = HEADERS + image.len() as u64;
    let mut f = Vec::with_capacity(filesz as usize);
    // ELF header
    f.extend_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    f.extend_from_slice(&2u16.to_le_bytes()); // executable
    f.extend_from_slice(&0x3Eu16.to_le_bytes()); // x86-64
    f.extend_from_slice(&1u32.to_le_bytes());
    f.extend_from_slice(&entry.to_le_bytes());
    f.extend_from_slice(&64u64.to_le_bytes()); // program headers
    f.extend_from_slice(&0u64.to_le_bytes()); // no section headers
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&64u16.to_le_bytes());
    f.extend_from_slice(&56u16.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&[0; 6]);
    // the one PT_LOAD, read/write/execute
    f.extend_from_slice(&1u32.to_le_bytes());
    f.extend_from_slice(&7u32.to_le_bytes());
    f.extend_from_slice(&0u64.to_le_bytes());
    f.extend_from_slice(&BASE.to_le_bytes());
    f.extend_from_slice(&BASE.to_le_bytes());
    f.extend_from_slice(&filesz.to_le_bytes());
    f.extend_from_slice(&(filesz + bss).to_le_bytes());
    f.extend_from_slice(&0x1000u64.to_le_bytes());
    f.extend_from_slice(image);
    f
}
