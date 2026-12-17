/*
 * QR Code generator library (TypeScript)
 *
 * Copyright (c) Project Nayuki. (MIT License)
 * https://www.nayuki.io/page/qr-code-generator-library
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy of
 * this software and associated documentation files (the "Software"), to deal in
 * the Software without restriction, including without limitation the rights to
 * use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
 * the Software, and to permit persons to whom the Software is furnished to do so,
 * subject to the following conditions:
 * - The above copyright notice and this permission notice shall be included in
 *   all copies or substantial portions of the Software.
 * - The Software is provided "as is", without warranty of any kind, express or
 *   implied, including but not limited to the warranties of merchantability,
 *   fitness for a particular purpose and noninfringement. In no event shall the
 *   authors or copyright holders be liable for any claim, damages or other
 *   liability, whether in an action of contract, tort or otherwise, arising from,
 *   out of or in connection with the Software or the use or other dealings in the
 *   Software.
 */

const MIN_VERSION: i32 = 1;
const MAX_VERSION: i32 = 40;

const PENALTY_N1: i32 = 3;
const PENALTY_N2: i32 = 3;
const PENALTY_N3: i32 = 40;
const PENALTY_N4: i32 = 10;

const ECC_CODEWORDS_PER_BLOCK: [[i32; 41]; 4] = [
    [
        -1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28,
        30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    [
        -1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28,
        28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
    ],
    [
        -1, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30,
        30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    [
        -1, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24,
        30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
];

const NUM_ERROR_CORRECTION_BLOCKS: [[i32; 41]; 4] = [
    [
        -1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12,
        13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25,
    ],
    [
        -1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21,
        23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
    ],
    [
        -1, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27,
        29, 34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68,
    ],
    [
        -1, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32,
        35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81,
    ],
];

const ALPHANUMERIC_CHARSET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrCodeEcc {
    Low,
    Medium,
    Quartile,
    High,
}

impl QrCodeEcc {
    fn ordinal(self) -> usize {
        match self {
            Self::Low => 0,
            Self::Medium => 1,
            Self::Quartile => 2,
            Self::High => 3,
        }
    }

    fn format_bits(self) -> i32 {
        match self {
            Self::Low => 1,
            Self::Medium => 0,
            Self::Quartile => 3,
            Self::High => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrSegmentMode {
    Numeric,
    Alphanumeric,
    Byte,
    Kanji,
    Eci,
}

impl QrSegmentMode {
    fn mode_bits(self) -> i32 {
        match self {
            Self::Numeric => 0x1,
            Self::Alphanumeric => 0x2,
            Self::Byte => 0x4,
            Self::Kanji => 0x8,
            Self::Eci => 0x7,
        }
    }

    fn num_char_count_bits(self, ver: i32) -> i32 {
        let index = (ver + 7).div_euclid(17);
        let counts = match self {
            Self::Numeric => [10, 12, 14],
            Self::Alphanumeric => [9, 11, 13],
            Self::Byte => [8, 16, 16],
            Self::Kanji => [8, 10, 12],
            Self::Eci => [0, 0, 0],
        };
        match index {
            0 => counts[0],
            1 => counts[1],
            _ => counts[2],
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum QrCodeError {
    #[error("Data too long")]
    DataTooLong,
    #[error("{0}")]
    InvalidArgument(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrSegment {
    mode: QrSegmentMode,
    num_chars: i32,
    bit_data: Vec<u8>,
}

fn append_bits(val: i32, len: i32, bb: &mut Vec<u8>) -> Result<(), QrCodeError> {
    if !(0..=31).contains(&len) || ((val as u32) >> len) != 0 {
        return Err(QrCodeError::InvalidArgument("Value out of range"));
    }
    for i in (0..len).rev() {
        bb.push((((val as u32) >> i) & 1) as u8);
    }
    Ok(())
}

fn get_bit(x: i32, i: i32) -> bool {
    (((x as u32) >> i) & 1) != 0
}

fn check(condition: bool) -> Result<(), QrCodeError> {
    if condition {
        Ok(())
    } else {
        Err(QrCodeError::InvalidArgument("Assertion error"))
    }
}

fn alphanumeric_index(character: u8) -> i32 {
    ALPHANUMERIC_CHARSET
        .bytes()
        .position(|value| value == character)
        .map_or(0, |index| index as i32)
}

impl QrSegment {
    fn new(mode: QrSegmentMode, num_chars: i32, bit_data: Vec<u8>) -> Result<Self, QrCodeError> {
        if num_chars < 0 {
            return Err(QrCodeError::InvalidArgument("Invalid argument"));
        }
        Ok(Self {
            mode,
            num_chars,
            bit_data,
        })
    }

    pub fn make_bytes(data: &[u8]) -> QrSegment {
        let mut bb = Vec::new();
        for &byte in data {
            let _ = append_bits(i32::from(byte), 8, &mut bb);
        }
        Self {
            mode: QrSegmentMode::Byte,
            num_chars: data.len() as i32,
            bit_data: bb,
        }
    }

    pub fn make_numeric(digits: &str) -> Result<QrSegment, QrCodeError> {
        if !Self::is_numeric(digits) {
            return Err(QrCodeError::InvalidArgument(
                "String contains non-numeric characters",
            ));
        }
        let bytes = digits.as_bytes();
        let mut bb = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let n = (bytes.len() - i).min(3);
            let mut value = 0i32;
            for &byte in &bytes[i..i + n] {
                value = value * 10 + i32::from(byte - b'0');
            }
            append_bits(value, (n * 3 + 1) as i32, &mut bb)?;
            i += n;
        }
        QrSegment::new(QrSegmentMode::Numeric, bytes.len() as i32, bb)
    }

    pub fn make_alphanumeric(text: &str) -> Result<QrSegment, QrCodeError> {
        if !Self::is_alphanumeric(text) {
            return Err(QrCodeError::InvalidArgument(
                "String contains unencodable characters in alphanumeric mode",
            ));
        }
        let bytes = text.as_bytes();
        let mut bb = Vec::new();
        let mut i = 0;
        while i + 2 <= bytes.len() {
            let mut temp = alphanumeric_index(bytes[i]) * 45;
            temp += alphanumeric_index(bytes[i + 1]);
            append_bits(temp, 11, &mut bb)?;
            i += 2;
        }
        if i < bytes.len() {
            append_bits(alphanumeric_index(bytes[i]), 6, &mut bb)?;
        }
        QrSegment::new(QrSegmentMode::Alphanumeric, bytes.len() as i32, bb)
    }

    pub fn make_segments(text: &str) -> Vec<QrSegment> {
        if text.is_empty() {
            Vec::new()
        } else if Self::is_numeric(text) {
            match Self::make_numeric(text) {
                Ok(segment) => vec![segment],
                Err(_) => Vec::new(),
            }
        } else if Self::is_alphanumeric(text) {
            match Self::make_alphanumeric(text) {
                Ok(segment) => vec![segment],
                Err(_) => Vec::new(),
            }
        } else {
            vec![Self::make_bytes(text.as_bytes())]
        }
    }

    pub fn make_eci(assign_val: i32) -> Result<QrSegment, QrCodeError> {
        let mut bb = Vec::new();
        if assign_val < 0 {
            return Err(QrCodeError::InvalidArgument(
                "ECI assignment value out of range",
            ));
        } else if assign_val < 1 << 7 {
            append_bits(assign_val, 8, &mut bb)?;
        } else if assign_val < 1 << 14 {
            append_bits(0b10, 2, &mut bb)?;
            append_bits(assign_val, 14, &mut bb)?;
        } else if assign_val < 1_000_000 {
            append_bits(0b110, 3, &mut bb)?;
            append_bits(assign_val, 21, &mut bb)?;
        } else {
            return Err(QrCodeError::InvalidArgument(
                "ECI assignment value out of range",
            ));
        }
        QrSegment::new(QrSegmentMode::Eci, 0, bb)
    }

    pub fn is_numeric(text: &str) -> bool {
        text.bytes().all(|byte| byte.is_ascii_digit())
    }

    pub fn is_alphanumeric(text: &str) -> bool {
        text.bytes()
            .all(|byte| ALPHANUMERIC_CHARSET.as_bytes().contains(&byte))
    }

    pub fn mode(&self) -> QrSegmentMode {
        self.mode
    }

    pub fn num_chars(&self) -> i32 {
        self.num_chars
    }

    pub fn data(&self) -> &[u8] {
        &self.bit_data
    }

    fn get_total_bits(segs: &[QrSegment], version: i32) -> Option<usize> {
        let mut result = 0usize;
        for seg in segs {
            let ccbits = seg.mode.num_char_count_bits(version);
            if i64::from(seg.num_chars) >= 1_i64 << ccbits {
                return None;
            }
            result += 4 + ccbits as usize + seg.bit_data.len();
        }
        Some(result)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrCode {
    version: i32,
    size: i32,
    error_correction_level: QrCodeEcc,
    mask: i32,
    modules: Vec<Vec<bool>>,
    is_function: Vec<Vec<bool>>,
}

fn table_value(table: &[[i32; 41]; 4], ecl: QrCodeEcc, ver: i32) -> i32 {
    table
        .get(ecl.ordinal())
        .and_then(|row| usize::try_from(ver).ok().and_then(|index| row.get(index)))
        .copied()
        .unwrap_or(0)
}

impl QrCode {
    pub fn encode_text(text: &str, ecl: QrCodeEcc) -> Result<QrCode, QrCodeError> {
        let segs = QrSegment::make_segments(text);
        QrCode::encode_segments(&segs, ecl, MIN_VERSION, MAX_VERSION, -1, true)
    }

    pub fn encode_binary(data: &[u8], ecl: QrCodeEcc) -> Result<QrCode, QrCodeError> {
        let seg = QrSegment::make_bytes(data);
        QrCode::encode_segments(&[seg], ecl, MIN_VERSION, MAX_VERSION, -1, true)
    }

    pub fn encode_segments(
        segs: &[QrSegment],
        ecl: QrCodeEcc,
        min_version: i32,
        max_version: i32,
        mask: i32,
        boost_ecl: bool,
    ) -> Result<QrCode, QrCodeError> {
        if !(MIN_VERSION <= min_version && min_version <= max_version && max_version <= MAX_VERSION)
            || !(-1..=7).contains(&mask)
        {
            return Err(QrCodeError::InvalidArgument("Invalid value"));
        }

        let mut version = min_version;
        let data_used_bits: i32;
        loop {
            let data_capacity_bits = QrCode::get_num_data_codewords(version, ecl)? * 8;
            let used_bits = QrSegment::get_total_bits(segs, version);
            if let Some(used_bits) = used_bits
                && i64::try_from(used_bits).unwrap_or(i64::MAX) <= i64::from(data_capacity_bits)
            {
                data_used_bits = used_bits as i32;
                break;
            }
            if version >= max_version {
                return Err(QrCodeError::DataTooLong);
            }
            version += 1;
        }

        let mut ecl = ecl;
        for new_ecl in [QrCodeEcc::Medium, QrCodeEcc::Quartile, QrCodeEcc::High] {
            if boost_ecl && data_used_bits <= QrCode::get_num_data_codewords(version, new_ecl)? * 8
            {
                ecl = new_ecl;
            }
        }

        let mut bb: Vec<u8> = Vec::new();
        for seg in segs {
            append_bits(seg.mode.mode_bits(), 4, &mut bb)?;
            append_bits(
                seg.num_chars,
                seg.mode.num_char_count_bits(version),
                &mut bb,
            )?;
            bb.extend_from_slice(&seg.bit_data);
        }
        check(bb.len() as i32 == data_used_bits)?;

        let data_capacity_bits = QrCode::get_num_data_codewords(version, ecl)? * 8;
        check(bb.len() as i32 <= data_capacity_bits)?;
        append_bits(0, (data_capacity_bits - bb.len() as i32).min(4), &mut bb)?;
        append_bits(0, (8 - (bb.len() % 8) as i32) % 8, &mut bb)?;
        check(bb.len().is_multiple_of(8))?;

        let mut pad_byte: i32 = 0xec;
        while (bb.len() as i32) < data_capacity_bits {
            append_bits(pad_byte, 8, &mut bb)?;
            pad_byte ^= 0xec ^ 0x11;
        }

        let mut data_codewords: Vec<u8> = Vec::new();
        while data_codewords.len() * 8 < bb.len() {
            data_codewords.push(0);
        }
        for (index, &bit) in bb.iter().enumerate() {
            if let Some(codeword) = data_codewords.get_mut(index >> 3) {
                *codeword |= bit << (7 - (index & 7));
            }
        }

        QrCode::new(version, ecl, &data_codewords, mask)
    }

    fn new(
        version: i32,
        error_correction_level: QrCodeEcc,
        data_codewords: &[u8],
        msk: i32,
    ) -> Result<QrCode, QrCodeError> {
        if !(MIN_VERSION..=MAX_VERSION).contains(&version) {
            return Err(QrCodeError::InvalidArgument("Version value out of range"));
        }
        if !(-1..=7).contains(&msk) {
            return Err(QrCodeError::InvalidArgument("Mask value out of range"));
        }
        let size = version * 4 + 17;
        let side = size as usize;
        let mut code = QrCode {
            version,
            size,
            error_correction_level,
            mask: msk,
            modules: vec![vec![false; side]; side],
            is_function: vec![vec![false; side]; side],
        };

        code.draw_function_patterns()?;
        let all_codewords = code.add_ecc_and_interleave(data_codewords)?;
        code.draw_codewords(&all_codewords)?;

        let mut msk = msk;
        if msk == -1 {
            let mut min_penalty = 1_000_000_000i32;
            for i in 0..8 {
                code.apply_mask(i)?;
                code.draw_format_bits(i)?;
                let penalty = code.get_penalty_score()?;
                if penalty < min_penalty {
                    msk = i;
                    min_penalty = penalty;
                }
                code.apply_mask(i)?;
            }
        }
        check((0..=7).contains(&msk))?;
        code.mask = msk;
        code.apply_mask(msk)?;
        code.draw_format_bits(msk)?;
        code.is_function = Vec::new();
        Ok(code)
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    pub fn size(&self) -> i32 {
        self.size
    }

    pub fn mask(&self) -> i32 {
        self.mask
    }

    pub fn error_correction_level(&self) -> QrCodeEcc {
        self.error_correction_level
    }

    /// `false` outside the symbol, like TypeScript.
    pub fn get_module(&self, x: i32, y: i32) -> bool {
        0 <= x
            && x < self.size
            && 0 <= y
            && y < self.size
            && usize::try_from(y)
                .ok()
                .and_then(|row| self.modules.get(row))
                .and_then(|row| usize::try_from(x).ok().and_then(|column| row.get(column)))
                .copied()
                .unwrap_or(false)
    }

    fn module_at(&self, x: i32, y: i32) -> bool {
        self.get_module(x, y)
    }

    fn set_function_module(&mut self, x: i32, y: i32, is_dark: bool) {
        if let (Ok(column), Ok(row)) = (usize::try_from(x), usize::try_from(y)) {
            if let Some(modules_row) = self.modules.get_mut(row)
                && let Some(cell) = modules_row.get_mut(column)
            {
                *cell = is_dark;
            }
            if let Some(function_row) = self.is_function.get_mut(row)
                && let Some(cell) = function_row.get_mut(column)
            {
                *cell = true;
            }
        }
    }

    fn draw_function_patterns(&mut self) -> Result<(), QrCodeError> {
        for i in 0..self.size {
            self.set_function_module(6, i, i % 2 == 0);
            self.set_function_module(i, 6, i % 2 == 0);
        }

        self.draw_finder_pattern(3, 3);
        self.draw_finder_pattern(self.size - 4, 3);
        self.draw_finder_pattern(3, self.size - 4);

        let align_pat_pos = self.get_alignment_pattern_positions();
        let num_align = align_pat_pos.len();
        for i in 0..num_align {
            for j in 0..num_align {
                if !((i == 0 && j == 0)
                    || (i == 0 && j == num_align - 1)
                    || (i == num_align - 1 && j == 0))
                    && let (Some(&x), Some(&y)) = (align_pat_pos.get(i), align_pat_pos.get(j))
                {
                    self.draw_alignment_pattern(x, y);
                }
            }
        }

        self.draw_format_bits(0)?;
        self.draw_version()
    }

    fn draw_format_bits(&mut self, mask: i32) -> Result<(), QrCodeError> {
        let data = (self.error_correction_level.format_bits() << 3) | mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        check(bits >> 15 == 0)?;

        for i in 0..=5 {
            self.set_function_module(8, i, get_bit(bits, i));
        }
        self.set_function_module(8, 7, get_bit(bits, 6));
        self.set_function_module(8, 8, get_bit(bits, 7));
        self.set_function_module(7, 8, get_bit(bits, 8));
        for i in 9..15 {
            self.set_function_module(14 - i, 8, get_bit(bits, i));
        }

        for i in 0..8 {
            self.set_function_module(self.size - 1 - i, 8, get_bit(bits, i));
        }
        for i in 8..15 {
            self.set_function_module(8, self.size - 15 + i, get_bit(bits, i));
        }
        self.set_function_module(8, self.size - 8, true);
        Ok(())
    }

    fn draw_version(&mut self) -> Result<(), QrCodeError> {
        if self.version < 7 {
            return Ok(());
        }
        let mut rem = self.version;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let bits = (self.version << 12) | rem;
        check(bits >> 18 == 0)?;

        for i in 0..18 {
            let color = get_bit(bits, i);
            let a = self.size - 11 + (i % 3);
            let b = i / 3;
            self.set_function_module(a, b, color);
            self.set_function_module(b, a, color);
        }
        Ok(())
    }

    fn draw_finder_pattern(&mut self, x: i32, y: i32) {
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                let dist = dx.abs().max(dy.abs());
                let xx = x + dx;
                let yy = y + dy;
                if 0 <= xx && xx < self.size && 0 <= yy && yy < self.size {
                    self.set_function_module(xx, yy, dist != 2 && dist != 4);
                }
            }
        }
    }

    fn draw_alignment_pattern(&mut self, x: i32, y: i32) {
        for dy in -2..=2 {
            for dx in -2..=2 {
                self.set_function_module(x + dx, y + dy, dx.abs().max(dy.abs()) != 1);
            }
        }
    }

    fn add_ecc_and_interleave(&self, data: &[u8]) -> Result<Vec<u8>, QrCodeError> {
        let ver = self.version;
        let ecl = self.error_correction_level;
        if data.len() as i32 != QrCode::get_num_data_codewords(ver, ecl)? {
            return Err(QrCodeError::InvalidArgument("Invalid argument"));
        }

        let num_blocks = table_value(&NUM_ERROR_CORRECTION_BLOCKS, ecl, ver);
        let block_ecc_len = table_value(&ECC_CODEWORDS_PER_BLOCK, ecl, ver);
        let raw_codewords = QrCode::get_num_raw_data_modules(ver)? / 8;
        let num_short_blocks = num_blocks - (raw_codewords % num_blocks);
        let short_block_len = raw_codewords / num_blocks;

        let rs_div = QrCode::reed_solomon_compute_divisor(block_ecc_len)?;
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut k = 0usize;
        for i in 0..num_blocks {
            let extra = if i < num_short_blocks { 0 } else { 1 };
            let dat_len = short_block_len - block_ecc_len + extra;
            let end = k.saturating_add(dat_len as usize);
            let mut dat: Vec<u8> = data.get(k..end.min(data.len())).unwrap_or(&[]).to_vec();
            k += dat.len();
            let ecc = QrCode::reed_solomon_compute_remainder(&dat, &rs_div)?;
            if i < num_short_blocks {
                dat.push(0);
            }
            dat.extend(ecc);
            blocks.push(dat);
        }

        let mut result = Vec::new();
        let block_len = blocks.first().map_or(0, Vec::len);
        for i in 0..block_len {
            for (j, block) in blocks.iter().enumerate() {
                if (i != (short_block_len - block_ecc_len) as usize
                    || j >= num_short_blocks as usize)
                    && let Some(&byte) = block.get(i)
                {
                    result.push(byte);
                }
            }
        }
        check(result.len() as i32 == raw_codewords)?;
        Ok(result)
    }

    fn draw_codewords(&mut self, data: &[u8]) -> Result<(), QrCodeError> {
        if data.len() as i32 != QrCode::get_num_raw_data_modules(self.version)? / 8 {
            return Err(QrCodeError::InvalidArgument("Invalid argument"));
        }
        let mut i = 0usize;
        let mut right = self.size - 1;
        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            for vert in 0..self.size {
                for j in 0..2 {
                    let x = right - j;
                    let upward = ((right + 1) & 2) == 0;
                    let y = if upward { self.size - 1 - vert } else { vert };
                    let function = usize::try_from(y)
                        .ok()
                        .and_then(|row| self.is_function.get(row))
                        .and_then(|row| {
                            usize::try_from(x)
                                .ok()
                                .and_then(|column| row.get(column))
                                .copied()
                        })
                        .unwrap_or(false);
                    if !function && i < data.len() * 8 {
                        let bit = data
                            .get(i >> 3)
                            .is_some_and(|byte| get_bit(i32::from(*byte), 7 - ((i & 7) as i32)));
                        if let (Ok(column), Ok(row)) = (usize::try_from(x), usize::try_from(y))
                            && let Some(modules_row) = self.modules.get_mut(row)
                            && let Some(cell) = modules_row.get_mut(column)
                        {
                            *cell = bit;
                        }
                        i += 1;
                    }
                }
            }
            right -= 2;
        }
        check(i == data.len() * 8)?;
        Ok(())
    }

    fn apply_mask(&mut self, mask: i32) -> Result<(), QrCodeError> {
        if !(0..=7).contains(&mask) {
            return Err(QrCodeError::InvalidArgument("Mask value out of range"));
        }
        for y in 0..self.size {
            for x in 0..self.size {
                let invert = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x.div_euclid(3) + y.div_euclid(2)) % 2 == 0,
                    5 => ((x * y) % 2) + ((x * y) % 3) == 0,
                    6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
                    7 => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
                    _ => return Err(QrCodeError::InvalidArgument("Unreachable")),
                };
                let function = usize::try_from(y)
                    .ok()
                    .and_then(|row| self.is_function.get(row))
                    .and_then(|row| {
                        usize::try_from(x)
                            .ok()
                            .and_then(|column| row.get(column))
                            .copied()
                    })
                    .unwrap_or(false);
                if !function
                    && invert
                    && let (Ok(column), Ok(row)) = (usize::try_from(x), usize::try_from(y))
                    && let Some(modules_row) = self.modules.get_mut(row)
                    && let Some(cell) = modules_row.get_mut(column)
                {
                    *cell = !*cell;
                }
            }
        }
        Ok(())
    }

    fn get_penalty_score(&self) -> Result<i32, QrCodeError> {
        let mut result = 0i32;

        for y in 0..self.size {
            let mut run_color = false;
            let mut run_x = 0i32;
            let mut run_history = [0i32; 7];
            for x in 0..self.size {
                if self.module_at(x, y) == run_color {
                    run_x += 1;
                    if run_x == 5 {
                        result += PENALTY_N1;
                    } else if run_x > 5 {
                        result += 1;
                    }
                } else {
                    self.finder_penalty_add_history(run_x, &mut run_history);
                    if !run_color {
                        result += self.finder_penalty_count_patterns(&run_history)? * PENALTY_N3;
                    }
                    run_color = self.module_at(x, y);
                    run_x = 1;
                }
            }
            result +=
                self.finder_penalty_terminate_and_count(run_color, run_x, &mut run_history)?
                    * PENALTY_N3;
        }

        for x in 0..self.size {
            let mut run_color = false;
            let mut run_y = 0i32;
            let mut run_history = [0i32; 7];
            for y in 0..self.size {
                if self.module_at(x, y) == run_color {
                    run_y += 1;
                    if run_y == 5 {
                        result += PENALTY_N1;
                    } else if run_y > 5 {
                        result += 1;
                    }
                } else {
                    self.finder_penalty_add_history(run_y, &mut run_history);
                    if !run_color {
                        result += self.finder_penalty_count_patterns(&run_history)? * PENALTY_N3;
                    }
                    run_color = self.module_at(x, y);
                    run_y = 1;
                }
            }
            result +=
                self.finder_penalty_terminate_and_count(run_color, run_y, &mut run_history)?
                    * PENALTY_N3;
        }

        for y in 0..self.size - 1 {
            for x in 0..self.size - 1 {
                let color = self.module_at(x, y);
                if color == self.module_at(x + 1, y)
                    && color == self.module_at(x, y + 1)
                    && color == self.module_at(x + 1, y + 1)
                {
                    result += PENALTY_N2;
                }
            }
        }

        let mut dark = 0i32;
        for y in 0..self.size {
            for x in 0..self.size {
                if self.module_at(x, y) {
                    dark += 1;
                }
            }
        }
        let total = self.size * self.size;
        let difference = (dark * 20 - total * 10).abs();
        let k = (difference + total - 1) / total - 1;
        check((0..=9).contains(&k))?;
        result += k * PENALTY_N4;
        check((0..=2_568_888).contains(&result))?;
        Ok(result)
    }

    fn get_alignment_pattern_positions(&self) -> Vec<i32> {
        if self.version == 1 {
            return Vec::new();
        }
        let num_align = self.version / 7 + 2;
        let step = if self.version == 32 {
            26
        } else {
            let numerator = self.version * 4 + 4;
            let denominator = num_align * 2 - 2;
            ((numerator + denominator - 1) / denominator) * 2
        };
        let mut result = vec![6];
        let mut pos = self.size - 7;
        while (result.len() as i32) < num_align {
            result.insert(1, pos);
            pos -= step;
        }
        result
    }

    fn get_num_raw_data_modules(ver: i32) -> Result<i32, QrCodeError> {
        if !(MIN_VERSION..=MAX_VERSION).contains(&ver) {
            return Err(QrCodeError::InvalidArgument("Version number out of range"));
        }
        let mut result = (16 * ver + 128) * ver + 64;
        if ver >= 2 {
            let num_align = ver / 7 + 2;
            result -= (25 * num_align - 10) * num_align - 55;
            if ver >= 7 {
                result -= 36;
            }
        }
        check((208..=29648).contains(&result))?;
        Ok(result)
    }

    fn get_num_data_codewords(ver: i32, ecl: QrCodeEcc) -> Result<i32, QrCodeError> {
        Ok(QrCode::get_num_raw_data_modules(ver)? / 8
            - table_value(&ECC_CODEWORDS_PER_BLOCK, ecl, ver)
                * table_value(&NUM_ERROR_CORRECTION_BLOCKS, ecl, ver))
    }

    fn reed_solomon_compute_divisor(degree: i32) -> Result<Vec<u8>, QrCodeError> {
        if !(1..=255).contains(&degree) {
            return Err(QrCodeError::InvalidArgument("Degree out of range"));
        }
        let mut result = vec![0u8; degree as usize - 1];
        result.push(1);

        let mut root: u8 = 1;
        for _ in 0..degree {
            for j in 0..result.len() {
                let next = result.get(j + 1).copied().unwrap_or(0);
                let current = result.get(j).copied().unwrap_or(0);
                let multiplied = QrCode::reed_solomon_multiply(current, root)?;
                let has_next = j + 1 < result.len();
                if let Some(slot) = result.get_mut(j) {
                    *slot = multiplied;
                    if has_next {
                        *slot ^= next;
                    }
                }
            }
            root = QrCode::reed_solomon_multiply(root, 0x02)?;
        }
        Ok(result)
    }

    fn reed_solomon_compute_remainder(data: &[u8], divisor: &[u8]) -> Result<Vec<u8>, QrCodeError> {
        let mut result = vec![0u8; divisor.len()];
        for &byte in data {
            let first = result.first().copied().unwrap_or(0);
            let factor = byte ^ first;
            if !result.is_empty() {
                result.remove(0);
            }
            result.push(0);
            for (i, &coefficient) in divisor.iter().enumerate() {
                let product = QrCode::reed_solomon_multiply(coefficient, factor)?;
                if let Some(slot) = result.get_mut(i) {
                    *slot ^= product;
                }
            }
        }
        Ok(result)
    }

    fn reed_solomon_multiply(x: u8, y: u8) -> Result<u8, QrCodeError> {
        let mut z: i32 = 0;
        for i in (0..=7).rev() {
            z = (z << 1) ^ ((z >> 7) * 0x11d);
            z ^= ((i32::from(y) >> i) & 1) * i32::from(x);
        }
        check(z >> 8 == 0)?;
        Ok(z as u8)
    }

    fn finder_penalty_count_patterns(&self, run_history: &[i32; 7]) -> Result<i32, QrCodeError> {
        let n = run_history[1];
        check(n <= self.size * 3)?;
        let core = n > 0
            && run_history[2] == n
            && run_history[3] == n * 3
            && run_history[4] == n
            && run_history[5] == n;
        let first = if core && run_history[0] >= n * 4 && run_history[6] >= n {
            1
        } else {
            0
        };
        let second = if core && run_history[6] >= n * 4 && run_history[0] >= n {
            1
        } else {
            0
        };
        Ok(first + second)
    }

    fn finder_penalty_terminate_and_count(
        &self,
        current_run_color: bool,
        mut current_run_length: i32,
        run_history: &mut [i32; 7],
    ) -> Result<i32, QrCodeError> {
        if current_run_color {
            self.finder_penalty_add_history(current_run_length, run_history);
            current_run_length = 0;
        }
        current_run_length += self.size;
        self.finder_penalty_add_history(current_run_length, run_history);
        self.finder_penalty_count_patterns(run_history)
    }

    fn finder_penalty_add_history(&self, mut current_run_length: i32, run_history: &mut [i32; 7]) {
        if run_history[0] == 0 {
            current_run_length += self.size;
        }
        run_history.copy_within(0..6, 1);
        run_history[0] = current_run_length;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn hash(code: &QrCode) -> String {
        let mut text = String::new();
        for y in 0..code.size() {
            for x in 0..code.size() {
                text.push(if code.get_module(x, y) { '1' } else { '0' });
            }
        }
        let digest = Sha256::digest(text.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn assert_code(
        code: &QrCode,
        version: i32,
        size: i32,
        mask: i32,
        ecc: usize,
        expected_hash: &str,
    ) {
        assert_eq!(code.version(), version);
        assert_eq!(code.size(), size);
        assert_eq!(code.mask(), mask);
        assert_eq!(code.error_correction_level().ordinal(), ecc);
        assert_eq!(hash(code), expected_hash);
    }

    #[test]
    fn matches_reference_hashes() {
        assert_code(
            &QrCode::encode_text("HELLO WORLD", QrCodeEcc::Low).unwrap(),
            1,
            21,
            0,
            2,
            "98ee3af8dfb46e027fa18006e4cb5079826d9b1aeeec68886f356578867c468c",
        );
        assert_code(
            &QrCode::encode_text("01234567", QrCodeEcc::Medium).unwrap(),
            1,
            21,
            6,
            3,
            "e189a5f2af576be6e8161af9d06b074074bb1c0147bf2f573c3a781ef1abb04b",
        );
        assert_code(
            &QrCode::encode_text(
                "https://app.t3.codes/pair#token=abcdefghijklmnopqrstuvwxyz0123456789",
                QrCodeEcc::Medium,
            )
            .unwrap(),
            5,
            37,
            4,
            1,
            "f1d8cf4371e7c41a61175d29b37d34e6839e563a363a949eb17572493f4afc1e",
        );
        assert_code(
            &QrCode::encode_text(
                "http://192.168.1.20:3773/pair?code=ABCD-EFGH-IJKL",
                QrCodeEcc::Low,
            )
            .unwrap(),
            3,
            29,
            2,
            0,
            "a585e42feff6847bacdd44da31f092c2d49d8ff6c5168115e3f5cce6746ac3d3",
        );
        assert_code(
            &QrCode::encode_text("Xin chào thế giới 😀", QrCodeEcc::Quartile).unwrap(),
            3,
            29,
            2,
            2,
            "3a16de945b3bfcf2d8e7f2bd588ffda83838bc4afa24c6c387b4fae0c82fa28f",
        );
        assert_code(
            &QrCode::encode_text("", QrCodeEcc::High).unwrap(),
            1,
            21,
            6,
            3,
            "d50382c16bec94db594cce311e58e82d768b961f6ecfa5081ad5c42ed7ee78d2",
        );
        assert_code(
            &QrCode::encode_binary(&[0, 1, 2, 255, 128, 64], QrCodeEcc::High).unwrap(),
            1,
            21,
            1,
            3,
            "d225d12956df819a4db628a57c1ae32692a16797b1d0fad97ea03c298d160191",
        );
        assert_code(
            &QrCode::encode_text(&"a".repeat(1000), QrCodeEcc::Low).unwrap(),
            22,
            105,
            1,
            0,
            "c485ccb6f2dbe60597d6179a97cc41214cb67d27b7cd06d685fc21f07a777020",
        );
        let hello = QrSegment::make_segments("HELLO");
        assert_code(
            &QrCode::encode_segments(&hello, QrCodeEcc::Medium, 1, 40, 3, true).unwrap(),
            1,
            21,
            3,
            3,
            "62fbe2a0bf0d086a0881382daeac44582884d0b100d2c94cab5dd681b0d06d32",
        );
        assert_code(
            &QrCode::encode_segments(&hello, QrCodeEcc::Low, 1, 40, -1, false).unwrap(),
            1,
            21,
            2,
            0,
            "a748449400bb5bc0f19504218e3379c2f8c109e76429ad424158a98386a25a41",
        );
        assert_code(
            &QrCode::encode_segments(&hello, QrCodeEcc::Low, 5, 40, -1, true).unwrap(),
            5,
            37,
            2,
            3,
            "264a0a0372a42c531ec34d21ae24d3cb7bfe82ab96ea867435be4d11538e1cca",
        );
    }

    #[test]
    fn hello_world_rows() {
        let code = QrCode::encode_text("HELLO WORLD", QrCodeEcc::Low).unwrap();
        let expected = [
            "#######.##....#######",
            "#.....#.#..#..#.....#",
            "#.###.#.#..##.#.###.#",
            "#.###.#.#.....#.###.#",
            "#.###.#.#.#...#.###.#",
            "#.....#...#...#.....#",
            "#######.#.#.#.#######",
            "........#............",
            ".##.#.##....#.#.#####",
            ".#......####....#...#",
            "..##.###.##...#.##...",
            ".##.##.#..##.#.#.###.",
            "#...#.#.#.###.###.#.#",
            "........##.#..#...#.#",
            "#######.#.#....#.##..",
            "#.....#..#.##.##.#...",
            "#.###.#.#.#...#######",
            "#.###.#..#.#.#.#...#.",
            "#.###.#.#..#.###.#..#",
            "#.....#.#.####...#.##",
            "#######....#.###....#",
        ];
        let rows: Vec<String> = (0..code.size())
            .map(|y| {
                (0..code.size())
                    .map(|x| if code.get_module(x, y) { '#' } else { '.' })
                    .collect()
            })
            .collect();
        assert_eq!(rows, expected);
    }

    #[test]
    fn make_segments_cases() {
        let show = |text: &str| -> Vec<(i32, i32, String)> {
            QrSegment::make_segments(text)
                .iter()
                .map(|segment| {
                    (
                        segment.mode().mode_bits(),
                        segment.num_chars(),
                        segment
                            .data()
                            .iter()
                            .map(|bit| if *bit == 1 { '1' } else { '0' })
                            .collect(),
                    )
                })
                .collect()
        };
        assert_eq!(show("123"), vec![(1, 3, "0001111011".to_string())]);
        assert_eq!(
            show("ABC $%*+-./:"),
            vec![(
                2,
                12,
                "001110011010100100000011010100111111000000111110101111111110111011".to_string()
            )]
        );
        assert_eq!(
            show("abc"),
            vec![(4, 3, "011000010110001001100011".to_string())]
        );
        assert_eq!(show(""), Vec::<(i32, i32, String)>::new());
        assert_eq!(
            show("12a"),
            vec![(4, 3, "001100010011001001100001".to_string())]
        );
    }

    #[test]
    fn error_cases_and_bounds() {
        assert_eq!(
            QrCode::encode_text(&"a".repeat(3000), QrCodeEcc::High),
            Err(QrCodeError::DataTooLong)
        );
        assert!(matches!(
            QrCode::encode_segments(&[], QrCodeEcc::Low, 2, 1, -1, true),
            Err(QrCodeError::InvalidArgument(_))
        ));
        assert!(matches!(
            QrCode::encode_segments(&[], QrCodeEcc::Low, 1, 40, 8, true),
            Err(QrCodeError::InvalidArgument(_))
        ));
        let code = QrCode::encode_text("HELLO WORLD", QrCodeEcc::Low).unwrap();
        assert!(!code.get_module(-1, 0));
        assert!(!code.get_module(21, 0));
    }
}
