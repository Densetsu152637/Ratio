use ratio_eval::{Heap, Value};

pub(super) const MIME: &str = "image/png";

const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

// Two one-pixel grayscale PNGs differing only in the sample and its checksums.
pub(super) fn images() -> [Value; 2] {
    [0, 255].map(|shade| {
        Value::image(&Heap::unmetered(), MIME, 1, 1, png(shade)).expect("valid PNG")
    })
}

fn png(shade: u8) -> Vec<u8> {
    let mut png = SIGNATURE.to_vec();
    chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]);

    // One zlib stored block. The scanline is filter byte 0, then the sample.
    let mut scanline = vec![0x78, 1, 1, 2, 0, 0xfd, 0xff, 0, shade];
    let shade = u32::from(shade);
    let adler32 = ((shade + 2) << 16) | (shade + 1);
    scanline.extend(adler32.to_be_bytes());
    chunk(&mut png, b"IDAT", &scanline);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(png: &mut Vec<u8>, name: &[u8; 4], bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("one-pixel PNG chunk");
    png.extend(len.to_be_bytes());
    png.extend(name);
    png.extend(bytes);
    let crc = name.iter().chain(bytes).fold(u32::MAX, |crc, &byte| {
        let mut crc = crc ^ u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xedb8_8320 };
        }
        crc
    });
    png.extend((!crc).to_be_bytes());
}
