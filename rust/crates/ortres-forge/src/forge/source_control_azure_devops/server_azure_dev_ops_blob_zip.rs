#![allow(dead_code)]
//! `azureDevOpsBlobZip.ts` from `packages/source-control-azure-devops/src/server/`.
//!
//! Azure's blob batch endpoint only answers with a deflate zip. `ortresd` has no
//! inflate dependency, so the raw DEFLATE decoder below is part of this file.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde_json::{Value, json};

pub const END_OF_CENTRAL_DIRECTORY: u32 = 0x0605_4b50;
pub const CENTRAL_DIRECTORY_ENTRY: u32 = 0x0201_4b50;
pub const LOCAL_FILE_HEADER: u32 = 0x0403_4b50;
pub const STORED: u16 = 0;
pub const DEFLATED: u16 = 8;
pub const ZIP64_MARKER: u32 = 0xffff_ffff;

/// `entryName = new TextDecoder()`: a non-fatal UTF-8 decoder that strips a leading BOM.
fn entry_name(bytes: &[u8]) -> String {
    let bytes = match bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        Some(rest) => rest,
        None => bytes,
    };
    String::from_utf8_lossy(bytes).to_lowercase()
}

/// `strictUtf8 = new TextDecoder("utf-8", { fatal: true })`.
fn strict_utf8(bytes: &[u8]) -> Option<String> {
    let bytes = match bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        Some(rest) => rest,
        None => bytes,
    };
    std::str::from_utf8(bytes).ok().map(str::to_string)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn read_bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit / 8)?;
        let value = u32::from((byte >> (self.bit % 8)) & 1);
        self.bit += 1;
        Some(value)
    }

    fn read_bits(&mut self, count: u8) -> Option<u32> {
        let mut value = 0u32;
        for index in 0..count {
            value |= self.read_bit()? << index;
        }
        Some(value)
    }

    fn align(&mut self) {
        self.bit = (self.bit + 7) & !7;
    }

    fn read_bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        self.align();
        let start = self.bit / 8;
        let end = start.checked_add(count)?;
        let slice = self.data.get(start..end)?;
        self.bit = end.checked_mul(8)?;
        Some(slice)
    }
}

struct Huffman {
    codes: HashMap<(u8, u16), u16>,
    max_bits: u8,
}

impl Huffman {
    fn build(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0i32; 16];
        for &length in lengths {
            if length > 15 {
                return None;
            }
            if length > 0 {
                counts[length as usize] += 1;
            }
        }
        let mut left: i32 = 1;
        for &count in counts.iter().skip(1) {
            left = (left << 1) - count;
            if left < 0 {
                return None;
            }
        }
        let mut next_code = [0u32; 16];
        let mut code = 0u32;
        for bits in 1..=15 {
            code = (code + counts[bits - 1] as u32) << 1;
            next_code[bits] = code;
        }
        let mut codes = HashMap::new();
        let mut max_bits = 0u8;
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let bits = length as usize;
            let current = next_code[bits];
            if current >= (1u32 << bits) {
                return None;
            }
            next_code[bits] = current + 1;
            codes.insert((length, current as u16), symbol as u16);
            if length > max_bits {
                max_bits = length;
            }
        }
        Some(Self { codes, max_bits })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Option<u16> {
        if self.max_bits == 0 {
            return None;
        }
        let mut code = 0u16;
        for bits in 1..=self.max_bits {
            code = (code << 1) | reader.read_bit()? as u16;
            if let Some(&symbol) = self.codes.get(&(bits, code)) {
                return Some(symbol);
            }
        }
        None
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

const LENGTH_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DISTANCE_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn fixed_tables() -> Option<(Huffman, Huffman)> {
    let mut lit_lengths = [0u8; 288];
    for (symbol, length) in lit_lengths.iter_mut().enumerate() {
        *length = match symbol {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist_lengths = [5u8; 32];
    Some((
        Huffman::build(&lit_lengths)?,
        Huffman::build(&dist_lengths)?,
    ))
}

fn read_dynamic_tables(reader: &mut BitReader<'_>) -> Option<(Huffman, Huffman)> {
    let lit_count = reader.read_bits(5)? as usize + 257;
    let dist_count = reader.read_bits(5)? as usize + 1;
    let code_length_count = reader.read_bits(4)? as usize + 4;
    if lit_count > 286 || dist_count > 30 {
        return None;
    }
    let mut code_length_lengths = [0u8; 19];
    for &symbol in CODE_LENGTH_ORDER.iter().take(code_length_count) {
        code_length_lengths[symbol] = reader.read_bits(3)? as u8;
    }
    let code_lengths = Huffman::build(&code_length_lengths)?;
    let total = lit_count + dist_count;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = code_lengths.decode(reader)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let previous = *lengths.last()?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return None;
                }
                for _ in 0..repeat {
                    lengths.push(previous);
                }
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return None;
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return None;
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            _ => return None,
        }
    }
    if lengths.get(256) == Some(&0) {
        return None;
    }
    let lit = Huffman::build(&lengths[..lit_count])?;
    let dist = Huffman::build(&lengths[lit_count..])?;
    Some((lit, dist))
}

