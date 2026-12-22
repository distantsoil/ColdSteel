//! 128x64 monochrome framebuffer, 5x7 text, PBM loader and OLED reports.

use std::fs;
use std::path::Path;

use crate::protocol::{CMD_OLED_DRAW, REPORT_ID};

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 64;
pub const REPORT_LEN: usize = 1024;
pub const CHUNK_WIDTH: usize = 64;

/// Packed 5x7 glyph: 7 rows of 5 bits, top row in bits 30..34.
fn glyph_bits(c: char) -> u64 {
    match c.to_ascii_uppercase() {
        ' ' => 0x000000000,
        'A' => 0x3a31fc631,
        'B' => 0x7a31f463e,
        'C' => 0x3e108420f,
        'D' => 0x7a318c63e,
        'E' => 0x7e10f421f,
        'F' => 0x7e10f4210,
        'G' => 0x3e109c62f,
        'H' => 0x4631fc631,
        'I' => 0x7c842109f,
        'J' => 0x1c4210a4c,
        'K' => 0x4654c5251,
        'L' => 0x42108421f,
        'M' => 0x4775ac631,
        'N' => 0x47359c631,
        'O' => 0x3a318c62e,
        'P' => 0x7a31f4210,
        'Q' => 0x3a318d64d,
        'R' => 0x7a31f5251,
        'S' => 0x3e107043e,
        'T' => 0x7c8421084,
        'U' => 0x46318c62e,
        'V' => 0x46318c544,
        'W' => 0x4631ad6aa,
        'X' => 0x462a22a31,
        'Y' => 0x462a21084,
        'Z' => 0x7c222221f,
        '0' => 0x3a33ae62e,
        '1' => 0x11842108e,
        '2' => 0x3a211111f,
        '3' => 0x78217043e,
        '4' => 0x08ca97c42,
        '5' => 0x7e1e0862e,
        '6' => 0x1910f462e,
        '7' => 0x7c2222108,
        '8' => 0x3a317462e,
        '9' => 0x3a317844c,
        '!' => 0x108421004,
        '"' => 0x294a00000,
        '#' => 0x295f57d4a,
        '$' => 0x11f4717c4,
        '%' => 0x632222263,
        '&' => 0x32544564d,
        '\'' => 0x108800000,
        '(' => 0x088842082,
        ')' => 0x208210888,
        '*' => 0x009575480,
        '+' => 0x0084f9080,
        ',' => 0x000001088,
        '-' => 0x0000f8000,
        '.' => 0x0000000c6,
        '/' => 0x044222110,
        ':' => 0x00c6018c0,
        ';' => 0x00c601888,
        '<' => 0x088882082,
        '=' => 0x001f07c00,
        '>' => 0x208208888,
        '?' => 0x3a2111004,
        '@' => 0x3a37ade0e,
        '[' => 0x39084210e,
        '\\' => 0x410820841,
        ']' => 0x38421084e,
        '^' => 0x115100000,
        '_' => 0x00000001f,
        '`' => 0x208200000,
        '{' => 0x088441082,
        '|' => 0x108421084,
        '}' => 0x208411088,
        '~' => 0x0008a8800,
        _ => 0x3a2111004,
    }
}

pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl Bitmap {
    pub fn new() -> Self {
        Self {
            width: WIDTH,
            height: HEIGHT,
            data: vec![0; WIDTH * HEIGHT],
        }
    }

    pub fn with_size(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0; width * height],
        }
    }

    pub fn set_pixel(&mut self, x: i32, y: i32, on: bool) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.data[y as usize * self.width + x as usize] = u8::from(on);
        }
    }

    pub fn get_pixel(&self, x: i32, y: i32) -> u8 {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.data[y as usize * self.width + x as usize]
        } else {
            0
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            let row = py as usize * self.width;
            for px in x0..x1 {
                self.data[row + px as usize] = u8::from(on);
            }
        }
    }

    /// Pixel size of text drawn at a scale, matching `draw_text`'s 5x7 font + 1px gap.
    pub fn text_size(text: &str, scale: u32) -> (i32, i32) {
        let scale = scale.max(1) as i32;
        let lines: Vec<&str> = text.split('\n').collect();
        let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as i32;
        let width = if max_chars > 0 {
            max_chars * 6 * scale - scale
        } else {
            0
        };
        let count = lines.len().max(1) as i32;
        let height = count * 8 * scale - scale;
        (width.max(0), height.max(0))
    }

    pub fn draw_text(
        &mut self,
        mut x: i32,
        mut y: i32,
        text: &str,
        scale: u32,
        on: bool,
        wrap: bool,
    ) -> (i32, i32) {
        let scale = scale.max(1);
        let start_x = x;
        for ch in text.chars() {
            if ch == '\n' {
                x = start_x;
                y += 8 * scale as i32;
                continue;
            }
            if wrap && x + 6 * scale as i32 > self.width as i32 && x > start_x {
                x = start_x;
                y += 8 * scale as i32;
            }
            let bits = glyph_bits(if ch == '\t' { ' ' } else { ch });
            for gy in 0..7i32 {
                let row = ((bits >> (5 * (6 - gy) as u32)) & 0x1f) as u8;
                for gx in 0..5 {
                    if row & (1 << (4 - gx)) != 0 {
                        self.fill_rect(
                            x + gx * scale as i32,
                            y + gy * scale as i32,
                            scale as i32,
                            scale as i32,
                            on,
                        );
                    }
                }
            }
            x += 6 * scale as i32;
        }
        (x, y)
    }
}

