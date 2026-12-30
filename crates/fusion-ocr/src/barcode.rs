//! Local detection only. Contents are displayed as text and never executed.
use fusion_capture::FrameBuffer;
pub fn decode(frame: &FrameBuffer) -> Result<serde_json::Value, String> {
    let pixels = frame.width as u64 * frame.height as u64;
    if pixels == 0 || pixels > 16_777_216 || frame.width > 16384 || frame.height > 16384 {
        return Err("Select a smaller code region".into());
    }
    let mut luma = Vec::with_capacity(pixels as usize);
    for row in frame
        .pixels
        .chunks_exact(frame.stride)
        .take(frame.height as usize)
    {
        luma.extend(
            row.chunks_exact(4)
                .take(frame.width as usize)
                .map(|p| ((77 * p[2] as u32 + 150 * p[1] as u32 + 29 * p[0] as u32) >> 8) as u8),
        );
    }
    let result = rxing::helpers::detect_in_luma(luma, frame.width, frame.height, None)
        .map_err(|_| "No supported QR or barcode found")?;
    Ok(
        serde_json::json!({"engine":"rxing","format":format!("{:?}",result.getBarcodeFormat()),"text":result.getText()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_ean8() {
        // EAN-8 with checksum 0. Quiet zones and 3-pixel modules.
        let left = [
            "0001101", "0011001", "0010011", "0111101", "0100011", "0110001", "0101111", "0111011",
            "0110111", "0001011",
        ];
        let mut bits = String::from("000000000000101");
        for i in [1, 2, 3, 4] {
            bits.push_str(left[i]);
        }
        bits.push_str("01010");
        for i in [5, 6, 7, 0] {
            bits.extend(left[i].chars().map(|c| if c == '0' { '1' } else { '0' }));
        }
        bits.push_str("101000000000000");
        let mut f = FrameBuffer::new(bits.len() as u32 * 3, 96);
        f.fill([255; 4]);
        for (i, b) in bits.bytes().enumerate() {
            if b == b'1' {
                for x in 0..3 {
                    for y in 0..96 {
                        f.set_pixel(i as u32 * 3 + x, y, [0, 0, 0, 255]);
                    }
                }
            }
        }
        assert_eq!(decode(&f).unwrap()["text"], "12345670");
    }
}