fn inflate_block(
    reader: &mut BitReader<'_>,
    lit: &Huffman,
    dist: &Huffman,
    output: &mut Vec<u8>,
    max_output: usize,
) -> Option<()> {
    loop {
        let symbol = lit.decode(reader)?;
        if symbol < 256 {
            if output.len() >= max_output {
                return None;
            }
            output.push(symbol as u8);
        } else if symbol == 256 {
            return Some(());
        } else if symbol <= 285 {
            let index = (symbol - 257) as usize;
            let length = LENGTH_BASE[index] + reader.read_bits(LENGTH_EXTRA[index])? as usize;
            let distance_symbol = dist.decode(reader)?;
            if distance_symbol > 29 {
                return None;
            }
            let distance = DISTANCE_BASE[distance_symbol as usize]
                + reader.read_bits(DISTANCE_EXTRA[distance_symbol as usize])? as usize;
            if distance == 0 || distance > output.len() {
                return None;
            }
            if output
                .len()
                .checked_add(length)
                .is_none_or(|total| total > max_output)
            {
                return None;
            }
            for _ in 0..length {
                let source = output.len() - distance;
                let byte = output[source];
                output.push(byte);
            }
        } else {
            return None;
        }
    }
}

/// `NodeZlib.inflateRawSync(data, { maxOutputLength })`: `None` for every inflate error.
fn inflate_raw(data: &[u8], max_output: usize) -> Option<Vec<u8>> {
    let mut reader = BitReader { data, bit: 0 };
    let mut output = Vec::new();
    loop {
        let final_block = reader.read_bits(1)?;
        let block_type = reader.read_bits(2)?;
        match block_type {
            0 => {
                reader.align();
                let length = reader.read_bits(16)?;
                let inverse = reader.read_bits(16)?;
                if (length ^ 0xffff) != inverse {
                    return None;
                }
                let bytes = reader.read_bytes(length as usize)?;
                if output
                    .len()
                    .checked_add(bytes.len())
                    .is_none_or(|total| total > max_output)
                {
                    return None;
                }
                output.extend_from_slice(bytes);
            }
            1 => {
                let (lit, dist) = fixed_tables()?;
                inflate_block(&mut reader, &lit, &dist, &mut output, max_output)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_tables(&mut reader)?;
                inflate_block(&mut reader, &lit, &dist, &mut output, max_output)?;
            }
            _ => return None,
        }
        if final_block == 1 {
            break;
        }
    }
    Some(output)
}

