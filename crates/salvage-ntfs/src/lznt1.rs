//! LZNT1 decompression (NTFS compressed files).

const CHUNK_MAX: usize = 4096;

/// Decompresses `src` into `out` (which should be pre-zeroed). Returns the number of
/// bytes produced and whether the stream was well-formed. On malformed input the bytes
/// decoded so far are kept.
pub(crate) fn decompress(src: &[u8], out: &mut [u8]) -> (usize, bool) {
    let mut ip = 0usize;
    let mut op = 0usize;
    while ip + 2 <= src.len() && op < out.len() {
        let header = u16::from_le_bytes([src[ip], src[ip + 1]]);
        if header == 0 {
            break;
        }
        ip += 2;
        if header & 0x7000 != 0x3000 {
            return (op, false);
        }
        let mut chunk_len = usize::from(header & 0x0FFF) + 1;
        let truncated = ip + chunk_len > src.len();
        if truncated {
            chunk_len = src.len() - ip;
        }
        let chunk = &src[ip..ip + chunk_len];
        ip += chunk_len;

        let start = op;
        if header & 0x8000 == 0 {
            let n = chunk.len().min(CHUNK_MAX).min(out.len() - op);
            out[op..op + n].copy_from_slice(&chunk[..n]);
            op += n;
        } else if !decompress_chunk(chunk, out, &mut op, start) {
            return (op, false);
        }
        if truncated {
            return (op, false);
        }
    }
    (op, true)
}

fn decompress_chunk(chunk: &[u8], out: &mut [u8], op: &mut usize, start: usize) -> bool {
    let mut cp = 0usize;
    while cp < chunk.len() {
        let flags = chunk[cp];
        cp += 1;
        for bit in 0..8 {
            if cp >= chunk.len() {
                return true;
            }
            if *op >= out.len() {
                return true;
            }
            let pos = *op - start;
            if pos >= CHUNK_MAX {
                return false;
            }
            if flags >> bit & 1 == 0 {
                out[*op] = chunk[cp];
                *op += 1;
                cp += 1;
                continue;
            }
            let Some(pair) = chunk.get(cp..cp + 2) else {
                return false;
            };
            cp += 2;
            let token = usize::from(u16::from_le_bytes([pair[0], pair[1]]));
            if pos == 0 {
                return false;
            }
            let mut lg = 0;
            let mut i = pos - 1;
            while i >= 0x10 {
                i >>= 1;
                lg += 1;
            }
            let len = (token & (0xFFF >> lg)) + 3;
            let dist = (token >> (12 - lg)) + 1;
            if dist > pos {
                return false;
            }
            let len = len.min(out.len() - *op);
            for _ in 0..len {
                out[*op] = out[*op - dist];
                *op += 1;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_reference_vector() {
        // "abc" literals, then a 12-byte copy at distance 3.
        let src = [0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x09, 0x20];
        let mut out = [0u8; 64];
        let (n, ok) = decompress(&src, &mut out);
        assert!(ok);
        assert_eq!(&out[..n], b"abcabcabcabcabc");
    }

    #[test]
    fn uncompressed_chunk() {
        let mut src = vec![0x04, 0x30]; // uncompressed chunk of 5 bytes
        src.extend_from_slice(b"hello");
        let mut out = [0u8; 16];
        let (n, ok) = decompress(&src, &mut out);
        assert!(ok);
        assert_eq!(&out[..n], b"hello");
    }

    #[test]
    fn multiple_chunks_and_terminator() {
        let mut src = vec![0x01, 0x30, b'x', b'y'];
        src.extend_from_slice(&[0x01, 0x30, b'z', b'w']);
        src.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        let mut out = [0u8; 16];
        let (n, ok) = decompress(&src, &mut out);
        assert!(ok);
        assert_eq!(&out[..n], b"xyzw");
    }

    #[test]
    fn run_length_via_overlapping_copy() {
        // 'a' then copy len 20 at distance 1 (pos 1 => lg 0: token = (dist-1)<<12 | (len-3)).
        let token: u16 = 17;
        let mut src = vec![0x03, 0xB0, 0x02, b'a'];
        src.extend_from_slice(&token.to_le_bytes());
        let mut out = [0u8; 32];
        let (n, ok) = decompress(&src, &mut out);
        assert!(ok);
        assert_eq!(n, 21);
        assert!(out[..21].iter().all(|&b| b == b'a'));
    }

    #[test]
    fn displacement_width_grows_with_position() {
        // 20 literals then a reference at pos 20 (lg 1): offset bits are 11, length bits 11.
        let lits: Vec<u8> = (0..20u8).map(|i| b'A' + i).collect();
        let mut body = Vec::new();
        for group in lits.chunks(8) {
            body.push(0u8);
            body.extend_from_slice(group);
        }
        // Final group of 4 literals used 4 flag bits; token goes in bit 4 of that group.
        let last = body.len() - 5;
        body[last] = 0b0001_0000;
        let dist = 20usize;
        let len = 5usize;
        let token: u16 = (((dist - 1) << 11) | (len - 3)) as u16;
        body.extend_from_slice(&token.to_le_bytes());
        let header = 0xB000u16 | (body.len() as u16 - 1);
        let mut src = header.to_le_bytes().to_vec();
        src.extend_from_slice(&body);
        let mut out = [0u8; 64];
        let (n, ok) = decompress(&src, &mut out);
        assert!(ok);
        assert_eq!(n, 25);
        assert_eq!(&out[20..25], &lits[..5]);
    }

    #[test]
    fn malformed_input_is_reported_not_fatal() {
        let mut out = [0u8; 16];
        // Back reference at position 0.
        let (_, ok) = decompress(&[0x03, 0xB0, 0x01, 0x00, 0x00], &mut out);
        assert!(!ok);
        // Distance beyond produced output.
        let (_, ok) = decompress(&[0x04, 0xB0, 0x02, b'a', 0xFF, 0xFF], &mut out);
        assert!(!ok);
        // Bad signature bits.
        let (n, ok) = decompress(&[0x01, 0x10, 1, 2], &mut out);
        assert!(!ok);
        assert_eq!(n, 0);
        // Truncated chunk keeps what was decoded.
        let (n, ok) = decompress(&[0x0A, 0xB0, 0x00, b'q', b'r'], &mut out);
        assert!(!ok);
        assert_eq!(&out[..n], b"qr");
    }

    #[test]
    fn output_limit_is_respected() {
        let src = [0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x09, 0x20];
        let mut out = [0u8; 8];
        let (n, _) = decompress(&src, &mut out);
        assert_eq!(n, 8);
        assert_eq!(&out, b"abcabcab");
    }
}