impl Default for Bitmap {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode a 128x64 bitmap as two 1024-byte OLED feature reports.
pub fn screen_reports(bitmap: &Bitmap) -> Result<Vec<Vec<u8>>, String> {
    if bitmap.width != WIDTH || bitmap.height != HEIGHT {
        return Err(format!("OLED bitmap must be {WIDTH}x{HEIGHT}"));
    }
    let mut reports = Vec::with_capacity(2);
    for dst_x in (0..WIDTH).step_by(CHUNK_WIDTH) {
        let mut report = vec![0u8; REPORT_LEN];
        report[0] = REPORT_ID;
        report[1] = CMD_OLED_DRAW;
        report[2] = dst_x as u8;
        report[3] = 0;
        report[4] = CHUNK_WIDTH as u8;
        report[5] = HEIGHT as u8;
        for x in 0..CHUNK_WIDTH {
            let column_base = 6 + x * 8;
            let src_x = dst_x + x;
            for y in 0..HEIGHT {
                if bitmap.data[y * WIDTH + src_x] != 0 {
                    report[column_base + (y >> 3)] |= 1 << (y & 7);
                }
            }
        }
        reports.push(report);
    }
    Ok(reports)
}

fn next_token(data: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    let n = data.len();
    loop {
        while *pos < n && data[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < n && data[*pos] == b'#' {
            while *pos < n && data[*pos] != b'\n' && data[*pos] != b'\r' {
                *pos += 1;
            }
            continue;
        }
        if *pos >= n {
            return None;
        }
        let start = *pos;
        while *pos < n && !data[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        return Some(data[start..*pos].to_vec());
    }
}

/// Load a binary (P4) or ASCII (P1) PBM, clipped to 128x64 at top-left.
pub fn load_pbm(path: &Path) -> Result<Bitmap, String> {
    let raw = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut pos = 0usize;
    let magic = next_token(&raw, &mut pos).ok_or("truncated PBM header")?;
    if magic != b"P1" && magic != b"P4" {
        return Err("unsupported PBM magic; use P1 or P4".into());
    }
    let width_tok = next_token(&raw, &mut pos).ok_or("truncated PBM header")?;
    let height_tok = next_token(&raw, &mut pos).ok_or("truncated PBM header")?;
    let src_w: usize = std::str::from_utf8(&width_tok)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&w| w > 0)
        .ok_or("invalid PBM width")?;
    let src_h: usize = std::str::from_utf8(&height_tok)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&h| h > 0)
        .ok_or("invalid PBM height")?;

    let mut bitmap = Bitmap::new();
    let max_w = src_w.min(WIDTH);
    let max_h = src_h.min(HEIGHT);

    if magic == b"P1" {
        let expected = src_w
            .checked_mul(src_h)
            .ok_or("PBM dimensions too large")?;
        let mut bits: Vec<bool> = Vec::new();
        while let Some(token) = next_token(&raw, &mut pos) {
            // Netpbm permits whitespace-separated or packed 0/1 digits.
            for byte in token {
                match byte {
                    b'0' => bits.push(false),
                    b'1' => bits.push(true),
                    b'#' => break,
                    _ => {}
                }
            }
        }
        if bits.len() < expected {
            return Err("truncated P1 PBM raster".into());
        }
        for y in 0..max_h {
            for x in 0..max_w {
                if bits[y * src_w + x] {
                    bitmap.set_pixel(x as i32, y as i32, true);
                }
            }
        }
    } else {
        // P4: one whitespace byte separates header and raster.
        if pos < raw.len() && raw[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let row_bytes = src_w.div_ceil(8);
        let needed = row_bytes
            .checked_mul(src_h)
            .ok_or("PBM dimensions too large")?;
        if raw.len().saturating_sub(pos) < needed {
            return Err("truncated P4 PBM raster".into());
        }
        for y in 0..max_h {
            let row_start = pos + y * row_bytes;
            for x in 0..max_w {
                let byte = raw[row_start + (x >> 3)];
                if byte & (0x80 >> (x & 7)) != 0 {
                    bitmap.set_pixel(x as i32, y as i32, true);
                }
            }
        }
    }
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempFile {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "coldsteel-test-{}-{}-{}",
                std::process::id(),
                name,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            Self { dir, path }
        }
    }

    impl std::ops::Deref for TempFile {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.path
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn temp_file(name: &str, bytes: &[u8]) -> TempFile {
        TempFile::new(name, bytes)
    }

    #[test]
    fn draw_text_sets_pixels_and_wraps() {
        let mut bitmap = Bitmap::new();
        let cursor = bitmap.draw_text(0, 0, "AB", 1, true, true);
        assert_eq!(cursor, (12, 0));
        assert_eq!(
            (0..5).map(|x| bitmap.get_pixel(x, 0)).collect::<Vec<_>>(),
            vec![0, 1, 1, 1, 0]
        );
        assert_eq!(bitmap.get_pixel(5, 0), 0);

        let mut narrow = Bitmap::with_size(11, 16);
        assert_eq!(narrow.draw_text(0, 0, "AB", 1, true, true), (6, 8));
    }

    #[test]
    fn lowercase_folds_to_uppercase() {
        let mut upper = Bitmap::new();
        let mut lower = Bitmap::new();
        upper.draw_text(0, 0, "ABC", 1, true, false);
        lower.draw_text(0, 0, "abc", 1, true, false);
        assert_eq!(upper.data, lower.data);
    }

    #[test]
    fn screen_reports_encode_full_screen() {
        let mut bitmap = Bitmap::new();
        bitmap.set_pixel(0, 0, true);
        bitmap.set_pixel(64, 0, true);
        bitmap.set_pixel(127, 63, true);
        bitmap.set_pixel(63, 63, true);
        let reports = screen_reports(&bitmap).unwrap();
        assert_eq!(reports.len(), 2);
        for (index, report) in reports.iter().enumerate() {
            assert_eq!(report.len(), REPORT_LEN);
            assert_eq!(report[0], REPORT_ID);
            assert_eq!(report[1], CMD_OLED_DRAW);
            assert_eq!(report[2], (index * 64) as u8);
            assert_eq!(report[3], 0);
            assert_eq!(report[4], 64);
            assert_eq!(report[5], 64);
        }
        assert_eq!(reports[0][6] & 1, 1);
        assert_eq!(reports[1][6] & 1, 1);
        assert_eq!(reports[0][6 + 63 * 8 + 7] & 0x80, 0x80);
        assert_eq!(reports[1][6 + 63 * 8 + 7] & 0x80, 0x80);
        assert!(screen_reports(&Bitmap::with_size(64, 64)).is_err());
    }

    #[test]
    fn loads_pbm_p1_with_comment_and_packed_digits() {
        let path = temp_file("p1.pbm", b"P1\n# comment\n3 2\n1 0 1\n0 1 0\n");
        let bitmap = load_pbm(&path).unwrap();
        assert_eq!(bitmap.get_pixel(0, 0), 1);
        assert_eq!(bitmap.get_pixel(1, 0), 0);
        assert_eq!(bitmap.get_pixel(2, 0), 1);
        assert_eq!(bitmap.get_pixel(1, 1), 1);

        let path = temp_file("p1-packed.pbm", b"P1\n3 2\n101010\n");
        let bitmap = load_pbm(&path).unwrap();
        assert_eq!(bitmap.get_pixel(0, 0), 1);
        assert_eq!(bitmap.get_pixel(1, 0), 0);
        assert_eq!(bitmap.get_pixel(2, 1), 0);
    }

    #[test]
    fn loads_pbm_p4_padding_and_clips() {
        let path = temp_file("p4.pbm", b"P4\n9 2\n\x80\x80\x40\x00");
        let bitmap = load_pbm(&path).unwrap();
        assert_eq!(bitmap.get_pixel(0, 0), 1);
        assert_eq!(bitmap.get_pixel(8, 0), 1);
        assert_eq!(bitmap.get_pixel(1, 1), 1);
        assert_eq!(bitmap.get_pixel(2, 1), 0);

        let mut big = b"P4\n200 100\n".to_vec();
        big.extend(vec![0u8; 25 * 100]);
        let path = temp_file("big.pbm", &big);
        let bitmap = load_pbm(&path).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (WIDTH, HEIGHT));
    }

    #[test]
    fn rejects_bad_pbm() {
        let path = temp_file("bad.pbm", b"P2\n1 1\n0\n");
        assert!(load_pbm(&path).is_err());
        let path = temp_file("short.pbm", b"P4\n9 2\n\x80");
        assert!(load_pbm(&path).is_err());
    }
}