/// The entries of the zip Azure's Blobs API answers with, keyed by lowercase blob id.
/// `None` for an archive this cannot read; entries over `max_entry_bytes`, past
/// `max_total_bytes`, or using another method are left out.
pub fn read_blob_zip(
    zip: &[u8],
    max_entry_bytes: usize,
    max_total_bytes: usize,
) -> Option<IndexMap<String, Vec<u8>>> {
    // The end record is 22 bytes followed by a comment of at most 65,535.
    let mut end: Option<usize> = None;
    if zip.len() >= 22 {
        let last = zip.len() - 22;
        let lower = last.saturating_sub(0xffff);
        let mut at = last;
        loop {
            if u32_at(zip, at) == Some(END_OF_CENTRAL_DIRECTORY) {
                end = Some(at);
                break;
            }
            if at == lower {
                break;
            }
            at -= 1;
        }
    }
    let end = end?;
    let count = u16_at(zip, end + 10)?;
    let mut at = u32_at(zip, end + 16)? as usize;
    if count == 0xffff || at == ZIP64_MARKER as usize {
        return None;
    }

    let mut entries: IndexMap<String, Vec<u8>> = IndexMap::new();
    let mut total: usize = 0;
    for _ in 0..count {
        if at.checked_add(46).is_none_or(|limit| limit > zip.len())
            || u32_at(zip, at) != Some(CENTRAL_DIRECTORY_ENTRY)
        {
            return None;
        }
        let method = u16_at(zip, at + 10)?;
        let compressed_size = u32_at(zip, at + 20)?;
        let size = u32_at(zip, at + 24)?;
        let name_length = u16_at(zip, at + 28)? as usize;
        let comment_length = u16_at(zip, at + 32)? as usize;
        let extra_length = u16_at(zip, at + 30)? as usize;
        let local = u32_at(zip, at + 42)?;
        let name_start = at + 46;
        let name_end = name_start.saturating_add(name_length).min(zip.len());
        let name = entry_name(zip.get(name_start..name_end).unwrap_or(&[]));
        at = at.saturating_add(46 + name_length + extra_length + comment_length);
        if compressed_size == ZIP64_MARKER || size == ZIP64_MARKER || local == ZIP64_MARKER {
            return None;
        }
        let local = local as usize;
        if local.checked_add(30).is_none_or(|limit| limit > zip.len())
            || u32_at(zip, local) != Some(LOCAL_FILE_HEADER)
        {
            return None;
        }
        let local_name_length = u16_at(zip, local + 26)? as usize;
        let local_extra_length = u16_at(zip, local + 28)? as usize;
        let start = local
            .checked_add(30)?
            .checked_add(local_name_length)?
            .checked_add(local_extra_length)?;
        let compressed_size_usize = compressed_size as usize;
        if start
            .checked_add(compressed_size_usize)
            .is_none_or(|limit| limit > zip.len())
        {
            return None;
        }
        let size_usize = size as usize;
        if size_usize > max_entry_bytes
            || total
                .checked_add(size_usize)
                .is_none_or(|next| next > max_total_bytes)
        {
            continue;
        }
        let data = zip.get(start..start + compressed_size_usize)?;
        if method == STORED {
            if compressed_size != size {
                return None;
            }
            entries.insert(name, data.to_vec());
            total += size_usize;
        } else if method == DEFLATED {
            let inflated = inflate_raw(data, max_entry_bytes)?;
            if inflated.len() != size_usize {
                return None;
            }
            entries.insert(name, inflated);
            total += size_usize;
        }
    }
    Some(entries)
}

