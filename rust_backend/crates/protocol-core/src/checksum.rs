/// 16 位累加和，不是 CRC。
pub fn calc_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for byte in data {
        sum = (sum + u32::from(*byte)) & 0xFFFF;
    }
    sum as u16
}
