//! Minimal stored-method ZIP archive. Port of
//! `src/services/ZipArchive.cpp`: writes archives any unzip can read and
//! reads back what was written, verifying CRC32 and rejecting unsafe
//! entry names on both sides.

#[derive(Clone, Debug, PartialEq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const END_SIG: u32 = 0x0605_4b50;
const VERSION: u16 = 20;
const UTF8_FLAG: u16 = 0x0800;

fn append_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn append_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn read_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}
fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn dos_date_time() -> (u16, u16) {
    // C++ uses local time; UTC here (entry timestamps are not asserted).
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let year = year.max(1980);
    let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | day as u16;
    let time =
        (((rem / 3600) as u16) << 11) | (((rem % 3600 / 60) as u16) << 5) | ((rem % 60 / 2) as u16);
    (time, date)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn is_safe_entry_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') {
        return false;
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return false; // Windows drive
    }
    name.split('/').all(|part| !part.is_empty() && part != "..")
}

pub fn zip_crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut crc = i;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
        table[i as usize] = crc;
    }
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in data {
        crc = table[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

pub fn write_stored_zip(entries: &[ZipEntry]) -> Result<Vec<u8>, String> {
    if entries.len() > 0xFFFF {
        return Err("too many entries".into());
    }
    for entry in entries {
        if !is_safe_entry_name(&entry.name) {
            return Err(format!("unsafe entry name: {}", entry.name));
        }
    }
    let (dos_time, dos_date) = dos_date_time();
    let mut out: Vec<u8> = Vec::new();
    struct Central {
        name: String,
        crc: u32,
        size: u32,
        offset: u32,
    }
    let mut central: Vec<Central> = Vec::with_capacity(entries.len());
    for entry in entries {
        let name_bytes = entry.name.as_bytes();
        let crc = zip_crc32(&entry.data);
        let size = entry.data.len() as u32;
        central.push(Central {
            name: entry.name.clone(),
            crc,
            size,
            offset: out.len() as u32,
        });
        append_u32(&mut out, LOCAL_SIG);
        append_u16(&mut out, VERSION);
        append_u16(&mut out, UTF8_FLAG);
        append_u16(&mut out, 0); // method: stored
        append_u16(&mut out, dos_time);
        append_u16(&mut out, dos_date);
        append_u32(&mut out, crc);
        append_u32(&mut out, size);
        append_u32(&mut out, size);
        append_u16(&mut out, name_bytes.len() as u16);
        append_u16(&mut out, 0); // extra
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&entry.data);
    }
    let central_start = out.len() as u32;
    for info in &central {
        let name_bytes = info.name.as_bytes();
        append_u32(&mut out, CENTRAL_SIG);
        append_u16(&mut out, VERSION); // made by
        append_u16(&mut out, VERSION); // needed
        append_u16(&mut out, UTF8_FLAG);
        append_u16(&mut out, 0);
        append_u16(&mut out, dos_time);
        append_u16(&mut out, dos_date);
        append_u32(&mut out, info.crc);
        append_u32(&mut out, info.size);
        append_u32(&mut out, info.size);
        append_u16(&mut out, name_bytes.len() as u16);
        append_u16(&mut out, 0); // extra
        append_u16(&mut out, 0); // comment
        append_u16(&mut out, 0); // disk
        append_u16(&mut out, 0); // internal attrs
        append_u32(&mut out, 0); // external attrs
        append_u32(&mut out, info.offset);
        out.extend_from_slice(name_bytes);
    }
    let central_size = out.len() as u32 - central_start;
    append_u32(&mut out, END_SIG);
    append_u16(&mut out, 0);
    append_u16(&mut out, 0);
    append_u16(&mut out, entries.len() as u16);
    append_u16(&mut out, entries.len() as u16);
    append_u32(&mut out, central_size);
    append_u32(&mut out, central_start);
    append_u16(&mut out, 0);
    Ok(out)
}

pub fn read_stored_zip(zip: &[u8]) -> Result<Vec<ZipEntry>, String> {
    const MIN_END: usize = 22;
    const MAX_SEARCH: usize = 22 + 65536;
    if zip.len() < MIN_END {
        return Err("not a ZIP archive".into());
    }
    let mut end_offset: Option<usize> = None;
    let mut i = zip.len() - MIN_END;
    loop {
        if read_u32(zip, i) == END_SIG {
            end_offset = Some(i);
            break;
        }
        if i == 0 || i <= zip.len() - MAX_SEARCH {
            break;
        }
        i -= 1;
    }
    let Some(end_offset) = end_offset else {
        return Err("not a ZIP archive".into());
    };
    if read_u16(zip, end_offset + 4) != 0 || read_u16(zip, end_offset + 6) != 0 {
        return Err("multi-disk archives are not supported".into());
    }
    let entry_count = read_u16(zip, end_offset + 10) as usize;
    let central_size = read_u32(zip, end_offset + 12) as usize;
    let central_offset = read_u32(zip, end_offset + 16) as usize;
    if central_offset + central_size > zip.len() {
        return Err("corrupt central directory".into());
    }
    let mut entries = Vec::with_capacity(entry_count);
    let mut cursor = central_offset;
    for _ in 0..entry_count {
        if cursor + 46 > zip.len() || read_u32(zip, cursor) != CENTRAL_SIG {
            return Err("corrupt central directory entry".into());
        }
        let flags = read_u16(zip, cursor + 8);
        let method = read_u16(zip, cursor + 10);
        let crc = read_u32(zip, cursor + 16);
        let compressed = read_u32(zip, cursor + 20);
        let uncompressed = read_u32(zip, cursor + 24);
        let name_len = read_u16(zip, cursor + 28) as usize;
        let extra_len = read_u16(zip, cursor + 30) as usize;
        let comment_len = read_u16(zip, cursor + 32) as usize;
        let local_offset = read_u32(zip, cursor + 42) as usize;
        if cursor + 46 + name_len > zip.len() {
            return Err("corrupt central directory entry".into());
        }
        let name = String::from_utf8_lossy(&zip[cursor + 46..cursor + 46 + name_len]).into_owned();
        if flags & 0x1 != 0 {
            return Err("encrypted entries are not supported".into());
        }
        if method != 0 || compressed != uncompressed {
            return Err("unsupported compression method".into());
        }
        if !is_safe_entry_name(&name) {
            return Err(format!("unsafe entry name: {name}"));
        }
        if local_offset + 30 > zip.len() || read_u32(zip, local_offset) != LOCAL_SIG {
            return Err("corrupt local header".into());
        }
        let local_name_len = read_u16(zip, local_offset + 26) as usize;
        let local_extra_len = read_u16(zip, local_offset + 28) as usize;
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let size = uncompressed as usize;
        if data_start + size > zip.len() {
            return Err("truncated entry data".into());
        }
        let data = zip[data_start..data_start + size].to_vec();
        if zip_crc32(&data) != crc {
            return Err(format!("CRC mismatch for {name}"));
        }
        entries.push(ZipEntry { name, data });
        cursor += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}