/// A blob's text as Azure's item read would give it, or `None` where Azure decodes the
/// bytes itself (UTF-16, or text that is not UTF-8 such as Windows-1252).
pub fn blob_content(bytes: &[u8]) -> Option<Value> {
    let utf16 = matches!(
        (bytes.first().copied(), bytes.get(1).copied()),
        (Some(0xff), Some(0xfe)) | (Some(0xfe), Some(0xff))
    );
    if utf16 {
        return None;
    }
    // Azure flags a binary on the same evidence.
    if bytes.contains(&0) {
        return Some(json!({ "contents": "", "isBinary": true }));
    }
    strict_utf8(bytes).map(|contents| json!({ "contents": contents, "isBinary": false }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn hex(value: &str) -> Vec<u8> {
        let digits = value.as_bytes();
        let mut bytes = Vec::with_capacity(digits.len() / 2);
        let mut index = 0;
        while index + 1 < digits.len() {
            let high = (digits[index] as char).to_digit(16).expect("hex") as u8;
            let low = (digits[index + 1] as char).to_digit(16).expect("hex") as u8;
            bytes.push((high << 4) | low);
            index += 2;
        }
        bytes
    }

    /// Raw DEFLATE vectors generated with Python 3.10 `zlib.compressobj(..., -15, ...)`.
    const STORED_DEFLATE: &str = "010f00f0ff73746f726564207061796c6f61640a";
    const STORED_PAYLOAD: &[u8] = b"stored payload\n";
    const FIXED_DEFLATE: &str = "4bcbac484d5148cac94fce562848acccc94f4ce10200";
    const DYNAMIC_DEFLATE: &str = "edcac71580201445c1565e055643030630fb11c554bdd6e1b9eb19d779adb9af4755c9ce45c12e0d798e9becf049fbc753f9dc6aac2de4c86432994c2693c9643299fc97fc02";
    const EMPTY_FIXED_DEFLATE: &str = "0300";

    struct TestEntry<'a> {
        name: &'a [u8],
        method: u16,
        data: &'a [u8],
        size: u32,
    }

    fn entry<'a>(name: &'a [u8], method: u16, data: &'a [u8], size: u32) -> TestEntry<'a> {
        TestEntry {
            name,
            method,
            data,
            size,
        }
    }

    struct BuiltZip {
        bytes: Vec<u8>,
    }

    fn build_zip(entries: &[TestEntry<'_>]) -> BuiltZip {
        let mut bytes = Vec::new();
        let mut local_offsets = Vec::new();
        for item in entries {
            local_offsets.push(bytes.len());
            bytes.extend_from_slice(&LOCAL_FILE_HEADER.to_le_bytes());
            bytes.extend_from_slice(&20u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&item.method.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&item.size.to_le_bytes());
            bytes.extend_from_slice(&(item.name.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(item.name);
            bytes.extend_from_slice(item.data);
        }
        let central_start = bytes.len();
        for (index, item) in entries.iter().enumerate() {
            let offset = local_offsets[index];
            bytes.extend_from_slice(&CENTRAL_DIRECTORY_ENTRY.to_le_bytes());
            bytes.extend_from_slice(&20u16.to_le_bytes());
            bytes.extend_from_slice(&20u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&item.method.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(item.data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&item.size.to_le_bytes());
            bytes.extend_from_slice(&(item.name.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&(offset as u32).to_le_bytes());
            bytes.extend_from_slice(item.name);
        }
        let central_size = bytes.len() - central_start;
        bytes.extend_from_slice(&END_OF_CENTRAL_DIRECTORY.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&(central_size as u32).to_le_bytes());
        bytes.extend_from_slice(&(central_start as u32).to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        BuiltZip { bytes }
    }

    fn dec(zip: &[u8]) -> Option<IndexMap<String, Vec<u8>>> {
        read_blob_zip(zip, 1 << 20, 1 << 20)
    }

    #[test]
    fn stored_fixed_and_dynamic_deflate_vectors_are_read() {
        let stored = hex(STORED_DEFLATE);
        let fixed = hex(FIXED_DEFLATE);
        let dynamic = hex(DYNAMIC_DEFLATE);
        assert_eq!(
            inflate_raw(&stored, 1 << 20).expect("stored"),
            b"stored payload\n"
        );
        assert_eq!(
            inflate_raw(&fixed, 1 << 20).expect("fixed"),
            b"fixed block payload\n"
        );
        let expected_dynamic = b"The quick brown fox jumps over the lazy dog. ".repeat(80);
        assert_eq!(
            inflate_raw(&dynamic, 1 << 20).expect("dynamic"),
            expected_dynamic
        );
        assert_eq!(
            inflate_raw(&hex(EMPTY_FIXED_DEFLATE), 0).expect("empty"),
            b""
        );

        let zip = build_zip(&[
            entry(b"Stored.TXT", STORED, STORED_PAYLOAD, 15),
            entry(b"StoredDeflate.txt", DEFLATED, &stored, 15),
            entry(b"Fixed.txt", DEFLATED, &fixed, 20),
            entry(b"Dynamic.txt", DEFLATED, &dynamic, 3600),
        ]);
        let entries = dec(&zip.bytes).expect("zip");
        assert_eq!(
            entries.get("stored.txt").expect("stored").as_slice(),
            STORED_PAYLOAD
        );
        assert_eq!(
            entries
                .get("storeddeflate.txt")
                .expect("stored deflate")
                .as_slice(),
            STORED_PAYLOAD
        );
        assert_eq!(
            entries.get("fixed.txt").expect("fixed").as_slice(),
            b"fixed block payload\n"
        );
        assert_eq!(
            entries.get("dynamic.txt").expect("dynamic").as_slice(),
            expected_dynamic
        );
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn end_record_is_found_before_a_comment_and_missing_one_is_null() {
        assert!(dec(&[]).is_none());
        assert!(dec(&[0u8; 21]).is_none());
        assert!(dec(&[0u8; 22]).is_none());
        let mut zip = build_zip(&[entry(b"a.txt", STORED, STORED_PAYLOAD, 15)]).bytes;
        let eocd = zip.len() - 22;
        let comment = b"comment";
        zip.extend_from_slice(comment);
        zip[eocd + 20..eocd + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        assert!(dec(&zip).expect("with comment").contains_key("a.txt"));
    }

    #[test]
    fn zip64_markers_are_rejected() {
        let stored = hex(STORED_DEFLATE);
        let zip = build_zip(&[entry(b"a.txt", STORED, &stored, 15)]);
        let eocd = zip.bytes.len() - 22;
        let central = u32_at(&zip.bytes, eocd + 16).expect("offset") as usize;

        let mut count = zip.bytes.clone();
        count[eocd + 10..eocd + 12].copy_from_slice(&0xffffu16.to_le_bytes());
        assert!(dec(&count).is_none());

        let mut central_offset = zip.bytes.clone();
        central_offset[eocd + 16..eocd + 20].copy_from_slice(&ZIP64_MARKER.to_le_bytes());
        assert!(dec(&central_offset).is_none());

        for field in [20usize, 24] {
            let mut marked = zip.bytes.clone();
            marked[central + field..central + field + 4]
                .copy_from_slice(&ZIP64_MARKER.to_le_bytes());
            assert!(dec(&marked).is_none());
        }
        let mut local_marker = zip.bytes.clone();
        local_marker[central + 42..central + 46].copy_from_slice(&ZIP64_MARKER.to_le_bytes());
        assert!(dec(&local_marker).is_none());
    }

    #[test]
    fn malformed_central_and_local_headers_are_null() {
        let stored = hex(STORED_DEFLATE);
        let zip = build_zip(&[entry(b"a.txt", STORED, &stored, 15)]);
        let eocd = zip.bytes.len() - 22;
        let central = u32_at(&zip.bytes, eocd + 16).expect("offset") as usize;

        let mut bad_central = zip.bytes.clone();
        bad_central[central..central + 4].copy_from_slice(&0u32.to_le_bytes());
        assert!(dec(&bad_central).is_none());

        let mut truncated_central = zip.bytes.clone();
        truncated_central[eocd + 16..eocd + 20]
            .copy_from_slice(&((zip.bytes.len() - 10) as u32).to_le_bytes());
        assert!(dec(&truncated_central).is_none());

        let mut bad_local = zip.bytes.clone();
        bad_local[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(dec(&bad_local).is_none());

        let mut local_out_of_bounds = zip.bytes.clone();
        local_out_of_bounds[central + 42..central + 46]
            .copy_from_slice(&((zip.bytes.len() - 10) as u32).to_le_bytes());
        assert!(dec(&local_out_of_bounds).is_none());

        let mut data_out_of_bounds = zip.bytes.clone();
        data_out_of_bounds[central + 20..central + 24]
            .copy_from_slice(&((stored.len() as u32) + 100).to_le_bytes());
        assert!(dec(&data_out_of_bounds).is_none());
    }

    #[test]
    fn size_limits_skip_entries_and_unknown_methods_are_left_out() {
        let zip = build_zip(&[
            entry(b"stored.txt", STORED, STORED_PAYLOAD, 15),
            entry(b"b.txt", STORED, b"abcde", 5),
            entry(b"other.bin", 12, b"data", 4),
        ]);
        let entries = read_blob_zip(&zip.bytes, 10, 100).expect("zip");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.get("b.txt").expect("b").as_slice(), b"abcde");

        let totals = build_zip(&[
            entry(b"one.txt", STORED, b"12345", 5),
            entry(b"two.txt", STORED, b"67890", 5),
        ]);
        let entries = read_blob_zip(&totals.bytes, 100, 7).expect("zip total");
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key("one.txt"));
        assert!(!entries.contains_key("two.txt"));

        let entries = read_blob_zip(&zip.bytes, 100, 100).expect("zip all");
        assert_eq!(entries.len(), 2);
        assert!(!entries.contains_key("other.bin"));
    }

    #[test]
    fn stored_entries_require_matching_compressed_and_uncompressed_sizes() {
        let stored = hex(STORED_DEFLATE);
        let zip = build_zip(&[entry(b"a.txt", STORED, &stored, 14)]);
        assert!(dec(&zip.bytes).is_none());
    }

    #[test]
    fn deflate_errors_length_mismatch_and_output_limits_are_null() {
        let bad = build_zip(&[entry(b"a.txt", DEFLATED, &[0xff, 0xff], 1)]);
        // Keep the declared size small enough that inflate is attempted.
        assert!(dec(&bad.bytes).is_none());

        let fixed = hex(FIXED_DEFLATE);
        let wrong_length = build_zip(&[entry(b"a.txt", DEFLATED, &fixed, 21)]);
        assert!(dec(&wrong_length.bytes).is_none());

        let too_small_output = build_zip(&[entry(b"a.txt", DEFLATED, &fixed, 10)]);
        assert!(read_blob_zip(&too_small_output.bytes, 15, 100).is_none());

        let truncated = build_zip(&[entry(b"a.txt", DEFLATED, &fixed[..8], 20)]);
        assert!(dec(&truncated.bytes).is_none());

        // A stored block whose LEN/NLEN do not complement each other.
        let bad_stored_data = hex("010f00f0fe73746f726564207061796c6f61640a");
        let bad_stored = build_zip(&[entry(b"a.txt", DEFLATED, &bad_stored_data, 15)]);
        assert!(dec(&bad_stored.bytes).is_none());
    }

    #[test]
    fn blob_content_matches_azure_item_read_rules() {
        assert_eq!(blob_content(&[0xff, 0xfe, 0x61, 0x00]), None);
        assert_eq!(blob_content(&[0xfe, 0xff, 0x00, 0x61]), None);
        assert_eq!(
            blob_content(&[0x61, 0x00, 0x62]),
            Some(json!({ "contents": "", "isBinary": true }))
        );
        assert_eq!(
            blob_content(&[0xef, 0xbb, 0xbf, b'h', b'i']),
            Some(json!({ "contents": "hi", "isBinary": false }))
        );
        assert_eq!(
            blob_content(b"hello"),
            Some(json!({ "contents": "hello", "isBinary": false }))
        );
        assert_eq!(
            blob_content(&[]),
            Some(json!({ "contents": "", "isBinary": false }))
        );
        assert_eq!(blob_content(&[0xc3, 0x28]), None);
    }
}
